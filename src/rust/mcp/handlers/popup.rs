use anyhow::Result;
use std::process::Command;
use std::fs;
use std::path::Path;

use crate::mcp::types::PopupRequest;

/// 向你提问并等回答（ADR-0001）：macOS / Linux 优先交给唯一的提问窗口排队，
/// 纯 Telegram 模式、Windows、或提问窗口起不来时退回「一次提问一个进程」。
pub async fn ask_user(request: &PopupRequest) -> Result<String> {
    #[cfg(unix)]
    if !telegram_only_mode() {
        match ask_question_window(request).await {
            Ok(Some(response)) => return Ok(response),
            Ok(None) => return Ok("用户取消了操作".to_string()),
            Err(e) => crate::log_important!(warn, "提问窗口不可用，退回独立弹窗: {}", e),
        }
    }
    create_tauri_popup(request)
}

/// 纯 Telegram 模式（隐藏前端弹窗）不经过提问窗口
fn telegram_only_mode() -> bool {
    crate::config::load_standalone_telegram_config()
        .map(|c| c.enabled && c.hide_frontend_popup)
        .unwrap_or(false)
}

#[cfg(unix)]
pub async fn ask_question_window(request: &PopupRequest) -> Result<Option<String>> {
    use crate::queue::client::{ask_or_spawn, socket_path};

    crate::app::cli::record_popup_session(request);
    let ui = find_ui_command()?;
    let spawn = move || {
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;
        // 脱离 MCP 服务器的进程组：拉起它的 agent 退出后提问窗口仍在
        Command::new(&ui)
            .arg("--queue-host")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map(|_| ())
    };
    let request = serde_json::to_value(request)?;
    Ok(ask_or_spawn(&socket_path(), &request, spawn, std::time::Duration::from_secs(15)).await?)
}

/// 创建 Tauri 弹窗（一次提问一个进程）
///
/// 优先调用与 MCP 服务器同目录的 UI 命令，找不到时使用全局版本
pub fn create_tauri_popup(request: &PopupRequest) -> Result<String> {
    // 创建临时请求文件 - 跨平台适配
    let temp_dir = std::env::temp_dir();
    let temp_file = temp_dir.join(format!("mcp_request_{}.json", request.id));
    let request_json = serde_json::to_string_pretty(request)?;
    fs::write(&temp_file, request_json)?;

    // 尝试找到等一下命令的路径
    let command_path = find_ui_command()?;

    // 调用等一下命令
    let output = Command::new(&command_path)
        .arg("--mcp-request")
        .arg(temp_file.to_string_lossy().to_string())
        .output()?;

    // 清理临时文件
    let _ = fs::remove_file(&temp_file);

    if output.status.success() {
        let response = String::from_utf8_lossy(&output.stdout);
        let response = response.trim();
        if response.is_empty() {
            Ok("用户取消了操作".to_string())
        } else {
            Ok(response.to_string())
        }
    } else {
        let error = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("UI进程失败: {}", error);
    }
}

/// 查找等一下 UI 命令的路径
///
/// 按优先级查找：同目录 -> 全局版本 -> 开发环境
fn find_ui_command() -> Result<String> {
    // 1. 优先尝试与当前 MCP 服务器同目录的等一下命令
    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(exe_dir) = current_exe.parent() {
            let local_ui_path = exe_dir.join("等一下");
            if local_ui_path.exists() && is_executable(&local_ui_path) {
                return Ok(local_ui_path.to_string_lossy().to_string());
            }
        }
    }

    // 2. 尝试全局命令（最常见的部署方式）
    if test_command_available("等一下") {
        return Ok("等一下".to_string());
    }

    // 3. 如果都找不到，返回详细错误信息
    anyhow::bail!(
        "找不到等一下 UI 命令。请确保：\n\
         1. 已编译项目：cargo build --release\n\
         2. 或已全局安装：./install.sh\n\
         3. 或等一下命令在同目录下"
    )
}

/// 测试命令是否可用
fn test_command_available(command: &str) -> bool {
    Command::new(command)
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// 检查文件是否可执行
fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }

    #[cfg(windows)]
    {
        // Windows 上检查文件扩展名
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("exe"))
            .unwrap_or(false)
    }
}
