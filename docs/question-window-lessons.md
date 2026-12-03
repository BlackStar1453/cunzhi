# 提问窗口：不变量、踩过的坑与验证方法

ADR-0001（唯一提问窗口 + 卡片队列）落地时，经 Codex 五轮审查修掉 13 个问题。下次改提问窗口、卡片、Telegram 同步或安装流程前先读这份。用词按 `CONTEXT.md`。

## 一、根本原因：从「一次一进程」变成「一个常驻进程」

原来每次提问一个 `等一下` 进程，进程边界天然隔离了卡片、配置和 Telegram 监听。改成常驻进程后，**所有隔离都要靠代码保证**。前四轮审查的问题几乎全是这个原因，而逐个补时序漏洞一直修不完，直到第四轮改成「按卡片编号隔离」才收敛。

**改动前先问自己**：这段代码在「一个进程里前后出现多张卡片」时，会不会把 A 的东西带给 B？

## 二、必须保持的不变量

| 不变量 | 落在哪里 |
|---|---|
| 每个跨卡片的异步产物（事件、同步、监听）都带**卡片编号**（即提问 `request.id`），消费方只认属于当前卡片的 | `emit_card_event`（telegram/commands.rs）、`McpPopup.handleTelegramEvent` |
| 队列通知串行发出，每次都**重新读最新队列**；「队首变了」与**上次通知**比较，不与改动前比较 | `QueueHost::notify_latest`（queue/host.rs） |
| 通知回调里有窗口 show/hide/is_visible（要主线程执行）→ 碰队列的 Tauri 命令必须是 `async`，托盘菜单里对队列的操作放进 `async_runtime::spawn` | queue/window.rs |
| 前端换卡片**同步**替换界面状态，提示音、Telegram 另外触发；不能等异步读配置后再设 `mcpRequest` | `useMcpHandler.checkMcpMode` 的 head watch |
| `McpPopup` 按 `request.id` 做 `key` 重建，子组件自己保存的输入状态随之清空 | AppContent.vue |
| 组件里 `await listen()` / `await onMoved()` 注册的监听：卸载后才完成注册的，要立即注销 | McpPopup.vue、PopupInput.vue 的 `unmounted` 标志 |
| 启动时的队列快照：读取期间收到过推送就丢弃快照 | `startQuestionQueue` |
| Telegram 同步：「确认仍是队首 → 停旧监听 → 领编号」在同一把锁内；装监听前再核对一次；队首没变时不停掉它自己的同步 | `ActiveSync`、`begin_telegram_sync`、`stop_telegram_listener_unless` |
| Telegram 监听只认本卡片那条选项消息上的按钮；前端只接受本卡片的选项 | `start_telegram_listener` 的 `own_message_id`、`handleOptionToggle` |
| 常驻窗口每次用配置前从磁盘重读（设置可能在另一个进程里改了） | `start_telegram_sync`、`McpPopup.loadReplyConfig` 里的 `reload_config` |
| 托管方选举用 `<socket>.lock` 文件锁（`File::try_lock`），**不要**用「连不上就删 socket 重绑」：两个进程同时启动时，会把活着的托管方误删成孤儿 | `bind_host`（queue/client.rs） |

锁顺序（当前无环）：`ACTIVE_SYNC → 队列 inner`；`notified_head → 队列 inner（读完即释放）→ ACTIVE_SYNC`；`notified_head → 飞书 UPDATES`（只往 mpsc 里塞，叶子锁）。任何地方都不要在持有队列 inner 锁时去拿别的锁。

## 三、13 个问题速查（按轮）

1. 通知在锁外发出会乱序，前端被清空、窗口收起，但后端还有卡片在等（HIGH）
2. 换卡片后 `PopupInput` 残留上一张的文本、选项、图片，会发给下一个 agent（HIGH）
3. Telegram 旧监听晚于新卡片才停，旧卡片的按钮会回答新卡片（HIGH）
4. `showMcpDialog` 的异步结果迟到，把界面盖回已撤销的卡片（MEDIUM）
5. 迟到的旧卡片同步停掉新卡片的监听，把自己装上（HIGH）
6. 组件卸载时 `listen()` 还没返回，监听泄漏，一次操作回答了两张卡片（HIGH）
7. 启动快照比推送旧，却覆盖了推送（MEDIUM）
8. Telegram 聊天里其他卡片的历史按钮被当前监听接受（HIGH）
9. 首检与领编号不原子，旧同步把新同步作废（MEDIUM）
10. 常驻进程一直用旧的 Telegram 配置（MEDIUM）
11. 已在途、没带卡片编号的 Telegram 事件回答了下一张卡片；`abort()` 拦不住已经在执行的同步代码（HIGH）
12. 首张卡片刚启动的同步，被迟到的「同一队首」通知停掉，且不会重启（MEDIUM）
13. 「继续」提示词沿用旧配置（MEDIUM）

另有 LOW：PopupInput 迟到注册的监听泄漏（已修）。

## 四、编译、安装与验证

- **编译必须带 `--features tauri/custom-protocol`**：`cargo build --release --features tauri/custom-protocol`。不带时前端不会打包进程序，窗口会去连开发服务器 `localhost:5176`，结果**白屏**。`install.sh` 就是不带的写法，别用它装。
  - 核对是否打包进去：`strings target/release/等一下 | grep -o 'assets/index-[^.]*\.js'` 应与 `dist/assets/` 下的文件名一致。
  - 改了前端要先 `pnpm build`，再 cargo 编译（产物是编译时嵌入的）。
