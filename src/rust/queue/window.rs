//! 提问窗口进程（`等一下 --queue-host`）：托管卡片队列、托盘，与前端交互（ADR-0001）。
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tauri::{AppHandle, Emitter, Manager};

static HOST_MODE: AtomicBool = AtomicBool::new(false);
const TRAY_ID: &str = "question-queue";

/// 本进程是不是提问窗口（由 `--queue-host` 启动）。
pub fn is_host_mode() -> bool {
    HOST_MODE.load(Ordering::Relaxed)
}

pub fn enter_host_mode() {
    HOST_MODE.store(true, Ordering::Relaxed);
}

/// 这次提问是不是当前队首；不是提问窗口（一次一进程）时总是 true。
pub fn is_current_card(app: &AppHandle, request_id: Option<&str>) -> bool {
    if !is_host_mode() {
        return true;
    }
    #[cfg(unix)]
    if let Some(host) = app.try_state::<super::host::QueueHost>() {
        return request_id.is_some() && host.snapshot().first().map(|c| c.id.as_str()) == request_id;
    }
    let _ = (app, request_id);
    false
}

/// 纯 Telegram 模式（隐藏前端弹窗）：卡片照样排队、发 Telegram，只是窗口不自动弹出（托盘仍可打开，ADR-0003）。
/// 每次从磁盘读：设置可能在另一个进程里改了。
#[cfg(unix)]
fn telegram_only_mode() -> bool {
    crate::config::load_standalone_telegram_config()
        .map(|c| c.enabled && c.hide_frontend_popup)
        .unwrap_or(false)
}

/// 关闭按钮、退出快捷键在提问窗口里只收起窗口，卡片保留、agent 继续等。
pub fn hide_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
}

#[cfg(unix)]
pub fn setup_question_window(app: &AppHandle) -> tauri::Result<()> {
    use super::client::{bind_host, socket_path};
    use super::host::{QueueChange, QueueHost};
    use crate::log_important;

    hide_main_window(app);
    setup_tray(app)?;
    crate::stash::host::start_rescan_loop(app);

    let notify_app = app.clone();
    let last_len = AtomicUsize::new(0);
    let host = QueueHost::new(move |change: QueueChange| {
        let len = change.cards.len();
        let grew = len > last_len.swap(len, Ordering::Relaxed);
        if change.head_changed {
            // 队首一换立刻停掉上一张的 Telegram 监听，不等前端开始新卡片的同步
            let head = change.cards.first().map(|c| c.id.as_str());
            crate::telegram::commands::stop_telegram_listener_unless(head);
        }
        let _ = notify_app.emit("queue-updated", &change.cards);
        update_tray(&notify_app, len);
        let Some(window) = notify_app.get_webview_window("main") else { return };
        if len == 0 {
            let _ = window.hide();
        } else if (grew || change.head_changed)
            && !window.is_visible().unwrap_or(false)
            && !telegram_only_mode()
        {
            // 窗口收着时来了卡片才弹出；已经开着就只加计数，不抢焦点
            let _ = window.show();
            let _ = window.set_focus();
        }
    });
    app.manage(host.clone());

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match bind_host(&socket_path()).await {
            Ok(Some(listener)) => {
                log_important!(info, "提问窗口开始接收提问: {:?}", socket_path());
                host.serve(listener).await;
            }
            Ok(None) => {
                log_important!(info, "已有提问窗口在运行，本进程退出");
                app.exit(0);
            }
            Err(e) => {
                log_important!(error, "提问窗口绑定 socket 失败: {}", e);
                app.exit(1);
            }
        }
    });
    Ok(())
}

#[cfg(unix)]
fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::TrayIconBuilder;

    let show = MenuItem::with_id(app, "show", "显示提问窗口", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出（等待中的提问按取消返回）", true, None::<&str>)?;
    let stash = crate::stash::host::create_menu_item(app)?;
    let menu = Menu::with_items(app, &[&show, &stash, &quit])?;
    let mut tray = TrayIconBuilder::with_id(TRAY_ID).menu(&menu).tooltip("寸止：没有等你回答的提问");
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.on_menu_event(|app, event| match event.id.as_ref() {
        "show" => {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.set_focus();
            }
        }
        crate::stash::host::MENU_ID => crate::stash::host::open_window(app),
        "quit" => {
            // 不在主线程上动队列：通知里的窗口操作要主线程执行，会互等
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Some(host) = app.try_state::<super::host::QueueHost>() {
                    host.close_all();
                }
                let _ = std::fs::remove_file(super::client::socket_path());
                app.exit(0);
            });
        }
        _ => {}
    })
    .build(app)?;
    Ok(())
}

#[cfg(unix)]
fn update_tray(app: &AppHandle, len: usize) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_title(if len == 0 { None } else { Some(len.to_string()) });
        let _ = tray.set_tooltip(Some(if len == 0 {
            "寸止：没有等你回答的提问".to_string()
        } else {
            format!("寸止：{len} 个提问等你回答")
        }));
    }
}

#[tauri::command]
pub fn queue_is_host() -> bool {
    is_host_mode()
}

// 以下命令都是 async：Tauri 把它们放到异步运行时，不占主线程，
// 避免和队列通知里的窗口操作（需要主线程）互相等待。

#[tauri::command]
pub async fn queue_snapshot(app: AppHandle) -> Vec<super::Card> {
    #[cfg(unix)]
    if let Some(host) = app.try_state::<super::host::QueueHost>() {
        return host.snapshot();
    }
    let _ = app;
    Vec::new()
}

/// 回答队首（或任一）卡片；response 与原来写到 stdout 的内容相同。
#[tauri::command]
pub async fn queue_answer(app: AppHandle, id: String, response: serde_json::Value) -> Result<bool, String> {
    let text = serde_json::to_string(&response).map_err(|e| format!("序列化响应失败: {}", e))?;
    #[cfg(unix)]
    if let Some(host) = app.try_state::<super::host::QueueHost>() {
        return Ok(host.answer(&id, text));
    }
    let _ = (app, id, text);
    Err("本进程不是提问窗口".into())
}

#[tauri::command]
pub async fn queue_later(app: AppHandle, id: String) -> bool {
    #[cfg(unix)]
    if let Some(host) = app.try_state::<super::host::QueueHost>() {
        return host.later(&id);
    }
    let _ = (app, id);
    false
}

