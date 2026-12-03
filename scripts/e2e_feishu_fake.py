#!/usr/bin/env python3
"""飞书端到端检查（ADR-0007 第 3–5 步）：假飞书（HTTP + 长连接 WebSocket）+ 隔离的提问窗口。

场景（对应思路图场景 B：出门散步，手机上答）：
  1. 3 个 agent 同时提问 → 飞书上收到 3 张交互卡片（推送所有卡片）
  2. 引用卡片 a 回复「1 好」→ a 被答上（选项 1 + 补充说明），a 原地改成「已在飞书回答」
  3. 不引用直接打字（剩 b、c 两张）→ 收到「答哪张？」反问卡；点 b 的按钮 → b 用那段话答上，ack 里带 toast
  4. c 的 agent 断开 → c 原地改成「已撤销」
  5. 没有卡片时打字 → 回「当前没有待答卡片」
  6. 陌生人发的消息不处理
用法：python3 scripts/e2e_feishu_fake.py [--bin target/release/寸止]
隔离：HOME、USER、CUNZHI_AUTO_REPLY_DIR 指到临时目录；CUNZHI_FEISHU_BASE_URL 指到假飞书。不碰真实配置。
"""
import argparse
import asyncio
import json
import os
import pathlib
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import websockets

ME = 'ou_me'


# ---- pbbp2 帧（与 src/rust/im/feishu/frame.rs 相同的字段号）----
def varint(v):
    out = bytearray()
    while v >= 0x80:
        out.append((v & 0x7f) | 0x80)
        v >>= 7
    out.append(v)
    return bytes(out)


def field_varint(n, v):
    return varint(n << 3) + varint(v)


def field_bytes(n, b):
    return varint((n << 3) | 2) + varint(len(b)) + b


def encode_frame(seq, method, headers, payload=b'', service=7):
    out = field_varint(1, seq) + field_varint(2, 0) + field_varint(3, service) + field_varint(4, method)
    for k, v in headers:
        out += field_bytes(5, field_bytes(1, k.encode()) + field_bytes(2, v.encode()))
    if payload:
        out += field_bytes(8, payload)
    return out


def decode_frame(buf):
    pos, frame = 0, {'headers': {}, 'payload': b''}

    def read_varint():
        nonlocal pos
        shift = value = 0
        while True:
            b = buf[pos]
            pos += 1
            value |= (b & 0x7f) << shift
            if b < 0x80:
                return value
            shift += 7

    while pos < len(buf):
        key = read_varint()
        num, wire = key >> 3, key & 7
        if wire == 0:
            frame[num] = read_varint()
        else:
            n = read_varint()
            data = buf[pos:pos + n]
            pos += n
            if num == 5:
                hk = hv = ''
                p = 0
                while p < len(data):
                    k = data[p]; p += 1
                    ln = data[p]; p += 1
                    s = data[p:p + ln].decode(); p += ln
                    if k >> 3 == 1:
                        hk = s
                    else:
                        hv = s
                frame['headers'][hk] = hv
            elif num == 8:
                frame['payload'] = data
    return frame


class FakeFeishu:
    def __init__(self):
        self.cond = threading.Condition()
        self.sent = []      # (message_id, msg_type, content dict)
        self.patched = []   # (message_id, content dict)
        self.acks = []      # 解析后的 ack payload
        self.next_id = 0
        self.seq = 0
        self.ws = None
        self.loop = None

    def record(self, lst, item):
        with self.cond:
            lst.append(item)
            self.cond.notify_all()

    def wait(self, predicate, what, timeout=20):
        end = time.time() + timeout
        with self.cond:
            while time.time() < end:
                hit = predicate()
                if hit:
                    return hit
                self.cond.wait(0.3)
        raise AssertionError(f'等不到：{what}\n已发：{self.dump()}')

    def dump(self):
        return json.dumps({'sent': [(m, t, c) for m, t, c in self.sent], 'patched': self.patched}, ensure_ascii=False)[:3000]

    def cards(self):
        return [(m, c) for m, t, c in self.sent if t == 'interactive']

    def push_event(self, payload):
        self.seq += 1
        frame = encode_frame(self.seq, 1, [('type', 'event'), ('message_id', f'e{self.seq}'), ('sum', '1'), ('seq', '0')],
                             json.dumps(payload).encode())
        asyncio.run_coroutine_threadsafe(self.ws.send(frame), self.loop).result(5)
        return self.seq

    def text(self, text, parent=None, sender=ME):
        msg = {'message_id': f'om_in{time.time_ns()}', 'chat_id': 'oc', 'chat_type': 'p2p', 'message_type': 'text',
               'content': json.dumps({'text': text})}
        if parent:
            msg['parent_id'] = msg['root_id'] = parent
        return self.push_event({'schema': '2.0', 'header': {'event_type': 'im.message.receive_v1'},
                                'event': {'sender': {'sender_id': {'open_id': sender}}, 'message': msg}})

    def click(self, value, message_id):
        return self.push_event({'schema': '2.0', 'header': {'event_type': 'card.action.trigger'},
                                'event': {'operator': {'open_id': ME}, 'action': {'value': value, 'tag': 'button'},
                                          'context': {'open_message_id': message_id}}})


