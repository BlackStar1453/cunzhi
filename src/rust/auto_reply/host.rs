//! 提问窗口里的无人值守：定时检查到期卡片、托盘「无人值守」子菜单、自动回复记录（ADR-0006）。
//! 菜单操作要主线程执行：这里的菜单更新只在异步运行时里调用（lessons 第二节）。
use super::store::{self, AutoReplyConfig, Mode};
use crate::queue::host::QueueHost;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::menu::{CheckMenuItem, MenuItem, Submenu};
use tauri::{AppHandle, Manager};

pub const SUBMENU_ID: &str = "auto-reply";
pub const LOG_ITEM_ID: &str = "auto-reply-log";
const MODE_PREFIX: &str = "auto-reply-mode:";
const TICK: Duration = Duration::from_secs(10);

/// 本次启动以来自动回复了几张（托盘「自动回复记录（N）…」）。
static COUNT: AtomicUsize = AtomicUsize::new(0);

pub struct AutoReplyMenu {
    submenu: Submenu<tauri::Wry>,
    wait: CheckMenuItem<tauri::Wry>,
    timeout: CheckMenuItem<tauri::Wry>,
    full: CheckMenuItem<tauri::Wry>,
    log: MenuItem<tauri::Wry>,
    /// 上次显示的配置（没变就不改菜单）。
    shown: Mutex<Option<AutoReplyConfig>>,
}

fn submenu_text(config: &AutoReplyConfig) -> String {
    match config.mode {
        Mode::Wait => "无人值守：一直等".into(),
        Mode::Timeout => format!("无人值守：{} 分钟后按推荐", config.timeout_minutes),
        Mode::Full => "无人值守：全权（不弹卡片）".into(),
    }
}

fn log_text(n: usize) -> String {
    format!("自动回复记录（{n}）…")
}

/// 托盘里的两项：「无人值守」子菜单、「自动回复记录（N）…」。
pub fn create_menu(app: &AppHandle) -> tauri::Result<(Submenu<tauri::Wry>, MenuItem<tauri::Wry>)> {
    let config = store::load();
    let wait = CheckMenuItem::with_id(app, format!("{MODE_PREFIX}wait"), "一直等（默认）", true, config.mode == Mode::Wait, None::<&str>)?;
    let timeout = CheckMenuItem::with_id(
        app,
        format!("{MODE_PREFIX}timeout"),
        format!("超时按推荐（{} 分钟，设置页可调）", config.timeout_minutes),
        true,
        config.mode == Mode::Timeout,
        None::<&str>,
    )?;
    let full = CheckMenuItem::with_id(app, format!("{MODE_PREFIX}full"), "全权：不弹卡片，立刻按推荐", true, config.mode == Mode::Full, None::<&str>)?;
    let submenu = Submenu::with_id_and_items(app, SUBMENU_ID, submenu_text(&config), true, &[&wait, &timeout, &full])?;
    let log = MenuItem::with_id(app, LOG_ITEM_ID, log_text(0), true, None::<&str>)?;
    app.manage(AutoReplyMenu {
        submenu: submenu.clone(),
        wait,
        timeout,
        full,
        log: log.clone(),
        shown: Mutex::new(Some(config)),
    });
    Ok((submenu, log))
}

/// 托盘点击：切换模式或打开记录。返回是否处理了。
pub fn handle_menu_event(app: &AppHandle, id: &str) -> bool {
    if id == LOG_ITEM_ID {
        let path = store::log_path(&store::dir());
        if !path.exists() {
            let _ = std::fs::create_dir_all(store::dir());
            let _ = std::fs::write(&path, "# 寸止自动回复记录\n\n");
        }
        let _ = std::process::Command::new("open").arg(path).spawn();
        return true;
    }
    let Some(mode) = id.strip_prefix(MODE_PREFIX) else { return false };
    let mode = match mode {
        "wait" => Mode::Wait,
        "timeout" => Mode::Timeout,
        "full" => Mode::Full,
        _ => return false,
    };
    // 不在主线程上动队列与菜单
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let config = AutoReplyConfig { mode, ..store::load() };
        if let Err(e) = store::save(&config) {
            log::warn!("保存无人值守配置失败: {e}");
        }
        // 原生勾选项点一下会自己翻转（点已选中的会变成未选），强制按配置重画
        if let Some(menu) = app.try_state::<AutoReplyMenu>() {
            *menu.shown.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        tick(&app);
    });
    true
}

