#!/usr/bin/env python3
"""Telegram 监听端到端检查（ADR-0003）：用本地假 Telegram 服务验「先清积压再发卡片、只认操作消息之后的文本、纯 Telegram 模式走提问窗口」。

用法：
  python3 scripts/e2e_telegram_fake.py                 # 用 target/release/{寸止,等一下}
  python3 scripts/e2e_telegram_fake.py --bin-dir ~/.cargo/bin

做法：起一个假 Telegram HTTP 服务（记录每次调用；预先积压 12 条旧更新，最后一条是旧的「↗️发送」），
用独立 HOME / USER 写一份只指向假服务的配置，自己拉起 `等一下 --queue-host`（stderr 落文件），
再起真实 `寸止` 调 zhi。断言：
  1. 第一次 getUpdates 用 offset=-1，且发生在第一条 sendMessage 之前（清积压在发卡片之前）
  2. 积压的旧「↗️发送」没有把卡片答掉（客户端在注入新回复前没有返回）
  3. 注入 message_id 早于操作消息的「stale」文本被忽略；之后的「hello」+「↗️发送」把卡片答掉，回答里有 hello 没有 stale
  4. 第二张卡片起监听后让 getUpdates 返回 409：提问窗口 stderr 出现「getUpdates 失败」（不再静默）
  5. 打开 hide_frontend_popup（纯 Telegram 模式）后再提问：仍经提问窗口回答（没有起第二个进程的监听）
注意：会在真实桌面弹出提问窗口（纯 Telegram 模式那张不弹）。
"""
import argparse
import http.server
import json
import os
import pathlib
import shutil
import signal
import subprocess
import sys
import threading
import time
import urllib.parse

PORT = 8099
TOKEN = '111:fake-token'
CHAT = 1


class FakeTelegram(http.server.BaseHTTPRequestHandler):
    calls = []            # (method, params)
    pending = []          # 未确认的更新（dict）
    next_message_id = 100
    fail_get_updates = False
    lock = threading.Lock()

    def log_message(self, *a):
        pass

    def _params(self):
        qs = dict(urllib.parse.parse_qsl(urllib.parse.urlparse(self.path).query))
        n = int(self.headers.get('Content-Length') or 0)
        body = self.rfile.read(n) if n else b''
        ctype = self.headers.get('Content-Type', '')
        if body:
            if 'json' in ctype:
                try:
                    qs.update(json.loads(body))
                except Exception:
                    pass
            elif 'form-urlencoded' in ctype:
                qs.update(dict(urllib.parse.parse_qsl(body.decode())))
            else:
                # multipart：只粗取 name/值
                for part in body.split(b'\r\n--'):
                    if b'name="' in part:
                        name = part.split(b'name="')[1].split(b'"')[0].decode()
                        val = part.split(b'\r\n\r\n', 1)[1] if b'\r\n\r\n' in part else b''
                        qs[name] = val.strip().decode(errors='ignore')
        return qs

    def _send(self, obj, status=200):
        data = json.dumps(obj).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self.handle_api()

    def do_POST(self):
        self.handle_api()

    def handle_api(self):
        # teloxide 的方法名是 PascalCase（GetUpdates / SendMessage），统一小写比较
        method = urllib.parse.urlparse(self.path).path.rsplit('/', 1)[-1].lower()
        params = self._params()
        with FakeTelegram.lock:
            FakeTelegram.calls.append((method, params))
            if method == 'getupdates':
                if FakeTelegram.fail_get_updates:
                    return self._send({'ok': False, 'error_code': 409,
                                       'description': 'Conflict: terminated by other getUpdates request'}, 409)
                offset = int(params.get('offset', 0) or 0)
                if offset < 0:
                    # Telegram 语义：返回最后 |offset| 条，之前的全部作废
                    keep = FakeTelegram.pending[offset:]
                    FakeTelegram.pending = keep[:]
                    return self._send({'ok': True, 'result': keep})
                FakeTelegram.pending = [u for u in FakeTelegram.pending if u['update_id'] >= offset]
                res = FakeTelegram.pending[:int(params.get('limit', 100) or 100)]
                return self._send({'ok': True, 'result': res})
            if method == 'sendmessage':
                mid = FakeTelegram.next_message_id
                FakeTelegram.next_message_id += 1
                return self._send({'ok': True, 'result': message(mid, params.get('text', ''))})
            if method in ('editmessagereplymarkup', 'answercallbackquery'):
                return self._send({'ok': True, 'result': True})
            if method == 'getme':
                return self._send({'ok': True, 'result': {'id': 111, 'is_bot': True, 'first_name': 'fake', 'username': 'fake_bot'}})
            return self._send({'ok': True, 'result': True})


def message(mid, text):
    return {'message_id': mid, 'date': int(time.time()),
            'chat': {'id': CHAT, 'type': 'private', 'first_name': 'u'},
            'from': {'id': CHAT, 'is_bot': False, 'first_name': 'u'}, 'text': text}


