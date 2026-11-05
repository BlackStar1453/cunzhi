# cunzhi（寸止）fork

fork 自 `imhuso/cunzhi`（remote `imhuso`），自己的仓库是 `origin`。先读 `CONTEXT.md`（用词）→ `docs/adr/`（决策）；老文档 `ARCHITECTURE.md` 描述的是上游原始结构。
**改提问窗口 / 卡片 / Telegram 同步 / 安装流程前，先读 `docs/question-window-lessons.md`**（不变量、踩过的 13 个坑、验证方法）。

## 命令

- Rust 检查 / 测试：`cargo check`、`cargo test --lib`
- 前端构建：`pnpm build`（vite，产物在 `dist/`，编译时嵌入程序，改前端后要先跑）；lint：`pnpm lint`（上游文件有既存的行尾空格报错）
- 发布编译：`cargo build --release --features tauri/custom-protocol`。**不带这个 feature 会白屏**；`install.sh` 就是不带的写法，别用
- 全局安装：备份到 `~/.cargo/bin-backup/` 后，把 `target/release/{寸止,等一下}` 复制成临时文件再 `mv -f` 到 `~/.cargo/bin/`（原子替换，不影响正在跑的会话）
- 端到端：`python3 scripts/e2e_question_window.py [--kill-after 8] [--bin ~/.cargo/bin/寸止]`（会在真实桌面弹卡片）
- 开发运行：`cargo tauri dev`（`寸止` = MCP 服务器，`等一下` = 界面；`等一下 --queue-host` = 提问窗口，`等一下 --mcp-request <文件>` = 旧的一次一进程弹窗）

## 规则

- 自己的改动尽量放进独立模块（如 `src/rust/queue/`），少改上游文件，方便以后合 `imhuso/main`。
- 用词按 `CONTEXT.md`：提问 / 卡片 / 卡片队列 / 提问窗口 / 待会处理。
- 提问窗口是常驻进程：跨卡片的异步产物（事件、同步、监听）一律带卡片编号，只认当前卡片的（ADR-0001、lessons 第二节）。
- 新增 Tauri 命令要加进 `app/builder.rs` 的 `generate_handler!`，漏了不报编译错，只会运行时 `not found`；用脚本批量改代码时，每处替换都要断言命中。
- `等一下 --mcp-request` 是兼容入口：还没重启的旧会话靠它把提问转交提问窗口（回答按原格式打到 stdout）；纯 Telegram 模式、Windows、提问窗口起不来时它才自己弹窗。改它要保住这两条。
