use crate::config::{save_config, AppState, TelegramConfig, TelegramBotConfig, PendingSession};
use crate::constants::telegram as telegram_constants;
use crate::telegram::{
    guard, handle_callback_query, handle_text_message, TelegramCore,
};
use crate::log_important;
use std::collections::HashMap;
use tauri::{AppHandle, Emitter, Manager, State};
use teloxide::prelude::*;

/// 获取Telegram配置
#[tauri::command]
pub async fn get_telegram_config(state: State<'_, AppState>) -> Result<TelegramConfig, String> {
    let config = state
        .config
        .lock()
        .map_err(|e| format!("获取配置失败: {}", e))?;
    Ok(config.telegram_config.clone())
}

/// 设置Telegram配置
#[tauri::command]
pub async fn set_telegram_config(
    telegram_config: TelegramConfig,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    {
        let mut config = state
            .config
            .lock()
            .map_err(|e| format!("获取配置失败: {}", e))?;
        config.telegram_config = telegram_config;
    }

    // 保存配置到文件
    save_config(&state, &app)
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;

    Ok(())
}

/// 记录会话请求
#[tauri::command]
pub async fn record_session(
    session_id: String,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    log_important!(info, "📝 收到记录会话请求，session_id: {}", session_id);
    log_important!(info, "📝 session_id 长度: {}", session_id.len());
    log_important!(info, "📝 session_id 字节: {:?}", session_id.as_bytes());

    {
        let mut config = state
            .config
            .lock()
            .map_err(|e| format!("获取配置失败: {}", e))?;

        log_important!(info, "📝 调用 record_session_request");
        config.telegram_config.record_session_request(&session_id);

        log_important!(info, "📝 当前 pending_sessions: {:?}", config.telegram_config.pending_sessions);
    }

    // 保存配置到文件
    log_important!(info, "📝 开始保存配置");
    save_config(&state, &app)
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;

    log_important!(info, "✅ 会话已记录并保存: {}", session_id);
    Ok(())
}

/// 测试Telegram Bot连接（使用默认 bot 的 API URL）
#[tauri::command]
pub async fn test_telegram_connection_cmd(
    bot_token: String,
    chat_id: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    // 获取默认 bot 的 API URL 配置
    let api_url = {
        let config = state
            .config
            .lock()
            .map_err(|e| format!("获取配置失败: {}", e))?;

        // 尝试从默认 bot 获取 API URL，如果没有则使用默认值
        config.telegram_config.get_default_bot()
            .map(|bot| bot.api_base_url.clone())
            .unwrap_or_else(|| telegram_constants::API_BASE_URL.to_string())
    };

    // 使用默认API URL时传递None，否则传递自定义URL
    let api_url_option = if api_url == telegram_constants::API_BASE_URL {
        None
    } else {
        Some(api_url)
    };

    crate::telegram::core::test_telegram_connection_with_api_url(&bot_token, &chat_id, api_url_option.as_deref())
        .await
        .map_err(|e| e.to_string())
}

