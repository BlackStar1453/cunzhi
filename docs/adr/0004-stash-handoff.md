# 寄存：交接文档登记给寸止，以后在托盘一键接着做

终端里有没做完、但现在不做的事，一直开着终端占内存，开多了找不到，时间久了也忘了要做什么。新增「寄存」：终端里运行 `/stash`，写交接文档、登记给寸止、关掉终端；以后在托盘「寄存（N）…」打开寄存窗口，查看后按「开始」开新终端接着做。

## 决定

- **命令 `/stash`**（用户级，`~/.claude/commands/stash.md`）：交接文档的写法和位置与 `/handoff` 第 1 节相同（`docs/handoff/` 并只提交这一个文件，否则 `.handoff/<日期>-<主题>.md` 不提交）。然后运行 `~/.claude/scripts/stash.sh`：登记，再关掉当前终端。
- **登记方式**：每项一个 JSON 文件，放在 `dirs::config_dir()/cunzhi/stash/<id>.json`（与 `config.json` 同根，macOS 是 `~/Library/Application Support/cunzhi/stash/`）。字段：`id`、`project`（绝对路径）、`doc`（相对项目的路径）、`title`、`summary`、`branch`、`created_at`。文档正文不进 JSON，窗口按需读文件。寸止不在运行也能寄存。
- **刷新**：不加 `notify` 依赖。提问窗口进程每 3 秒重扫目录（解析每个 JSON，寄存项很少，代价很小），有变化就更新托盘菜单项文字并给寄存窗口发 `stash-updated`；开始 / 删除后立即重扫。
- **寄存窗口**：label `stash`，由托盘按需创建，前端按窗口 label 渲染 `StashView`（单入口，不加路由）。左边列表，右边用 markdown-it 渲染交接文档，按钮「开始」「删除」。
- **开始**：调 `~/.claude/scripts/open-handoff.sh <项目> <文档>`（开新 Terminal 窗口跑 `cd <项目> && ccd "查看 <文档>，继续后续任务"`，最多等 20 秒确认 claude 起来）。退出码 0 才删 JSON；非 0 保留并在窗口提示。不关任何窗口。
- **脚本拆分**：原 `handoff.sh` 拆成 `open-handoff.sh`（开 + 等）与 `close-current-terminal.sh`（沿父进程找到 claude 并关它所在窗口）；`handoff.sh` 顺序调用两者，行为不变；`stash.sh` 只调后者。
- 托盘项只在提问窗口进程（`--queue-host`）里有；数字用菜单项文字显示，不占托盘标题（那是卡片队列的计数）。

## Considered Options

- 子菜单里直接「开始 / 用编辑器打开 / 删除」，不做窗口：看不了内容，忘了要做什么时帮助不大。
- 开始后保留并标「已开始」或移到「历史」：用户选了开始成功即移除，交接文档本身留在项目里，需要时还能找到。
- 在 Rust 里重写开终端 + 等待逻辑：与 `handoff.sh` 重复，两处要同步维护。
- `notify` 监视目录：多一个依赖，3 秒轮询已够用。

## Consequences

- 寸止依赖 `~/.claude/scripts/open-handoff.sh` 与 `ccd` 别名（zsh 交互 shell）；脚本缺失时「开始」报错、寄存项保留。
- 从寸止进程调 `osascript` 控制 Terminal，第一次会弹 macOS「自动化」授权。
