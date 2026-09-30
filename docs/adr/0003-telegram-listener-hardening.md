# Telegram 监听硬化：先清积压再发卡片、只认本卡片之后的回复、同一 Bot 只许一个监听

多个 agent 并发提问时，卡片经提问窗口排队、一次只同步一张到 Telegram（ADR-0001），卡片与回答本身不会串。但监听这一层有两处会让回答丢失或串卡，且纯 Telegram 模式（`hide_frontend_popup`）绕过提问窗口、每个 `寸止` 进程各起一个监听，同一 Bot token 会互相抢 getUpdates（Telegram 返回 409 Conflict），错误又被静默吞掉。用户决定：**一次只处理一张、用默认 Bot**，不做 Telegram 侧的多卡体验；但要把监听修稳，并为以后开纯 Telegram 模式做准备。

## 决定

- **先清积压，再发卡片**：起监听前用 `getUpdates(offset=-1)` 把 Telegram 那边积压的更新一次性作废，拿到基准 offset，**然后**才发选项消息和操作消息。原来是先发消息、再 `limit(10)` 跳过——卡片刚发出时的回复落在跳过范围里会被吞（要重发一次）；积压超过 10 条时多出来的旧消息会被当作新卡片的输入，一条旧的「↗️发送」能把新卡片直接答掉。
- **文本回复只认操作消息之后的**：`handle_text_message` 传入本卡片操作消息的 ID，早于它的文本一律忽略；按钮仍只认本卡片那条选项消息（ADR-0001 已有）。
- **同一 Bot token 同一时刻只许一个监听**：监听前拿 `<tmp>/cunzhi-telegram-<token 哈希>.lock` 文件锁（与提问窗口托管方选举同一机制）。拿不到就不起监听，记日志并告诉前端。
- **轮询错误不再静默**：监听循环里的错误记 warn 日志，并以 `telegram-status` 事件（带卡片编号）通知前端，卡片上显示「Telegram 监听异常：…」；恢复后清掉。
- **纯 Telegram 模式也走提问窗口**：`ask_user` 与 `--mcp-request` 垫片不再因为 `hide_frontend_popup` 绕过提问窗口；提问窗口在该开关打开时不弹出窗口（托盘仍可手动打开），只发 Telegram。这样纯 Telegram 模式下也是全局一个监听。Windows 与提问窗口起不来时仍走每进程自己的监听，靠上面的文件锁避免互抢。

## Considered Options

- 只修 `limit(10)` 改成循环读空：解决旧消息串卡，但「刚发出就回复被吞」还在——根因是先发消息后取基准，顺序必须反过来。
- 用 `drop_pending_updates`（`deleteWebhook` 的参数）清积压：多一次无关 API 调用，且会动 webhook 设置；`offset=-1` 是 getUpdates 自带语义，够用。
- 按 Bot token 起全局单例监听、所有卡片共用：改动面大，且与 ADR-0001「监听随队首换」的模型冲突。
- Telegram 侧加「稍后」、显示队列长度：用户明确不需要（一次只处理一张更专注），不做。

## Consequences

- `start_telegram_sync` 里发消息与起监听的顺序变了：清积压 → 发选项消息 → 发操作消息 → 起监听（带基准 offset 与操作消息 ID）。
- 新模块 `src/rust/telegram/guard.rs` 承载基准 offset 计算、消息过滤判定、监听锁；纯函数有单元测试。
- 前端 `McpPopup` 多监听一个 `telegram-status` 事件，按卡片编号过滤。
- `docs/question-window-lessons.md` 第六节的「监听初始化丢回复」一条随本 ADR 关闭。
