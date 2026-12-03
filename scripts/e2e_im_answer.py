#!/usr/bin/env python3
"""手机端回答端到端检查（ADR-0007 第 1 步）：假 Telegram 服务 + 隔离的提问窗口。

验证：窗口收起（纯 Telegram 模式）时，手机上的「发送 / 继续」由后端直接回答，
答上了才回「发送成功」；空回答在手机上报错、卡片继续等。

用法：
  python3 scripts/e2e_im_answer.py [--bin target/release/寸止]

隔离：HOME、USER、CUNZHI_AUTO_REPLY_DIR 都指到临时目录，不碰真实配置、真实 Bot 和正在用的提问窗口。
需要发布版（带 --features tauri/custom-protocol）：Telegram 同步由提问窗口的前端发起。
"""
import argparse
import json
import os
import pathlib
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

CHAT = 424242
USER = {'id': CHAT, 'is_bot': False, 'first_name': 'me'}
CHAT_OBJ = {'id': CHAT, 'type': 'private', 'first_name': 'me'}


class FakeTelegram:
    """只实现 cunzhi 用到的几个方法；记录发出的消息，可注入用户的更新。"""

    def __init__(self):
        self.lock = threading.Condition()
        self.updates = []  # (update_id, update)
        self.next_update = 100
        self.next_message = 1000
        self.sent = []  # (message_id, text, reply_markup)

    def message(self, text, markup=None):
        with self.lock:
            self.next_message += 1
            mid = self.next_message
            self.sent.append((mid, text, markup))
            self.lock.notify_all()
        msg = {'message_id': mid, 'date': int(time.time()), 'chat': CHAT_OBJ, 'text': text}
        if markup:
            msg['reply_markup'] = markup
        return msg

    def push(self, update):
        with self.lock:
            self.next_update += 1
            update['update_id'] = self.next_update
            self.updates.append((self.next_update, update))
            self.lock.notify_all()

    def user_text(self, text):
        with self.lock:
            self.next_message += 1
            mid = self.next_message
        self.push({'message': {'message_id': mid, 'date': int(time.time()), 'chat': CHAT_OBJ, 'from': USER, 'text': text}})

    def user_toggle(self, options_message_id, option):
        self.push({'callback_query': {
            'id': f'cb{time.time_ns()}', 'from': USER, 'chat_instance': 'x', 'data': f'toggle:{option}',
            'message': {'message_id': options_message_id, 'date': int(time.time()), 'chat': CHAT_OBJ, 'text': 'q'}}})

    def get_updates(self, params):
        offset = int(params.get('offset', 0))
        timeout = min(float(params.get('timeout', 0)), 2.0)
        with self.lock:
            if offset == -1:
                return [u for _, u in self.updates[-1:]]
            end = time.time() + timeout
            while True:
                ready = [u for uid, u in self.updates if uid >= offset]
                if ready or time.time() >= end:
                    return ready
                self.lock.wait(end - time.time())

    def wait_sent(self, predicate, timeout=30):
        end = time.time() + timeout
        with self.lock:
            while time.time() < end:
                for item in self.sent:
                    if predicate(item):
                        return item
                self.lock.wait(0.5)
        raise AssertionError('等不到期望的消息；已发：' + json.dumps([t for _, t, _ in self.sent], ensure_ascii=False))


def serve(fake):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def do_POST(self):
            body = self.rfile.read(int(self.headers.get('Content-Length') or 0))
            try:
                params = json.loads(body or b'{}')
            except ValueError:
                params = {}
            method = self.path.rstrip('/').split('/')[-1].lower()  # teloxide 发 GetUpdates 这样的大写名
            if os.environ.get('E2E_DEBUG'):
                print('请求', self.command, self.path, body[:200], flush=True)
            if method == 'getupdates':
                result = fake.get_updates(params)
            elif method == 'sendmessage':
                result = fake.message(params.get('text', ''), params.get('reply_markup'))
            elif method == 'editmessagereplymarkup':
                result = {'message_id': params.get('message_id', 0), 'date': 0, 'chat': CHAT_OBJ, 'text': 'q'}
            elif method == 'getme':
                result = {'id': 1, 'is_bot': True, 'first_name': 'fake', 'username': 'fake_bot',
                          'can_join_groups': False, 'can_read_all_group_messages': False, 'supports_inline_queries': False}
            else:
                result = True
            data = json.dumps({'ok': True, 'result': result}).encode()
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        do_GET = do_POST

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


class Asker:
    """一个 `寸止` MCP 服务器，调一次 zhi，回答在 result 里。"""

    def __init__(self, binary, env, message, options):
        self.p = subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, text=True, env=env)
        self.result = None
        self.send({'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {
            'protocolVersion': '2024-11-05', 'capabilities': {}, 'clientInfo': {'name': 'e2e', 'version': '0'}}})
        self.p.stdout.readline()
        self.send({'jsonrpc': '2.0', 'method': 'notifications/initialized'})
        self.send({'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call', 'params': {
            'name': 'zhi', 'arguments': {'message': message, 'predefined_options': options,
                                         'working_directory': '/tmp/cz-e2e-project'}}})
        self.thread = threading.Thread(target=self._read, daemon=True)
        self.thread.start()

    def send(self, obj):
        self.p.stdin.write(json.dumps(obj) + '\n')
        self.p.stdin.flush()

    def _read(self):
        self.result = self.p.stdout.readline() or 'EOF'

    def wait(self, timeout):
        self.thread.join(timeout)
        return self.result

    def kill(self):
        self.p.kill()