/// 自动获取Chat ID（通过监听Bot消息）
#[tauri::command]
pub async fn auto_get_chat_id(
    bot_token: String,
    app_handle: AppHandle,
) -> Result<(), String> {
    // 获取API URL配置
    let mut bot = Bot::new(bot_token.clone());

    if let Some(state) = app_handle.try_state::<AppState>() {
        if let Ok(config) = state.config.lock() {
            // 尝试从默认 bot 获取 API URL
            if let Some(default_bot) = config.telegram_config.get_default_bot() {
                let api_url = &default_bot.api_base_url;
                if api_url != telegram_constants::API_BASE_URL {
                    if let Ok(url) = reqwest::Url::parse(api_url) {
                        bot = bot.set_api_url(url);
                    }
                }
            }
        }
    }

    // 发送事件通知前端开始监听
    if let Err(e) = app_handle.emit("chat-id-detection-started", ()) {
        log_important!(warn, "发送Chat ID检测开始事件失败: {}", e);
    }

    // 启动临时监听器来获取Chat ID
    let app_handle_clone = app_handle.clone();
    tokio::spawn(async move {
        let mut timeout_count = 0;
        const MAX_TIMEOUT_COUNT: u32 = 30; // 30秒超时

        loop {
            match bot.get_updates().send().await {
                Ok(updates) => {
                    for update in updates {
                        if let teloxide::types::UpdateKind::Message(message) = update.kind {
                            let chat_id = message.chat.id.0.to_string();
                            let chat_title = message.chat.title().unwrap_or("私聊").to_string();
                            let username = message.from.as_ref()
                                .and_then(|u| u.username.as_ref())
                                .map(|s| s.as_str())
                                .unwrap_or("未知用户");

                            // 发送检测到的Chat ID到前端
                            let chat_info = serde_json::json!({
                                "chat_id": chat_id,
                                "chat_title": chat_title,
                                "username": username,
                                "message_text": message.text().unwrap_or(""),
                            });

                            if let Err(e) = app_handle_clone.emit("chat-id-detected", chat_info) {
                                log_important!(warn, "发送Chat ID检测事件失败: {}", e);
                            }

                            return; // 检测到第一个消息后退出
                        }
                    }
                }
                Err(e) => {
                    log_important!(warn, "获取Telegram更新失败: {}", e);
                }
            }

            // 超时检查
            timeout_count += 1;
            if timeout_count >= MAX_TIMEOUT_COUNT {
                if let Err(e) = app_handle_clone.emit("chat-id-detection-timeout", ()) {
                    log_important!(warn, "发送Chat ID检测超时事件失败: {}", e);
                }
                break;
            }

            tokio::time::sleep(tokio::time::Duration::from_secs(1)).await;
        }
    });

    Ok(())
}

/// 发送Telegram消息（供其他模块调用）
pub async fn send_telegram_message(
    bot_token: &str,
    chat_id: &str,
    message: &str,
) -> Result<(), String> {
    send_telegram_message_with_markdown(bot_token, chat_id, message, false).await
}

/// 发送支持Markdown的Telegram消息
pub async fn send_telegram_message_with_markdown(
    bot_token: &str,
    chat_id: &str,
    message: &str,
    use_markdown: bool,
) -> Result<(), String> {
    let core =
        TelegramCore::new(bot_token.to_string(), chat_id.to_string()).map_err(|e| e.to_string())?;

    core.send_message_with_markdown(message, use_markdown)
        .await
        .map_err(|e| e.to_string())
}