def push_update(uid, mid, text):
    with FakeTelegram.lock:
        FakeTelegram.pending.append({'update_id': uid, 'message': message(mid, text)})


def calls():
    with FakeTelegram.lock:
        return list(FakeTelegram.calls)


def wait_for(pred, timeout, what):
    t0 = time.time()
    while time.time() - t0 < timeout:
        if pred():
            return True
        time.sleep(0.2)
    raise AssertionError(f'等待超时: {what}')


class Client:
    """一个真实的 寸止 MCP 服务器，调一次 zhi。"""

    def __init__(self, binary, env, message_text, options):
        self.p = subprocess.Popen([str(binary)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, text=True, env=env)
        self.result = None
        self.t = threading.Thread(target=self._run, args=(message_text, options), daemon=True)
        self.t.start()

    def _send(self, obj):
        self.p.stdin.write(json.dumps(obj) + '\n')
        self.p.stdin.flush()

    def _run(self, message_text, options):
        self._send({'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {
            'protocolVersion': '2024-11-05', 'capabilities': {}, 'clientInfo': {'name': 'e2e', 'version': '0'}}})
        self.p.stdout.readline()
        self._send({'jsonrpc': '2.0', 'method': 'notifications/initialized'})
        self._send({'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call', 'params': {
            'name': 'zhi', 'arguments': {'message': message_text, 'predefined_options': options,
                                          'working_directory': '/Users/me/e2e:main'}}})
        self.result = self.p.stdout.readline() or 'EOF'

    def kill(self):
        try:
            self.p.kill()
        except Exception:
            pass


