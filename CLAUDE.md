# cunzhi（寸止）fork

fork 自 `imhuso/cunzhi`（remote `imhuso`），自己的仓库是 `origin`。先读 `CONTEXT.md`（用词）→ `docs/adr/`（决策）；老文档 `ARCHITECTURE.md` 描述的是上游原始结构。

## 命令

- Rust 检查 / 测试：`cargo check`、`cargo test --lib`
- 前端构建：`pnpm build`（vite，产物在 `dist/`）；lint：`pnpm lint`
- 开发运行：`cargo tauri dev`；本机安装两个命令：`./install.sh`（`寸止` = MCP 服务器，`等一下` = 界面）

## 规则

- 自己的改动尽量放进独立模块（如 `src/rust/queue/`），少改上游文件，方便以后合 `imhuso/main`。
- 用词按 `CONTEXT.md`：提问 / 卡片 / 卡片队列 / 提问窗口 / 稍后。