def serve_http(fake, ws_port):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def reply(self, obj):
            data = json.dumps(obj).encode()
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def body(self):
            return json.loads(self.rfile.read(int(self.headers.get('Content-Length') or 0)) or b'{}')

        def do_POST(self):
            body = self.body()
            if self.path.startswith('/open-apis/auth/v3/tenant_access_token'):
                return self.reply({'code': 0, 'tenant_access_token': 't-fake', 'expire': 7200})
            if self.path.startswith('/callback/ws/endpoint'):
                return self.reply({'code': 0, 'data': {'URL': f'ws://127.0.0.1:{ws_port}/ws?service_id=7',
                                                       'ClientConfig': {'PingInterval': 30}}})
            if self.path.startswith('/open-apis/im/v1/messages'):
                fake.next_id += 1
                mid = f'om_{fake.next_id}'
                fake.record(fake.sent, (mid, body['msg_type'], json.loads(body['content'])))
                return self.reply({'code': 0, 'data': {'message_id': mid}})
            self.reply({'code': 404})

        def do_PATCH(self):
            body = self.body()
            mid = self.path.rsplit('/', 1)[-1]
            fake.record(fake.patched, (mid, json.loads(body['content'])))
            self.reply({'code': 0})

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def serve_ws(fake):
    ready = threading.Event()
    port = {}

    async def handler(ws):
        fake.ws = ws
        try:
            async for message in ws:
                frame = decode_frame(message)
                if frame.get(4) == 1:  # 数据帧 = ack
                    fake.record(fake.acks, json.loads(frame['payload']))
        except websockets.exceptions.ConnectionClosed:
            pass  # 测试结束时提问窗口被杀

    async def main():
        fake.loop = asyncio.get_running_loop()
        async with websockets.serve(handler, '127.0.0.1', 0) as server:
            port['p'] = server.sockets[0].getsockname()[1]
            ready.set()
            await asyncio.Future()

    threading.Thread(target=lambda: asyncio.run(main()), daemon=True).start()
    ready.wait(5)
    return port['p']


class Asker:
    def __init__(self, binary, env, message, options, workdir):
        self.p = subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, text=True, env=env)
        self.result = None
        self.send({'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {
            'protocolVersion': '2024-11-05', 'capabilities': {}, 'clientInfo': {'name': 'e2e', 'version': '0'}}})
        self.p.stdout.readline()
        self.send({'jsonrpc': '2.0', 'method': 'notifications/initialized'})
        self.send({'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call', 'params': {
            'name': 'zhi', 'arguments': {'message': message, 'predefined_options': options, 'working_directory': workdir}}})
        self.t = threading.Thread(target=lambda: setattr(self, 'result', self.p.stdout.readline() or 'EOF'), daemon=True)
        self.t.start()

    def send(self, obj):
        self.p.stdin.write(json.dumps(obj) + '\n')
        self.p.stdin.flush()

    def answer(self, timeout=20):
        self.t.join(timeout)
        if not self.result or self.result == 'EOF':
            return self.result
        obj = json.loads(self.result)
        return '\n'.join(c.get('text', '') for c in obj['result']['content'] if c.get('type') == 'text')


