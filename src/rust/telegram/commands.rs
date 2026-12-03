use crate::config::{save_config, AppState, TelegramConfig, TelegramBotConfig, PendingSession};
use crate::constants::telegram as telegram_constants;
use crate::telegram::{
    guard, TelegramCore,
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

    // 发卡片（清积压 → 选项消息 → 操作消息，顺序见 ADR-0003）由通道负责
    let channel = std::sync::Arc::new(crate::im::telegram::TelegramChannel::new(core, continue_reply_enabled));
    let card = crate::im::channel::CardView {
        id: request_id.clone().unwrap_or_default(),
        message,
        options: predefined_options,
        is_markdown,
        label: String::new(),
    };
    {
        use crate::im::channel::ImChannel;
        channel.post_card(&card).await?;
    }

    // 发送期间队首又换了（编号已过期或已不是队首）：不再装监听，免得回答串到别的卡片
    let mut active = ACTIVE_SYNC.lock().unwrap();
    if active.generation != generation
        || !crate::queue::window::is_current_card(&app_handle, request_id.as_deref())
    {
        return Ok(());
    }
    let app_handle_clone = app_handle.clone();
    let listener_request_id = request_id.clone();
    let handle = tokio::spawn(async move {
        if let Err(e) = start_telegram_listener(channel, card, app_handle_clone, listener_request_id).await {
            log_important!(warn, "Telegram消息监听出错: {}", e);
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

/// 本进程是提问窗口、卡片有编号：IM 的回答由后端直接交（ADR-0007）
fn host_answers(app: &AppHandle, request_id: &Option<String>) -> bool {
    #[cfg(unix)]
    {
        request_id.is_some() && app.try_state::<crate::queue::host::QueueHost>().is_some()
    }
    #[cfg(not(unix))]
    {
        let _ = (app, request_id);
        false
    }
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

/// 启动 Telegram 消息监听（ADR-0007：轮询与过滤在 `TelegramChannel`，勾选 / 发送流程在 `im::buttons`）。
/// 卡片已由 `post_card` 发出，轮询从发卡片前清积压得到的基准 offset 开始（ADR-0003）
async fn start_telegram_listener(
    channel: std::sync::Arc<crate::im::telegram::TelegramChannel>,
    card: crate::im::channel::CardView,
    app_handle: AppHandle,
    request_id: Option<String>,
) -> Result<(), String> {
    // 同一 Bot 同时只许一个监听：拿不到锁说明别的进程（独立弹窗、纯 Telegram 模式）正在监听
    let _lease = match guard::ListenerLease::acquire(&std::env::temp_dir(), channel.core().bot.token()) {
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

    use crate::im::answer::{AnswerError, Reply};
    use crate::im::channel::ImEvent;
    use crate::telegram::TelegramEvent;

    // 勾选、文字镜像给提问窗口界面；没有后端回答时，发送 / 继续也交给前端（旧弹窗路径）
    let mirror_app = app_handle.clone();
    let mirror_id = request_id.clone();
    let selected = std::sync::Mutex::new(std::collections::HashSet::<String>::new());
    let mirror = move |event: &ImEvent| {
        let event = match event {
            ImEvent::Toggle { option, .. } => {
                let mut selected = selected.lock().unwrap();
                let now = if selected.remove(option) { false } else { selected.insert(option.clone()) };
                TelegramEvent::OptionToggled { option: option.clone(), selected: now }
            }
            ImEvent::Text { text, .. } => TelegramEvent::TextUpdated { text: text.clone() },
            ImEvent::Send { .. } => TelegramEvent::SendPressed,
            ImEvent::Continue { .. } => TelegramEvent::ContinuePressed,
            ImEvent::Pick { .. } => return, // Telegram 不反问
        };
        emit_card_event(&mirror_app, &mirror_id, &event);
    };

    let answer = host_answers(&app_handle, &request_id).then(|| {
        let app = app_handle.clone();
        let id = request_id.clone();
        Box::new(move |reply: &Reply| answer_in_host(&app, &id, reply).unwrap_or(Err(AnswerError::Gone)))
            as Box<dyn Fn(&Reply) -> Result<(), AnswerError> + Send + Sync>
    });

    let status_app = app_handle.clone();
    let status_id = request_id.clone();
    let hooks = crate::im::buttons::Hooks {
        mirror: Box::new(mirror),
        answer,
        // 轮询出错不静默（409 Conflict、网络断开）：告诉卡片；恢复后清掉
        status: Box::new(move |ok, detail| {
            emit_card_status(&status_app, &status_id, if ok { "ok" } else { "error" }, detail)
        }),
    };
    let continue_prompt = crate::config::load_standalone_config()
        .map(|c| c.reply_config.continue_prompt)
        .unwrap_or_else(|_| "请按照最佳实践继续".to_string());
    crate::im::buttons::drive_card(channel, card, hooks, continue_prompt, Default::default()).await;
    Ok(())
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
