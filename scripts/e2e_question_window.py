#!/usr/bin/env python3
"""提问窗口端到端检查（ADR-0001）：起 N 个真实 `寸止` MCP 服务器并发调用 zhi。

用法：
  python3 scripts/e2e_question_window.py                      # 用 target/release/寸止，3 个提问，等你在窗口里回答
  python3 scripts/e2e_question_window.py --kill-after 8       # 8 秒后杀掉所有提问方，检查撤卡与窗口收起（不用点）
  python3 scripts/e2e_question_window.py --bin ~/.cargo/bin/寸止 --count 1   # 验全局安装

跑完看：`pgrep -fl 等一下` 应只有一个 `--queue-host`；
`lsof -U | grep cunzhi-queue` 里该进程的连接数 = 1（监听）+ 仍在等待的提问数。
每个提问方的返回写在 <out>/<名字>.json（被杀的是 EOF）。
注意：它会在真实桌面弹出卡片；和用户同时在窗口里操作会互相干扰。
"""
import argparse
import json
import pathlib
import subprocess
import threading
import time

SPECS = [
    ('a', '/Users/me/todo-dispatch:main', '第一个 agent：要不要继续重构？', ['继续', '先停']),
    ('b', '/Users/me/cunzhi:feature/single-window-queue', '第二个 agent：测试写好了，提交吗？', []),
    ('c', '/Users/me/elick:dev', '第三个 agent：这个接口名用哪个？', ['fetchUser', 'getUser']),
]


def ask(binary, out, name, workdir, message, options, procs):
    p = subprocess.Popen([str(binary)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL, text=True)
    procs[name] = p

    def send(obj):
        p.stdin.write(json.dumps(obj) + '\n')
        p.stdin.flush()

    send({'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {
        'protocolVersion': '2024-11-05', 'capabilities': {}, 'clientInfo': {'name': 'e2e', 'version': '0'}}})
    p.stdout.readline()
    send({'jsonrpc': '2.0', 'method': 'notifications/initialized'})
    send({'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call', 'params': {
        'name': 'zhi', 'arguments': {'message': message, 'predefined_options': options, 'working_directory': workdir}}})
    line = p.stdout.readline()
    (out / f'{name}.json').write_text(line or 'EOF')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--bin', default=str(pathlib.Path(__file__).resolve().parent.parent / 'target/release/寸止'))
    parser.add_argument('--count', type=int, default=3)
    parser.add_argument('--out', default='/tmp/cunzhi-e2e')
    parser.add_argument('--kill-after', type=float, default=None, help='秒；到时杀掉所有提问方')
    args = parser.parse_args()

    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    for f in out.glob('*.json'):
        f.unlink()
    procs = {}
    threads = []
    for spec in SPECS[:args.count]:
        t = threading.Thread(target=ask, args=(pathlib.Path(args.bin).expanduser(), out, *spec, procs))
        t.start()
        threads.append(t)
        time.sleep(0.4)  # 故意错开一点：第一个会拉起提问窗口，后面的在它启动期间连进来
    if args.kill_after is not None:
        time.sleep(args.kill_after)
        for p in procs.values():
            p.kill()
    for t in threads:
        t.join()
    for spec in SPECS[:args.count]:
        print(spec[0], (out / f'{spec[0]}.json').read_text()[:200])


if __name__ == '__main__':
    main()