def card_text(card):
    return json.dumps(card, ensure_ascii=False)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--bin', default=str(pathlib.Path(__file__).resolve().parent.parent / 'target/release/寸止'))
    args = parser.parse_args()

    fake = FakeFeishu()
    ws_port = serve_ws(fake)
    http = serve_http(fake, ws_port)
    home = pathlib.Path(tempfile.mkdtemp(prefix='cz-e2e-feishu-'))
    cfg = home / 'Library/Application Support/cunzhi'
    cfg.mkdir(parents=True)
    (cfg / 'feishu.json').write_text(json.dumps({'enabled': True, 'app_id': 'cli_fake', 'app_secret': 's', 'user_open_id': ME}))
    env = dict(os.environ, HOME=str(home), USER='cz-e2e-feishu', CUNZHI_AUTO_REPLY_DIR=str(home / 'auto'),
               CUNZHI_FEISHU_BASE_URL=f'http://127.0.0.1:{http.server_port}',
               NO_PROXY='localhost,127.0.0.1', no_proxy='localhost,127.0.0.1')
    sock = pathlib.Path(tempfile.gettempdir()) / 'cunzhi-queue-cz-e2e-feishu.sock'

    askers, failures = [], []

    def check(cond, what):
        print(('✅ ' if cond else '❌ ') + what)
        if not cond:
            failures.append(what)

    try:
        a = Asker(args.bin, env, '卡片A：要继续吗？', ['继续', '先停'], '/Users/me/alpha:main')
        askers.append(a)
        fake.wait(lambda: fake.ws, '长连接建立', 30)
        b = Asker(args.bin, env, '卡片B：提交吗？', [], '/Users/me/beta:dev')
        c = Asker(args.bin, env, '卡片C：用哪个名字？', ['x', 'y'], '/Users/me/gamma:main')
        askers += [b, c]

        # 1. 三张卡片都推到飞书
        fake.wait(lambda: len(fake.cards()) >= 3, '3 张卡片')
        by_text = {}
        for mid, card in fake.cards():
            for key in 'ABC':
                if f'卡片{key}' in card_text(card):
                    by_text[key] = mid
        check(set(by_text) == {'A', 'B', 'C'}, '1 三张卡片都推到飞书（推送所有卡片）')
        check(card_text(fake.cards()[0][1]).count('"tag": "button"') >= 2 or '"button"' in card_text(fake.cards()[0][1]),
              '1 卡片带按钮')

        # 2. 引用 A 回复「1 好」
        fake.text('1 好', parent=by_text['A'])
        ans = a.answer()
        check(bool(ans) and ans != 'EOF' and '继续' in ans and '好' in ans, f'2 引用卡片回复答上 A：{str(ans)[:60]!r}')
        fake.wait(lambda: any(m == by_text['A'] and '已在飞书回答' in card_text(c) for m, c in fake.patched), 'A 标已回答')
        check(True, '2 A 原地改成「已在飞书回答」')

        # 3. 不引用打字（剩 B、C）→ 反问；点 B
        n_cards = len(fake.cards())
        fake.text('先别推，等我回来')
        ask = fake.wait(lambda: next((c for m, c in fake.cards()[n_cards:] if '答哪张' in card_text(c)), None), '反问卡')
        check('先别推' in card_text(ask), '3 多张卡片时收到「答哪张？」反问卡')
        pick_value = next(b['behaviors'][0]['value'] for b in ask['body']['elements']
                          if b.get('tag') == 'button' and '卡片B' in b['text']['content'])
        n_acks = len(fake.acks)
        fake.click(pick_value, 'om_ask')
        ans = b.answer()
        check(bool(ans) and ans != 'EOF' and '先别推' in ans, f'3 点 B 后用那段话答上 B：{str(ans)[:60]!r}')
        fake.wait(lambda: len(fake.acks) > n_acks, '按钮 ack')
        import base64
        toasts = [json.loads(base64.b64decode(x['data'])) for x in fake.acks[n_acks:]]
        check(any('toast' in t for t in toasts), '3 按钮回调的 ack 带 toast')

        # 4. C 的 agent 断开 → 已撤销
        c.p.kill()
        fake.wait(lambda: any(m == by_text['C'] and '已撤销' in card_text(x) for m, x in fake.patched), 'C 标已撤销')
        check(True, '4 agent 断开后 C 原地改成「已撤销」')

        # 5. 没有卡片时打字
        fake.text('在吗')
        fake.wait(lambda: any(t == 'text' and '没有待答卡片' in x.get('text', '') for _, t, x in fake.sent), '无卡片提示')
        check(True, '5 没有卡片时回「当前没有待答卡片」')

        # 6. 陌生人
        before = len(fake.sent)
        fake.text('我是陌生人', sender='ou_stranger')
        time.sleep(2)
        check(len(fake.sent) == before, '6 陌生人的消息不处理')
        last = json.loads((cfg / 'feishu-last-sender.json').read_text())
        check(last['open_id'] == 'ou_stranger', '6 记下最近发消息的人（设置页「设为本人」用）')
        status = (cfg / 'feishu-status.txt').read_text()
        check(status.startswith('已连接'), f'连接状态：{status}')
    except AssertionError as e:
        failures.append(str(e))
        print('❌', e)
    finally:
        for x in askers:
            x.p.kill()
        for pid in set(subprocess.run(['lsof', '-t', str(sock)], capture_output=True, text=True).stdout.split()):
            subprocess.run(['kill', pid])
        http.shutdown()

    print('结果:', 'FAIL' if failures else 'PASS')
    raise SystemExit(1 if failures else 0)


if __name__ == '__main__':
    main()