/// 启动Telegram同步（完整版本）
#[tauri::command]
pub async fn start_telegram_sync(
    message: String,
    predefined_options: Vec<String>,
    is_markdown: bool,
    bot_name: Option<String>, // 可选的 bot 名称
    session_id: Option<String>, // 可选的 session_id
    request_id: Option<String>, // 提问编号：提问窗口里用来确认仍是队首（ADR-0001）
    state: State<'_, AppState>,
    app_handle: AppHandle,
) -> Result<(), String> {
    log_important!(info, "🔍 start_telegram_sync 参数:");
    log_important!(info, "  - bot_name: {:?}", bot_name);
    log_important!(info, "  - session_id: {:?}", session_id);

    // 提问窗口里只同步队首卡片：迟到的旧卡片同步直接放弃，不去停掉新卡片的监听（ADR-0001）
    let Some(generation) = begin_telegram_sync(&app_handle, request_id.as_deref()) else {
        return Ok(());
    };

    // 提问窗口常驻：每次同步前从磁盘重读配置，设置进程里改过的开关、Bot 立即生效
    if crate::queue::is_host_mode() {
        if let Err(e) = crate::config::load_config(&state, &app_handle).await {
            log_important!(warn, "提问窗口重读配置失败，沿用内存配置: {}", e);
        }
    }

    // 获取Telegram配置和指定的 bot
    let (enabled, bot_config, continue_reply_enabled) = {
        let config = state
            .config
            .lock()
            .map_err(|e| format!("获取配置失败: {}", e))?;

        if !config.telegram_config.enabled {
            return Ok(());
        }

        // 根据 bot_name 或 session_id 获取对应的 bot 配置
        // 优先级：bot_name > session_id 映射 > 默认 bot
        let bot = if let Some(name) = &bot_name {
            // 1. 如果明确指定了 bot_name，使用指定的 bot
            log_important!(info, "  ✅ 使用指定的 Bot: {}", name);
            config.telegram_config.get_bot(name)
                .ok_or_else(|| format!("Bot '{}' 不存在", name))?
        } else if let Some(sid) = &session_id {
            // 2. 如果提供了 session_id，尝试从映射中获取对应的 bot
            let bot = config.telegram_config.get_bot_for_session(Some(sid))
                .ok_or_else(|| "没有可用的 Bot 配置".to_string())?;
            log_important!(info, "  ✅ 根据 session_id 选择 Bot: {}", bot.name);
            bot
        } else {
            // 3. 否则使用默认 bot
            let bot = config.telegram_config.get_default_bot()
                .ok_or_else(|| "没有可用的 Bot 配置".to_string())?;
            log_important!(info, "  ✅ 使用默认 Bot: {}", bot.name);
            bot
        };

        (
            config.telegram_config.enabled,
            bot.clone(),
            config.reply_config.enable_continue_reply,
        )
    };

    if !enabled {
        return Ok(());
    }

    // 使用默认API URL时传递None，否则传递自定义URL
    let api_url_option = if bot_config.api_base_url == telegram_constants::API_BASE_URL {
        None
    } else {
        Some(bot_config.api_base_url.clone())
    };

    // 创建Telegram核心实例
    let core = TelegramCore::new_with_api_url(
        bot_config.bot_token.clone(),
        bot_config.chat_id.clone(),
        api_url_option
    ).map_err(|e| format!("创建Telegram核心失败: {}", e))?;

    // 先把 Telegram 那边积压的更新作废、拿到基准 offset，再发卡片（ADR-0003）：
    // 卡片发出后的每一条回复都在基准之后，不会被跳过；之前积压的旧消息也不会当成本卡片的输入
    let baseline_offset = match guard::drain_pending(&core.bot).await {
        Ok(offset) => offset,
        Err(e) => {
            log_important!(warn, "清理 Telegram 积压更新失败，从 0 开始: {}", e);
            0
        }
    };

    // 发送选项消息
    let own_message_id = core
        .send_options_message_with_id(&message, &predefined_options, is_markdown)
        .await
        .map_err(|e| format!("发送选项消息失败: {}", e))?;

    // 短暂延迟确保消息顺序
    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

    // 发送操作消息；它的 ID 是文本回复的分界线，之前的文本不算本卡片的
    let operation_message_id = core
        .send_operation_message(continue_reply_enabled)
        .await
        .map_err(|e| format!("发送操作消息失败: {}", e))?;

    // 启动消息监听（根据是否有预定义选项选择监听模式）
    let app_handle_clone = app_handle.clone();

    // 发送期间队首又换了（编号已过期或已不是队首）：不再装监听，免得回答串到别的卡片
    let mut active = ACTIVE_SYNC.lock().unwrap();
    if active.generation != generation
        || !crate::queue::window::is_current_card(&app_handle, request_id.as_deref())
    {
        return Ok(());
    }
    let listener_request_id = request_id.clone();
    let handle = tokio::spawn(async move {
        // 使用统一的监听器，传递选项参数
        match start_telegram_listener(
            core,
            app_handle_clone,
            predefined_options,
            own_message_id,
            Some(operation_message_id),
            baseline_offset,
            listener_request_id,
        )
        .await
        {
            Ok(_) => {}
            Err(e) => log_important!(warn, "Telegram消息监听出错: {}", e),
        }
    });
    active.handle = Some(handle);

    Ok(())
}