/// 接到 QueueHost 上：每次提问读配置，每次自动回复写记录、更新计数。
pub fn attach(host: QueueHost, app: &AppHandle) -> QueueHost {
    let app = app.clone();
    host.with_auto_reply(store::load, move |card, answer| {
        if let Err(e) = store::append_log(&store::dir(), card, answer) {
            log::warn!("写自动回复记录失败: {e}");
        }
        let n = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(menu) = app.try_state::<AutoReplyMenu>() {
            let _ = menu.log.set_text(log_text(n));
        }
        crate::log_important!(info, "自动回复卡片 {}：{:?}", card.id, answer.selected);
    })
}

/// 每 TICK 检查一次；配置从磁盘重读（设置页在另一个进程里改）。
pub fn start_ticker(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(TICK).await;
            tick(&app);
        }
    });
}

static LAST_MODE: Mutex<Option<Mode>> = Mutex::new(None);

fn tick(app: &AppHandle) {
    let config = store::load();
    let now = chrono::Utc::now().timestamp_millis();
    let Some(host) = app.try_state::<QueueHost>() else { return };
    {
        let mut last = LAST_MODE.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|m| m != config.mode) {
            // 换了模式：队列里的卡片从现在重新计时
            host.mode_changed(now);
        }
        *last = Some(config.mode);
    }
    host.auto_answer_due(now, &config);
    refresh_menu(app, &config);
}

fn refresh_menu(app: &AppHandle, config: &AutoReplyConfig) {
    let Some(menu) = app.try_state::<AutoReplyMenu>() else { return };
    let mut shown = menu.shown.lock().unwrap_or_else(|e| e.into_inner());
    if shown.as_ref() == Some(config) {
        return;
    }
    *shown = Some(*config);
    let _ = menu.submenu.set_text(submenu_text(config));
    let _ = menu.wait.set_checked(config.mode == Mode::Wait);
    let _ = menu.timeout.set_checked(config.mode == Mode::Timeout);
    let _ = menu.timeout.set_text(format!("超时按推荐（{} 分钟，设置页可调）", config.timeout_minutes));
    let _ = menu.full.set_checked(config.mode == Mode::Full);
}

#[tauri::command]
pub fn auto_reply_get_config() -> AutoReplyConfig {
    store::load()
}

/// 设置页只改分钟数（模式在托盘切，ADR-0006）。
#[tauri::command]
pub fn auto_reply_set_timeout(minutes: u32) -> Result<AutoReplyConfig, String> {
    store::set_timeout_in(&store::dir(), minutes).map_err(|e| format!("保存无人值守配置失败: {e}"))
}

/// 卡片输入框里有没有没发出的内容（文字、勾选、图片）。
#[tauri::command]
pub async fn queue_set_draft(app: AppHandle, id: String, has_draft: bool) {
    log::info!("卡片 {id} 输入框有没发出的内容: {has_draft}");
    if let Some(host) = app.try_state::<QueueHost>() {
        host.set_draft(&id, has_draft);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submenu_text_shows_current_mode() {
        assert_eq!(submenu_text(&AutoReplyConfig { mode: Mode::Wait, timeout_minutes: 60 }), "无人值守：一直等");
        assert_eq!(submenu_text(&AutoReplyConfig { mode: Mode::Timeout, timeout_minutes: 30 }), "无人值守：30 分钟后按推荐");
        assert_eq!(submenu_text(&AutoReplyConfig { mode: Mode::Full, timeout_minutes: 30 }), "无人值守：全权（不弹卡片）");
    }
}
