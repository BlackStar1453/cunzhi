# 0007 手机端改为「IM 路由器」：后端直接回答 + 飞书 + 打字即回答

日期：2026-12-03 · 状态：已接受（第 1–5 步待实施；第 6–7 步用一周后再定）

## 背景

用户要在手机和电脑之间无缝切换 Claude Code 任务：出门时仍能回答卡片、追加指令。官方 Remote Control 和 Telegram 都要翻墙，所以手机主入口改用 cunzhi + 国内 IM。RC 只作备用：全局开 `remoteControlAtStartup`，原来的 `enableRemoteControl` 不是官方键。

代码审查（只读）发现的问题：
- 手机回答要绕到提问窗口前端（`telegram-event` → `McpPopup.handleSubmit` → `queue_answer`）。后端先回「✅ 发送成功」，前端遇到 `!canSubmit` 或窗口被节流时就静默丢弃（`telegram/commands.rs:549-561`，`McpPopup.vue:86-91,295`）。
- 只推队首卡片。手机上打的字只会覆盖输入框，不会提交（`core.rs:286-293`）。
- 先答先得已经由 `QueueHost::answer` 保证（`queue/host.rs:160-169`），但另一端不会标「已回答」。
- 没有 IM 抽象层。`session_id` 实际是工作目录，同一目录下的多个会话分不开。

## 决策

- D1 飞书自建应用机器人，走长连接。Telegram 迁入 trait 后冻结，不再加功能。
- D2 推送所有待答卡片，先答先得。答完后其它入口的卡片原地改成「已在 X 端回答」。提问窗口照常弹出。
- D3 打字即回答。路由规则：引用了某张卡片 → 归那张；没引用且只有 1 张 → 自动归它；多张 → 反问；0 张 → 当作发给会话的消息。纯数字映射为选项。
- D4 主动消息：存进按 session_id 分的收件箱。会话运行中由 PostToolUse hook 注入，回合结束时由 Stop hook（block + reason）注入。tmux 里的空闲会话用 send-keys 注入，普通终端里的空闲会话只发提醒。Channels 暂不用：要带 dangerous 启动开关，多会话路由也没有文档。
- D5 `/new <目录> <任务>` 在 tmux 里起交互式 claude，不开 Terminal 窗口。
- D6 只认用户本人的 IM 账号；`/new` 只接受白名单目录；权限模式同平时。
- D7 zhi 请求补上 Claude session_id。
- 不做「离开模式」或「超时降级到 AskUserQuestion」：两端同时推送后不需要。

## 实施顺序

1. IM 回答改为后端直接调 `QueueHost::answer`，不再经过前端（修「发送没传回来」）
2. 抽出 `trait ImChannel`（发卡片 / 标记已回答 / 事件流），把 Telegram 迁进去，行为不变
3. 推送所有卡片，加「已回答」标记
4. 打字即回答的路由
5. 飞书长连接
6. （待定）session_id + 收件箱 + hooks
7. （待定）`/new` + tmux

思路图：`show-me-mobile-handoff.html`（仓库根）。

## 实现细节（2026-12-03 盘问确定）

- IM 回答由后端组装后直接调 `QueueHost::answer`：和提问窗口一样，末尾拼上「上下文追加」条件提示词（按 `sort_order`，开关开用 `template_true`，关用 `template_false`）；`metadata.source` 写 `telegram` / `telegram_continue`（飞书写 `feishu`）；第一版不支持图片。答案为空、卡片已不在时，手机上明确报错，不再先回「发送成功」。
- Telegram 只做第 1、2 步：继续**一次只推队首一张**、按按钮提交（与 ADR-0003 的偏好一致）。第 3 步（推送所有卡片、「已在 X 端回答」）和第 4 步（打字即回答）只给飞书；飞书接上之前，先用假通道做单元测试。
- 打字即回答时文字直接答掉卡片，不再留草稿，所以不会挡住无人值守。多张卡片反问「答哪张」期间不暂停计时；被自动回复掉的卡片从候选里消失，之后再选它会提示「已被自动回复」。
- 纯数字映射为选项：`2` = 第 2 个；`1 3`、`1,3` = 多选；数字后面带文字（`2 先别推`）= 选项 + 补充说明；超出范围的数字按普通文字处理。