def answer_text(raw):
    """zhi 的 MCP 返回里拼起来的文本。"""
    obj = json.loads(raw)
    return '\n'.join(c.get('text', '') for c in obj['result']['content'] if c.get('type') == 'text')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--bin', default=str(pathlib.Path(__file__).resolve().parent.parent / 'target/release/寸止'))
    args = parser.parse_args()

    fake = FakeTelegram()
    server = serve(fake)
    home = pathlib.Path(tempfile.mkdtemp(prefix='cz-e2e-home-'))
    cfg_dir = home / 'Library/Application Support/cunzhi'
    cfg_dir.mkdir(parents=True)
    (cfg_dir / 'config.json').write_text(json.dumps({'telegram_config': {
        'enabled': True, 'hide_frontend_popup': True, 'default_bot': 'fake',
        'bots': [{'name': 'fake', 'bot_token': '1:FAKE', 'chat_id': str(CHAT),
                  'api_base_url': f'http://127.0.0.1:{server.server_port}'}]}}))
    # 系统代理开着时 reqwest 会把本地假服务也转给代理
    env = dict(os.environ, HOME=str(home), USER='cz-e2e-im', CUNZHI_AUTO_REPLY_DIR=str(home / 'auto'),
               NO_PROXY='localhost,127.0.0.1', no_proxy='localhost,127.0.0.1')
    sock = pathlib.Path(tempfile.gettempdir()) / 'cunzhi-queue-cz-e2e-im.sock'

    def card_messages():
        """等本张卡片的选项消息与操作消息都发出，返回选项消息 ID。"""
        start = len(fake.sent)
        opts = fake.wait_sent(lambda m: m in fake.sent[start:] and m[2] and 'inline_keyboard' in m[2])
        fake.wait_sent(lambda m: m in fake.sent[start:] and m[2] and 'keyboard' in m[2] and 'inline_keyboard' not in m[2])
        time.sleep(1.5)  # 等监听装好
        return opts[0]

    failures = []
    askers = []
    try:
        # 场景 1：勾选 + 打字 + 发送 → 后端直接回答，手机收到「发送成功」
        a = Asker(args.bin, env, '场景1：要继续吗？', ['继续', '先停'])
        askers.append(a)
        opts_id = card_messages()
        fake.user_toggle(opts_id, '继续')
        time.sleep(0.5)
        fake.user_text('补充一句')
        time.sleep(0.5)
        mark = len(fake.sent)
        fake.user_text('↗️发送')
        raw = a.wait(20)
        text = answer_text(raw) if raw and raw != 'EOF' else raw
        print('场景1 回答：', text)
        if not raw or raw == 'EOF' or '继续' not in text or '补充一句' not in text:
            failures.append('场景1：回答没传回来或内容不对')
        fake.wait_sent(lambda m: m in fake.sent[mark:] and '发送成功' in m[1])

        # 场景 2：什么都没填就发送 → 手机报错、卡片继续等；再点继续 → 回答继续提示词
        b = Asker(args.bin, env, '场景2：提交吗？', ['提交', '不提交'])
        askers.append(b)
        card_messages()
        mark0 = len(fake.sent)
        fake.user_text('↗️发送')
        fake.wait_sent(lambda m: m in fake.sent[mark0:] and '回答是空的' in m[1])
        if b.wait(2) is not None:
            failures.append('场景2：空回答不该交给 agent')
        mark = len(fake.sent)
        if any('发送成功' in t for _, t, _ in fake.sent[mark0:mark]):
            failures.append('场景2：空回答时不该回发送成功')
        fake.user_text('⏩继续')
        raw = b.wait(20)
        text = answer_text(raw) if raw and raw != 'EOF' else raw
        print('场景2 回答：', text)
        if not raw or raw == 'EOF' or '最佳实践' not in text:
            failures.append('场景2：继续没传回来')
        fake.wait_sent(lambda m: m in fake.sent[mark:] and '发送成功' in m[1])
    except AssertionError as e:
        failures.append(str(e))
    finally:
        for a in askers:
            a.kill()
        pid = subprocess.run(['lsof', '-t', str(sock)], capture_output=True, text=True).stdout.split()
        for p in set(pid):
            subprocess.run(['kill', p])
        server.shutdown()

    print('已发消息：')
    for mid, t, _ in fake.sent:
        print(f'  [{mid}] {t[:60]!r}')
    if failures:
        print('失败：', *failures, sep='\n  ')
        raise SystemExit(1)
    print('通过')


if __name__ == '__main__':
    main()