- **安装到全局**（MCP 配置里的 `寸止` 解析到 `~/.cargo/bin`）：先备份到 `~/.cargo/bin-backup/`，再「复制成临时文件 + `mv -f`」原子替换。正在跑的旧会话不受影响。
  - **会话里的 `寸止` 进程在会话启动时就固定了**：升级后，旧会话仍跑旧版 `寸止`，它每次提问都调 `等一下 --mcp-request`。为此 `--mcp-request` 做了兼容垫片：先把提问转交提问窗口排队，再把回答按原格式打到 stdout，旧会话**不用重启**也进卡片队列；提问窗口起不来才自己弹窗。改 `--mcp-request` 时要保住这个转交与输出格式。
  - 判断谁在用旧版：`lsof -p <pid> | awk '$4=="txt"'` 看 `寸止` 进程的可执行文件 inode 是否等于 `ls -i ~/.cargo/bin/寸止`。
  - 验证旧会话路径：用 `~/.cargo/bin-backup/` 里的旧 `寸止` 发一次 MCP 调用；设 `USER=<别名>` 可换一个独立 socket，配一个 Python 假托管方就能不点窗口验完整往返。
- **端到端**：`python3 scripts/e2e_question_window.py`（说明见脚本头部）。用 `--kill-after` 可以不点窗口就验撤卡和收起。它会在真实桌面弹卡片，用户同时在点会互相干扰。
- **看前端报错**：release 包没有开发者工具，前端错误会被吞掉。临时用 `--features tauri/custom-protocol,tauri/devtools` 编译，并在 `setup_question_window` 里调 `open_devtools()`，看 Console。
  - 这次「前端退回设置页」就是这样定位到 `Command queue_is_host not found` 的：命令注册的字符串替换没命中，也没报错。**用脚本批量改代码时，每处替换都要断言命中。**
- 新增 Tauri 命令要同时加进 `app/builder.rs` 的 `generate_handler!`，漏了不会编译报错，只会运行时 `not found`。

## 五、用 Codex 做审查

- `codex review --base main` **不能**同时带自定义说明；要带说明就用 `codex exec -s read-only "<说明，让它自己跑 git diff main...HEAD>" < /dev/null`，后台跑时必须 `< /dev/null`。
- 让它把「本分支新引入」和「main 本来就有」分开列，并只统计能给出具体失败时序的 HIGH/MEDIUM，否则每轮都会混入旧问题和纯理论问题。
- 每条结论都要自己对照代码核实再修；它的静态分析没跑过真实 GUI 和 Telegram。

## 六、Telegram 监听（ADR-0003 后）

第六节原来记的两个问题已随 ADR-0003 修掉：监听直接复用发卡片的那个 `TelegramCore`（同一 Bot、同一 API 地址）；起监听前先 `getUpdates(offset=-1)` 清积压拿基准 offset，**再**发卡片，所以卡片发出后的每条回复都能收到，之前积压的旧消息也不会当成本卡片的输入。

新增的不变量：

| 不变量 | 落在哪里 |
|---|---|
| 顺序固定：清积压 → 发选项消息 → 发操作消息 → 起监听（带基准 offset 与操作消息 ID）。任何一步不要调换 | `start_telegram_sync`（telegram/commands.rs）、`handle_telegram_only_mcp_request`（telegram/mcp_handler.rs） |
| 文本回复只认操作消息之后的（`guard::text_is_for_card`）；按钮只认本卡片那条选项消息 | 两个监听循环的 `Message` 分支 |
| 同一 Bot token 同一时刻只有一个 getUpdates：监听前拿 `<tmp>/cunzhi-telegram-<哈希>.lock`（`guard::ListenerLease`），拿不到就不监听并告诉卡片 | 两个监听函数开头 |
| 轮询出错不静默：warn 日志 + `telegram-status` 事件（带卡片编号），卡片上显示；恢复后发 `ok` 清掉 | `start_telegram_listener` 的 `Err` 分支、`McpPopup.setupTelegramStatusListener` |
| 纯 Telegram 模式（`hide_frontend_popup`）也走提问窗口：`ask_user` 与 `--mcp-request` 垫片不再绕过；提问窗口在该模式下不自动弹出（`queue/window.rs` 的 `telegram_only_mode`），托盘仍可打开 | mcp/handlers/popup.rs、app/cli.rs、queue/window.rs |

验证时的一个技巧：Bot 的 `api_base_url` 可以指到本地假 Telegram 服务，用它记录调用顺序、喂积压更新，就能不碰真 Telegram 验清积压与过滤。

## 七、手机端 IM 路由（ADR-0007 后）

| 不变量 | 落在哪里 |
|---|---|
| IM 上的回答由后端直接交 `QueueHost`，答上了才回「发送成功」；旧的一次一进程弹窗（没有 QueueHost）照旧先回反馈再交前端 | `im/buttons.rs`、`im/answer.rs::submit_with_saved_config` |
| 卡片离开的原因（谁答的 / 已撤销）跟着 `QueueChange.resolved` 走，只在通知里取一次（`notify_latest` 里 take） | `queue/host.rs` |
| 新订阅方（飞书刚连上）要全量时调 `QueueHost::renotify`，不自己取快照：自己取的快照可能排在更新的通知后面 | `im/feishu/host.rs::connect` |
| 飞书卡片发送失败 → 路由器当作没推送过（`post_failed`），下次队列变化重发；在那之前不引用打字不会答到它 | `im/router.rs`、`im/hub.rs` |
| 飞书 HTTP 不走系统代理（梯子挂了也要能用）；端到端用 `CUNZHI_FEISHU_BASE_URL` 指向假飞书（`scripts/e2e_feishu_fake.py`） | `im/feishu/api.rs` |