def write_config(home, hide_popup):
    cfg_dir = home / 'Library' / 'Application Support' / 'cunzhi'
    cfg_dir.mkdir(parents=True, exist_ok=True)
    cfg = {
        'telegram_config': {
            'enabled': True, 'hide_frontend_popup': hide_popup,
            'bots': [{'name': 'fake', 'bot_token': TOKEN, 'chat_id': str(CHAT),
                      'api_base_url': f'http://127.0.0.1:{PORT}/bot'}],
            'default_bot': 'fake', 'session_bot_mapping': {}, 'pending_sessions': [],
        },
        'audio_config': {'notification_enabled': False, 'custom_url': ''},
    }
    (cfg_dir / 'config.json').write_text(json.dumps(cfg, ensure_ascii=False, indent=2))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--bin-dir', default=str(pathlib.Path(__file__).resolve().parent.parent / 'target/release'))
    parser.add_argument('--work', default='/tmp/cunzhi-e2e-tg')
    parser.add_argument('--shots', default=None, help='目录；给了就在关键时刻 screencapture 整屏并记录提问窗口是否可见')
    args = parser.parse_args()
    shots = pathlib.Path(args.shots) if args.shots else None
    if shots:
        shots.mkdir(parents=True, exist_ok=True)

    def snap(name):
        if not shots:
            return
        time.sleep(1.5)
        subprocess.run(['screencapture', '-x', str(shots / f'{name}.png')])
        vis = subprocess.run(['osascript', '-e',
                              'tell application "System Events" to if exists process "等一下" then get (count of windows of process "等一下") else return -1'],
                             capture_output=True, text=True).stdout.strip()
        (shots / 'windows.log').open('a').write(f'{name}: 等一下 可见窗口数={vis}\n')
        print(f'   📸 {name}.png  等一下 可见窗口数={vis}')
    bin_dir = pathlib.Path(os.path.expanduser(args.bin_dir))
    work = pathlib.Path(args.work)
    if work.exists():
        shutil.rmtree(work)
    home = work / 'home'
    home.mkdir(parents=True)
    env = dict(os.environ, HOME=str(home), USER='cunzhi-e2e-tg', RUST_LOG='info')
    env.pop('MCP_LOG_FILE', None)

    # 12 条积压：最后一条是旧的「↗️发送」——修前它会把新卡片直接答掉
    for i in range(1, 13):
        push_update(i, 10 + i, '↗️发送' if i == 12 else f'旧消息{i}')

    server = http.server.ThreadingHTTPServer(('127.0.0.1', PORT), FakeTelegram)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    write_config(home, hide_popup=False)

    log_path = work / 'host.stderr.log'
    host = subprocess.Popen([str(bin_dir / '等一下'), '--queue-host'], env=env,
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=open(log_path, 'w'))
    clients = []
    ok = True
    try:
        time.sleep(2.5)  # 等提问窗口绑好 socket
        # ---- 场景 1：清积压在发卡片之前；旧「↗️发送」不答卡片 ----
        c1 = Client(bin_dir / '寸止', env, '第一张卡片：hello 会进来吗？', ['是', '否'])
        clients.append(c1)
        wait_for(lambda: sum(1 for m, _ in calls() if m == 'sendmessage') >= 2, 25, '卡片的两条消息发出')
        seq = [(m, p.get('offset')) for m, p in calls() if m in ('getupdates', 'sendmessage')]
        first_send = next(i for i, (m, _) in enumerate(seq) if m == 'sendmessage')
        drains = [i for i, (m, o) in enumerate(seq) if m == 'getupdates' and str(o) == '-1']
        assert drains and drains[0] < first_send, f'清积压应在发卡片之前，实际顺序: {seq}'
        print('✅ 1 getUpdates(offset=-1) 在第一条 sendMessage 之前')
        time.sleep(4)
        assert c1.result is None, f'旧的「↗️发送」把卡片答掉了: {c1.result}'
        print('✅ 2 积压的旧「↗️发送」没有答掉卡片')

        # ---- 场景 2：早于操作消息的文本被忽略；之后的文本 + 发送 答掉卡片 ----
        op_id = FakeTelegram.next_message_id - 1  # 操作消息 = 第二条 sendMessage
        push_update(13, 50, 'stale')             # message_id 50 < 操作消息 id
        push_update(14, op_id + 50, 'hello')
        push_update(15, op_id + 51, '↗️发送')
        wait_for(lambda: c1.result is not None, 25, '卡片被 hello + 发送 答掉')
        assert 'hello' in c1.result and 'stale' not in c1.result, f'回答不对: {c1.result}'
        print('✅ 3 回答含 hello、不含 stale：', c1.result.strip()[:120])

        # ---- 场景 3：getUpdates 409 不再静默 ----
        c2 = Client(bin_dir / '寸止', env, '第二张卡片：会看到 409 吗？', [])
        clients.append(c2)
        n_send = sum(1 for m, _ in calls() if m == 'sendmessage')
        wait_for(lambda: sum(1 for m, _ in calls() if m == 'sendmessage') >= n_send + 2, 25, '第二张卡片发出')
        FakeTelegram.fail_get_updates = True
        wait_for(lambda: 'getUpdates 失败' in log_path.read_text(errors='ignore'), 20, '提问窗口日志出现 getUpdates 失败')
        print('✅ 4 409 被记进日志（同一处会 emit telegram-status 给卡片）')
        snap('4a-409-yellow-bar')
        FakeTelegram.fail_get_updates = False
        time.sleep(6)  # 下一次 getUpdates 成功后应发 ok 清掉黄条
        snap('4b-recovered-no-bar')
        op_id = FakeTelegram.next_message_id - 1
        push_update(16, op_id + 60, 'after 409')  # 空内容的「发送」会被卡片拒绝，先给一句文本
        push_update(17, op_id + 61, '↗️发送')
        wait_for(lambda: c2.result is not None, 25, '恢复后第二张卡片被答掉')
        assert 'after 409' in c2.result, c2.result
        print('✅ 4b 恢复后监听继续工作')

        # ---- 场景 4：纯 Telegram 模式仍经提问窗口 ----
        write_config(home, hide_popup=True)
        c3 = Client(bin_dir / '寸止', env, '第三张卡片：纯 Telegram 模式', ['好'])
        clients.append(c3)
        n_send = sum(1 for m, _ in calls() if m == 'sendmessage')
        wait_for(lambda: sum(1 for m, _ in calls() if m == 'sendmessage') >= n_send + 2, 25, '纯 Telegram 模式卡片发出')
        procs = subprocess.run(['pgrep', '-fl', '等一下'], capture_output=True, text=True).stdout
        assert procs.count('--mcp-request') == 0, f'纯 Telegram 模式起了独立进程: {procs}'
        snap('5-hidden-mode-no-window')
        op_id = FakeTelegram.next_message_id - 1
        push_update(18, op_id + 70, 'from phone')
        push_update(19, op_id + 71, '↗️发送')
        wait_for(lambda: c3.result is not None, 25, '纯 Telegram 模式卡片被答掉')
        assert 'from phone' in c3.result, c3.result
        print('✅ 5 纯 Telegram 模式经提问窗口回答：', c3.result.strip()[:100])
    except AssertionError as e:
        ok = False
        print('❌', e)
        print('--- calls ---')
        for m, p in calls():
            print(m, {k: v for k, v in p.items() if k in ('offset', 'limit', 'text')})
        print('--- host stderr tail ---')
        print(log_path.read_text(errors='ignore')[-2000:])
    finally:
        for c in clients:
            c.kill()
        time.sleep(0.5)
        host.send_signal(signal.SIGTERM)
        try:
            host.wait(3)
        except subprocess.TimeoutExpired:
            host.kill()
        server.shutdown()
    print('结果:', 'PASS' if ok else 'FAIL', '| 日志:', log_path)
    sys.exit(0 if ok else 1)


if __name__ == '__main__':
    main()