/// 当前这次 Telegram 同步属于哪张卡片（ADR-0001）：
/// generation 每开始或停掉一次就加一，还在发送中的旧同步据此知道自己已过期
struct ActiveSync {
    generation: u64,
    request_id: Option<String>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

static ACTIVE_SYNC: std::sync::Mutex<ActiveSync> =
    std::sync::Mutex::new(ActiveSync { generation: 0, request_id: None, handle: None });

/// 开始一次同步：确认仍是队首、停掉上一张的监听、领新编号，都在同一把锁内完成；
/// 已不是队首时返回 None，不碰别的卡片的监听
fn begin_telegram_sync(app: &AppHandle, request_id: Option<&str>) -> Option<u64> {
    let mut active = ACTIVE_SYNC.lock().unwrap();
    if !crate::queue::window::is_current_card(app, request_id) {
        return None;
    }
    if let Some(handle) = active.handle.take() {
        handle.abort();
    }
    active.generation += 1;
    active.request_id = request_id.map(str::to_string);
    Some(active.generation)
}

/// 队首变了：同步若属于别的卡片就停掉；属于新队首（它刚刚开始）则保留
pub fn stop_telegram_listener_unless(head: Option<&str>) {
    let mut active = ACTIVE_SYNC.lock().unwrap();
    if head.is_some() && active.request_id.as_deref() == head {
        return;
    }
    if let Some(handle) = active.handle.take() {
        handle.abort();
    }
    active.generation += 1;
    active.request_id = None;
}

/// 事件带上所属卡片的编号，前端只处理属于当前卡片的事件（abort 拦不住已在途的事件）
fn emit_card_event(app: &AppHandle, request_id: &Option<String>, event: &crate::telegram::TelegramEvent) {
    let mut payload = serde_json::to_value(event).unwrap_or_default();
    if let Some(map) = payload.as_object_mut() {
        map.insert("request_id".into(), serde_json::json!(request_id));
    }
    let _ = app.emit("telegram-event", payload);
}

/// ADR-0007：提问窗口进程里，IM 的「发送 / 继续」直接交给 `QueueHost`，不再绕前端（前端会因 `!canSubmit`、窗口节流静默丢掉）。
/// 返回 None = 本进程不是提问窗口或卡片没有编号，调用方照旧交给前端。
fn answer_in_host(
    app: &AppHandle,
    request_id: &Option<String>,
    reply: &crate::im::answer::Reply,
) -> Option<Result<(), crate::im::answer::AnswerError>> {
    #[cfg(unix)]
    {
        let id = request_id.as_ref()?;
        let host = app.try_state::<crate::queue::host::QueueHost>()?;
        // 提问窗口常驻：每次从磁盘重读，设置进程里改过的提示词立即生效
        let config = crate::config::load_standalone_config().unwrap_or_default();
        let ctx = crate::im::answer::Context {
            prompts: &config.custom_prompt_config.prompts,
            continue_prompt: &config.reply_config.continue_prompt,
            source: "telegram",
        };
        let result = crate::im::answer::submit(host.inner(), id, reply, &ctx).map(|_| ());
        log_important!(info, "Telegram 回答卡片 {}: {:?}", id, result);
        Some(result)
    }
    #[cfg(not(unix))]
    {
        let _ = (app, request_id, reply);
        None
    }
}

/// 监听状态带上卡片编号通知前端（ADR-0003）：轮询出错、被别的进程占用都不再静默
fn emit_card_status(app: &AppHandle, request_id: &Option<String>, state: &str, detail: &str) {
    let _ = app.emit(
        "telegram-status",
        serde_json::json!({ "request_id": request_id, "state": state, "detail": detail }),
    );
}

/// 启动Telegram消息监听（统一版本，支持有选项和无选项模式）。
/// `core` 就是发卡片用的那个（同一 Bot、同一 API 地址）；`baseline_offset` 由发卡片前清积压得到（ADR-0003）
async fn start_telegram_listener(
    core: TelegramCore,
    app_handle: AppHandle,
    predefined_options_list: Vec<String>,
    own_message_id: Option<i32>,
    operation_message_id: Option<i32>,
    baseline_offset: i32,
    request_id: Option<String>,
) -> Result<(), String> {
    // 同一 Bot 同时只许一个监听：拿不到锁说明别的进程（独立弹窗、纯 Telegram 模式）正在监听
    let _lease = match guard::ListenerLease::acquire(&std::env::temp_dir(), core.bot.token()) {
        Ok(Some(lease)) => Some(lease),
        Ok(None) => {
            let detail = "另一个进程正在监听这个 Bot，本卡片不再重复监听";
            log_important!(warn, "Telegram 监听未启动：{}", detail);
            emit_card_status(&app_handle, &request_id, "conflict", detail);
            return Err(detail.to_string());
        }
        Err(e) => {
            log_important!(warn, "Telegram 监听锁不可用，继续监听但无法防止重复: {}", e);
            None
        }
    };

    let mut offset = baseline_offset;
    let mut degraded = false;

    // 用于跟踪选项状态和消息ID
    let mut selected_options: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut options_message_id: Option<i32> = own_message_id;
    let mut user_input: String = String::new(); // 存储用户输入的文本
    let predefined_options = predefined_options_list;
    let has_options = !predefined_options.is_empty(); // 是否有预定义选项

    // 监听循环
    loop {
        match core.bot.get_updates().offset(offset).timeout(10).await {
            Ok(updates) => {
                if degraded {
                    degraded = false;
                    emit_card_status(&app_handle, &request_id, "ok", "");
                }
                for update in updates {
                    offset = update.id.0 as i32 + 1;

                    match update.kind {
                        teloxide::types::UpdateKind::CallbackQuery(callback_query) => {
                            // 只有当有预定义选项时才处理 callback queries
                            if has_options {
                                // 只认本张卡片那条选项消息上的按钮：同一聊天里其他卡片的旧消息不作数（ADR-0001）
                                let clicked_message_id = callback_query.message.as_ref().map(|m| m.id().0);
                                if own_message_id.is_some() && clicked_message_id != own_message_id {
                                    continue;
                                }
                                // 从callback_query中提取消息ID
                                if let Some(message) = &callback_query.message {
                                    if options_message_id.is_none() {
                                        options_message_id = Some(message.id().0);
                                    }
                                }

                                if let Ok(Some(option)) =
                                    handle_callback_query(&core.bot, &callback_query, core.chat_id)
                                        .await
                                {
                                    // 切换选项状态
                                    let selected = if selected_options.contains(&option) {
                                        selected_options.remove(&option);
                                        false
                                    } else {
                                        selected_options.insert(option.clone());
                                        true
                                    };

                                    // 发送事件到前端
                                    use crate::telegram::TelegramEvent;
                                    let event = TelegramEvent::OptionToggled {
                                        option: option.clone(),
                                        selected,
                                    };

                                    emit_card_event(&app_handle, &request_id, &event);

                                    // 更新按钮状态
                                    if let Some(msg_id) = options_message_id {
                                        let selected_vec: Vec<String> =
                                            selected_options.iter().cloned().collect();
                                        if let Ok(_) = core
                                            .update_inline_keyboard(
                                                msg_id,
                                                &predefined_options,
                                                &selected_vec,
                                            )
                                            .await {}
                                    }
                                }
                            }
                        }
                        teloxide::types::UpdateKind::Message(message) => {
                            // 只有当有预定义选项时才检查 inline keyboard
                            if has_options {
                                // 检查是否是包含 inline keyboard 的选项消息
                                if let Some(inline_keyboard) = message.reply_markup() {
                                    // 检查是否包含我们的选项按钮
                                    let mut contains_our_options = false;
                                    for row in &inline_keyboard.inline_keyboard {
                                        for button in row {
                                            if let teloxide::types::InlineKeyboardButtonKind::CallbackData(callback_data) = &button.kind {
                                                if callback_data.starts_with("toggle:") {
                                                    contains_our_options = true;
                                                    break;
                                                }
                                            }
                                        }
                                        if contains_our_options {
                                            break;
                                        }
                                    }

                                    if contains_our_options {
                                        options_message_id = Some(message.id.0);
                                    }
                                }
                            }

                            // 只认本卡片操作消息之后的文本：换卡瞬间打的字、更早的旧消息不作数（ADR-0003）
                            if !guard::text_is_for_card(message.id.0, operation_message_id) {
                                continue;
                            }
                            if let Ok(Some(event)) = handle_text_message(&message, core.chat_id, None).await {
                                // ADR-0007：提问窗口进程里由后端直接回答，答上了才回「发送成功」
                                let reply = match &event {
                                    crate::telegram::TelegramEvent::SendPressed => Some(crate::im::answer::Reply::Send {
                                        selected: selected_options.iter().cloned().collect(),
                                        text: user_input.clone(),
                                    }),
                                    crate::telegram::TelegramEvent::ContinuePressed => Some(crate::im::answer::Reply::Continue),
                                    _ => None,
                                };
                                if let Some(reply) = reply {
                                    if let Some(result) = answer_in_host(&app_handle, &request_id, &reply) {
                                        let text = match result {
                                            Ok(()) => match &reply {
                                                crate::im::answer::Reply::Continue => crate::telegram::core::build_feedback_message(&[], "", true),
                                                crate::im::answer::Reply::Send { selected, text } => {
                                                    crate::telegram::core::build_feedback_message(selected, text, false)
                                                }
                                            },
                                            Err(e) => e.message().to_string(),
                                        };
                                        // 答上之后队首变了，本监听会被停掉（abort）：反馈放进独立任务，不随监听一起取消
                                        let feedback_core = core.clone();
                                        tauri::async_runtime::spawn(async move {
                                            let _ = feedback_core.send_message(&text).await;
                                        });
                                        continue;
                                    }
                                }
                                // 不是提问窗口进程（旧的一次一进程弹窗）：照旧交给前端提交
                                match &event {
                                    crate::telegram::TelegramEvent::SendPressed => {
                                        let selected_list: Vec<String> =
                                            selected_options.iter().cloned().collect();

                                        // 使用统一的反馈消息生成函数
                                        let feedback_message =
                                            crate::telegram::core::build_feedback_message(
                                                &selected_list,
                                                &user_input,
                                                false, // 不是继续操作
                                            );

                                        let _ = core.send_message(&feedback_message).await;
                                    }
                                    crate::telegram::TelegramEvent::ContinuePressed => {
                                        // 使用统一的反馈消息生成函数
                                        let feedback_message =
                                            crate::telegram::core::build_feedback_message(
                                                &[],  // 继续操作没有选项
                                                "",   // 继续操作没有用户输入
                                                true, // 是继续操作
                                            );

                                        let _ = core.send_message(&feedback_message).await;
                                    }
                                    crate::telegram::TelegramEvent::TextUpdated { text } => {
                                        // 保存用户输入的文本
                                        user_input = text.clone();
                                    }
                                    _ => {
                                        // 其他事件不需要发送反馈消息
                                    }
                                }

                                emit_card_event(&app_handle, &request_id, &event);
                            }
                        }
                        _ => {
                            // 忽略其他类型的更新
                        }
                    }
                }
            }
            Err(e) => {
                // 409 Conflict（别的进程在轮询同一 Bot）、网络断开等都在这里：记日志并告诉卡片，不再静默
                let detail = e.to_string();
                log_important!(warn, "Telegram getUpdates 失败: {}", detail);
                if !degraded {
                    degraded = true;
                    emit_card_status(&app_handle, &request_id, "error", &detail);
                }
                tokio::time::sleep(tokio::time::Duration::from_secs(5)).await;
            }
        }

        // 短暂延迟避免过于频繁的请求
        tokio::time::sleep(tokio::time::Duration::from_millis(1000)).await;
    }
}


/// 添加 Telegram Bot 配置
#[tauri::command]
pub async fn add_telegram_bot(
    bot: TelegramBotConfig,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    {
        let mut config = state
            .config
            .lock()
            .map_err(|e| format!("获取配置失败: {}", e))?;

        // 检查是否已存在同名 bot
        if config.telegram_config.get_bot(&bot.name).is_some() {
            return Err(format!("Bot '{}' 已存在", bot.name));
        }

        config.telegram_config.add_bot(bot);
    }

    // 保存配置到文件
    save_config(&state, &app)
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;

    Ok(())
}

/// 删除 Telegram Bot 配置
#[tauri::command]
pub async fn remove_telegram_bot(
    bot_name: String,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    {
        let mut config = state
            .config
            .lock()
            .map_err(|e| format!("获取配置失败: {}", e))?;

        if !config.telegram_config.remove_bot(&bot_name) {
            return Err(format!("Bot '{}' 不存在", bot_name));
        }
    }

    // 保存配置到文件
    save_config(&state, &app)
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;

    Ok(())
}

/// 更新 Telegram Bot 配置
#[tauri::command]
pub async fn update_telegram_bot(
    old_name: String,
    bot: TelegramBotConfig,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    {
        let mut config = state
            .config
            .lock()
            .map_err(|e| format!("获取配置失败: {}", e))?;

        // 先删除旧的
        if !config.telegram_config.remove_bot(&old_name) {
            return Err(format!("Bot '{}' 不存在", old_name));
        }

        // 再添加新的
        config.telegram_config.add_bot(bot);
    }

    // 保存配置到文件
    save_config(&state, &app)
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;

    Ok(())
}

/// 设置默认 Telegram Bot
#[tauri::command]
pub async fn set_default_telegram_bot(
    bot_name: String,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    {
        let mut config = state
            .config
            .lock()
            .map_err(|e| format!("获取配置失败: {}", e))?;

        // 检查 bot 是否存在
        if config.telegram_config.get_bot(&bot_name).is_none() {
            return Err(format!("Bot '{}' 不存在", bot_name));
        }

        config.telegram_config.default_bot = bot_name;
    }

    // 保存配置到文件
    save_config(&state, &app)
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;

    Ok(())
}

/// 设置会话到 Bot 的映射
#[tauri::command]
pub async fn set_session_bot_mapping(
    session_id: String,
    bot_name: String,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    {
        let mut config = state
            .config
            .lock()
            .map_err(|e| format!("获取配置失败: {}", e))?;

        // 检查 bot 是否存在
        if config.telegram_config.get_bot(&bot_name).is_none() {
            return Err(format!("Bot '{}' 不存在", bot_name));
        }

        config.telegram_config.set_session_bot_mapping(session_id.clone(), bot_name);

        // 移除待配置会话（如果存在）
        config.telegram_config.remove_pending_session(&session_id);
    }

    // 保存配置到文件
    save_config(&state, &app)
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;

    Ok(())
}

/// 删除会话到 Bot 的映射
#[tauri::command]
pub async fn remove_session_bot_mapping(
    session_id: String,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    {
        let mut config = state
            .config
            .lock()
            .map_err(|e| format!("获取配置失败: {}", e))?;

        if !config.telegram_config.remove_session_bot_mapping(&session_id) {
            return Err(format!("会话 '{}' 没有映射", session_id));
        }
    }

    // 保存配置到文件
    save_config(&state, &app)
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;

    Ok(())
}

/// 获取所有会话到 Bot 的映射
#[tauri::command]
pub async fn get_session_bot_mappings(
    state: State<'_, AppState>,
) -> Result<HashMap<String, String>, String> {
    let config = state
        .config
        .lock()
        .map_err(|e| format!("获取配置失败: {}", e))?;

    Ok(config.telegram_config.session_bot_mapping.clone())
}

/// 获取待配置的会话列表
#[tauri::command]
pub async fn get_pending_sessions(
    state: State<'_, AppState>,
) -> Result<Vec<PendingSession>, String> {
    let config = state
        .config
        .lock()
        .map_err(|e| format!("获取配置失败: {}", e))?;

    Ok(config.telegram_config.pending_sessions.clone())
}

/// 为待配置会话快速创建 Bot 并设置映射
#[tauri::command]
pub async fn configure_session_bot(
    session_id: String,
    bot_name: String,
    bot_token: String,
    chat_id: String,
    api_base_url: Option<String>,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    {
        let mut config = state
            .config
            .lock()
            .map_err(|e| format!("获取配置失败: {}", e))?;

        // 创建新的 bot 配置
        let bot_config = TelegramBotConfig {
            name: bot_name.clone(),
            bot_token,
            chat_id,
            api_base_url: api_base_url.unwrap_or_else(|| telegram_constants::API_BASE_URL.to_string()),
        };

        // 添加 bot
        config.telegram_config.add_bot(bot_config);

        // 设置会话映射
        config.telegram_config.set_session_bot_mapping(session_id.clone(), bot_name);

        // 移除待配置会话
        config.telegram_config.remove_pending_session(&session_id);
    }

    // 保存配置到文件
    save_config(&state, &app)
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;

    Ok(())
}

/// 忽略待配置会话（使用默认 bot）
#[tauri::command]
pub async fn ignore_pending_session(
    session_id: String,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    {
        let mut config = state
            .config
            .lock()
            .map_err(|e| format!("获取配置失败: {}", e))?;

        // 移除待配置会话
        config.telegram_config.remove_pending_session(&session_id);
    }

    // 保存配置到文件
    save_config(&state, &app)
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;

    Ok(())
}
