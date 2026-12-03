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
        // 飞书：推送所有待答卡片、标已回答（ADR-0007）；只往 mpsc 里塞，不阻塞
        crate::im::feishu::host::on_queue_change(&change);
        let _ = notify_app.emit("queue-updated", &change.cards);
        update_tray(&notify_app, len, &change.parked);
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
    let host = crate::auto_reply::host::attach(host, app);
    app.manage(host.clone());
    crate::auto_reply::host::start_ticker(app);
    crate::im::feishu::host::start(host.clone());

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
    use tauri::menu::{Menu, MenuItem, Submenu};
    use tauri::tray::TrayIconBuilder;

    let show = MenuItem::with_id(app, "show", "显示提问窗口", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出（等待中的提问按取消返回）", true, None::<&str>)?;
    let parked = Submenu::with_id(app, PARKED_MENU_ID, parked_menu_text(0), false)?;
    app.manage(ParkedMenu { submenu: parked.clone(), last: std::sync::Mutex::new(Vec::new()) });
    let stash = crate::stash::host::create_menu_item(app)?;
    let (auto_reply, auto_reply_log) = crate::auto_reply::host::create_menu(app)?;
    let menu = Menu::with_items(app, &[&show, &parked, &stash, &auto_reply, &auto_reply_log, &quit])?;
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
        id if crate::auto_reply::host::handle_menu_event(app, id) => {}
        id if id.starts_with(PARKED_ITEM_PREFIX) => {
            // 放回队首：和「退出」一样不在主线程上动队列；队首一换，通知会弹出窗口
            let card_id = id[PARKED_ITEM_PREFIX.len()..].to_string();
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Some(host) = app.try_state::<super::host::QueueHost>() {
                    host.resume(&card_id);
                }
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            });
        }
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

const PARKED_MENU_ID: &str = "parked";
const PARKED_ITEM_PREFIX: &str = "parked:";

/// 托盘「待会处理（N）」子菜单，以及上次显示的卡片编号（没变就不重建）（ADR-0005）。
#[cfg(unix)]
struct ParkedMenu {
    submenu: tauri::menu::Submenu<tauri::Wry>,
    last: std::sync::Mutex<Vec<String>>,
}

fn parked_menu_text(n: usize) -> String {
    format!("待会处理（{n}）")
}

/// 子菜单里一行：项目名 + 消息第一行开头。
pub(crate) fn parked_item_text(card: &super::Card) -> String {
    let session = card.request.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
    let project = if session.is_empty() || session.starts_with("session_") {
        "未知项目".to_string()
    } else {
        // 分支名可以带斜杠，按最后一个冒号切；位置 1 是 Windows 盘符不算
        let path = match session.rfind(':') {
            Some(i) if i > 1 && i < session.len() - 1 => &session[..i],
            _ => session,
        };
        path.trim_end_matches('/').rsplit('/').next().unwrap_or(path).to_string()
    };
    let message = card.request.get("message").and_then(|v| v.as_str()).unwrap_or("");
    let first = message
        .lines()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .unwrap_or("");
    const MAX: usize = 28;
    let mut summary: String = first.chars().take(MAX).collect();
    if first.chars().count() > MAX {
        summary.push('…');
    }
    if summary.is_empty() { project } else { format!("{project} · {summary}") }
}

/// 托盘标题与提示：有卡片显示张数；队列空、只剩待会处理的卡片时显示 ⏸N。
fn tray_status(len: usize, parked: usize) -> (Option<String>, String) {
    let title = match (len, parked) {
        (0, 0) => None,
        (0, p) => Some(format!("⏸{p}")),
        (n, _) => Some(n.to_string()),
    };
    let mut tooltip = if len == 0 {
        "寸止：没有等你回答的提问".to_string()
    } else {
        format!("寸止：{len} 个提问等你回答")
    };
    if parked > 0 {
        tooltip.push_str(&format!("，{parked} 个待会处理"));
    }
    (title, tooltip)
}

/// 只在异步运行时里调用（队列通知）：菜单操作要主线程执行，主线程从不拿 ParkedMenu 的锁。
#[cfg(unix)]
fn update_tray(app: &AppHandle, len: usize, parked: &[super::Card]) {
    use tauri::menu::MenuItem;

    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let (title, tooltip) = tray_status(len, parked.len());
        let _ = tray.set_title(title);
        let _ = tray.set_tooltip(Some(tooltip));
    }
    let Some(menu) = app.try_state::<ParkedMenu>() else { return };
    let mut last = menu.last.lock().unwrap_or_else(|e| e.into_inner());
    let ids: Vec<String> = parked.iter().map(|c| c.id.clone()).collect();
    if *last == ids {
        return;
    }
    *last = ids;
    if let Ok(items) = menu.submenu.items() {
        for item in items {
            let _ = menu.submenu.remove(&item);
        }
    }
    for card in parked {
        let id = format!("{PARKED_ITEM_PREFIX}{}", card.id);
        if let Ok(item) = MenuItem::with_id(app, id, parked_item_text(card), true, None::<&str>) {
            let _ = menu.submenu.append(&item);
        }
    }
    let _ = menu.submenu.set_text(parked_menu_text(parked.len()));
    let _ = menu.submenu.set_enabled(!parked.is_empty());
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

/// 待会处理：卡片移出队列，放进托盘子菜单（ADR-0005）。
#[tauri::command]
pub async fn queue_park(app: AppHandle, id: String) -> bool {
    #[cfg(unix)]
    if let Some(host) = app.try_state::<super::host::QueueHost>() {
        return host.park(&id);
    }
    let _ = (app, id);
    false
}

#[cfg(test)]
mod tray_tests {
    use super::*;

    fn card(session: &str, message: &str) -> crate::queue::Card {
        crate::queue::Card {
            id: "x".into(),
            request: serde_json::json!({ "session_id": session, "message": message }),
            enqueued_at_ms: 0,
        }
    }

    #[test]
    fn item_text_shows_project_and_first_message_line() {
        let c = card("/Users/me/cunzhi:feature/x", "## 需求盘问 第 1 轮\n\n详情");
        assert_eq!(parked_item_text(&c), "cunzhi · 需求盘问 第 1 轮");
    }

    #[test]
    fn item_text_truncates_long_message_and_handles_unknown_source() {
        let long = "一".repeat(40);
        let text = parked_item_text(&card("session_123", &long));
        assert_eq!(text, format!("未知项目 · {}…", "一".repeat(28)));
    }

    #[test]
    fn tray_title_shows_pause_mark_when_only_parked_cards_wait() {
        assert_eq!(tray_status(0, 0).0, None);
        assert_eq!(tray_status(0, 2).0.as_deref(), Some("⏸2"));
        assert_eq!(tray_status(3, 2).0.as_deref(), Some("3"));
        assert_eq!(tray_status(1, 2).1, "寸止：1 个提问等你回答，2 个待会处理");
    }
}

