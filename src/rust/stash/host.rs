//! 寄存在提问窗口进程（`--queue-host`）里的部分：托盘菜单项、定时重扫、寄存窗口、Tauri 命令（ADR-0004）。
use super::store::{self, StashEntry};
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::menu::MenuItem;
use tauri::{AppHandle, Emitter, Manager, Wry};

pub const MENU_ID: &str = "stash";
pub const WINDOW_LABEL: &str = "stash";
const RESCAN_SECS: u64 = 3;

/// 托盘里的「寄存（N）…」菜单项，以及上次扫描到的 id 列表（用来判断有没有变化）。
pub struct StashMenu {
    item: MenuItem<Wry>,
    last: Mutex<Option<Vec<String>>>,
}

fn dir() -> Result<PathBuf, String> {
    store::default_dir().ok_or_else(|| "无法获取配置目录".to_string())
}

fn menu_text(n: usize) -> String {
    format!("寄存（{n}）…")
}

/// 建菜单项；由 `queue::window::setup_tray` 放进托盘菜单。
pub fn create_menu_item(app: &AppHandle) -> tauri::Result<MenuItem<Wry>> {
    let n = dir().map(|d| store::list_in(&d).len()).unwrap_or(0);
    let item = MenuItem::with_id(app, MENU_ID, menu_text(n), true, None::<&str>)?;
    app.manage(StashMenu { item: item.clone(), last: Mutex::new(None) });
    Ok(item)
}

/// 重扫目录；有变化才改菜单文字、通知寄存窗口。
/// 扫描、比较、通知都在锁内：定时重扫和「开始 / 删除」后的重扫并发时，旧结果不会盖掉新结果。
/// 只在异步运行时里调用；主线程从不拿这把锁，所以锁内的 `set_text`（要主线程执行）不会互等。
pub fn rescan(app: &AppHandle) {
    let Ok(d) = dir() else { return };
    let Some(menu) = app.try_state::<StashMenu>() else { return };
    let mut last = menu.last.lock().unwrap_or_else(|e| e.into_inner());
    let entries = store::list_in(&d);
    let ids: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
    if last.as_ref() == Some(&ids) {
        return;
    }
    *last = Some(ids);
    let _ = menu.item.set_text(menu_text(entries.len()));
    let _ = app.emit_to(WINDOW_LABEL, "stash-updated", &entries);
}

/// 每 3 秒重扫一次（`stash.sh` 在别的进程里写目录）。
pub fn start_rescan_loop(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            rescan(&app);
            tokio::time::sleep(std::time::Duration::from_secs(RESCAN_SECS)).await;
        }
    });
}

/// 打开寄存窗口；已开着就提到前面。
pub fn open_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(WINDOW_LABEL) {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        return;
    }
    let built = tauri::WebviewWindowBuilder::new(app, WINDOW_LABEL, tauri::WebviewUrl::App("index.html".into()))
        .title("寄存")
        .inner_size(920.0, 640.0)
        .min_inner_size(640.0, 400.0)
        .center()
        .build();
    match built {
        Ok(w) => {
            let _ = w.set_focus();
        }
        Err(e) => crate::log_important!(error, "打开寄存窗口失败: {}", e),
    }
}

/// `open-handoff.sh` 的位置；`CUNZHI_OPEN_HANDOFF` 可替换（测试用）。
fn launcher() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("CUNZHI_OPEN_HANDOFF") {
        return Ok(PathBuf::from(p));
    }
    dirs::home_dir()
        .map(|h| h.join(".claude/scripts/open-handoff.sh"))
        .ok_or_else(|| "找不到用户主目录".to_string())
}

/// 开新终端接着做；新终端里 claude 起来了才删登记，没起来保留并返回原因。
pub fn start(entry: &StashEntry, dir: &std::path::Path) -> Result<(), String> {
    let script = launcher()?;
    if !script.exists() {
        return Err(format!("找不到 {}，寄存保留", script.display()));
    }
    let out = std::process::Command::new("bash")
        .arg(&script)
        .arg(&entry.project)
        .arg(&entry.doc)
        .output()
        .map_err(|e| format!("运行 {} 失败: {e}", script.display()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("20 秒内没等到新终端里的 claude，寄存保留。如果新终端其实已经起来了，不要再点「开始」，手动删除这项即可。{err}"));
    }
    store::remove_in(dir, &entry.id)
}

// Tauri 命令一律 async，不占主线程（lessons 第二节）。

#[tauri::command]
pub async fn stash_list() -> Result<Vec<StashEntry>, String> {
    Ok(store::list_in(&dir()?))
}

#[tauri::command]
pub async fn stash_read_doc(id: String) -> Result<String, String> {
    let entry = store::find_in(&dir()?, &id).ok_or("这项寄存已不存在")?;
    store::read_doc(&entry)
}

#[tauri::command]
pub async fn stash_start(app: AppHandle, id: String) -> Result<(), String> {
    let d = dir()?;
    let entry = store::find_in(&d, &id).ok_or("这项寄存已不存在")?;
    let result = tauri::async_runtime::spawn_blocking(move || start(&entry, &d))
        .await
        .map_err(|e| format!("开始失败: {e}"))?;
    rescan(&app);
    result
}

#[tauri::command]
pub async fn stash_delete(app: AppHandle, id: String) -> Result<(), String> {
    let result = store::remove_in(&dir()?, &id);
    rescan(&app);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// 一个测试里跑完成功 / 失败两条路径：`CUNZHI_OPEN_HANDOFF` 是进程级环境变量，分开写会互相干扰。
    #[test]
    fn start_removes_entry_only_when_terminal_came_up() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("stash");
        fs::create_dir(&d).unwrap();
        let entry = StashEntry {
            id: "20261104-000000-p".into(),
            project: tmp.path().to_string_lossy().into(),
            doc: "d.md".into(),
            title: "t".into(),
            summary: String::new(),
            branch: String::new(),
            created_at: "2026-11-04T00:00:00Z".into(),
        };
        let file = d.join(format!("{}.json", entry.id));
        fs::write(&file, serde_json::to_string(&entry).unwrap()).unwrap();
        let args_log = tmp.path().join("args");
        let script = tmp.path().join("fake.sh");

        // 失败：保留登记，错误里带脚本的 stderr
        fs::write(&script, "echo '没等到 claude' >&2; exit 1").unwrap();
        std::env::set_var("CUNZHI_OPEN_HANDOFF", &script);
        let err = start(&entry, &d).unwrap_err();
        assert!(err.contains("没等到 claude"), "{err}");
        assert!(file.exists());

        // 成功：脚本收到「项目、文档」两个参数，登记被删
        fs::write(&script, format!("echo \"$1|$2\" > '{}'", args_log.display())).unwrap();
        start(&entry, &d).unwrap();
        assert!(!file.exists());
        assert_eq!(fs::read_to_string(&args_log).unwrap().trim(), format!("{}|d.md", entry.project));

        // 脚本不存在：报错，不删
        fs::write(&file, "{}").unwrap();
        std::env::set_var("CUNZHI_OPEN_HANDOFF", tmp.path().join("missing.sh"));
        assert!(start(&entry, &d).is_err());
        assert!(file.exists());
        std::env::remove_var("CUNZHI_OPEN_HANDOFF");
    }
}
