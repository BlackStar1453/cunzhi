//! 设置页用的飞书命令（设置页是另一个进程，都直接读写文件）。
use super::store::{self, FeishuConfig, LastSender};

#[tauri::command]
pub fn feishu_get_config() -> FeishuConfig {
    store::load_from(&store::dir())
}

#[tauri::command]
pub fn feishu_save_config(config: FeishuConfig) -> Result<(), String> {
    let config = FeishuConfig {
        app_id: config.app_id.trim().to_string(),
        app_secret: config.app_secret.trim().to_string(),
        user_open_id: config.user_open_id.trim().to_string(),
        ..config
    };
    store::save_to(&store::dir(), &config).map_err(|e| format!("保存飞书配置失败: {e}"))
}

/// 最近给机器人发消息的人（还没设本人时，用来「设为本人」）。
#[tauri::command]
pub fn feishu_last_sender() -> Option<LastSender> {
    store::load_last_sender_from(&store::dir())
}

/// 提问窗口写的连接状态（已连接 / 连接失败：…）。
#[tauri::command]
pub fn feishu_status() -> String {
    std::fs::read_to_string(store::dir().join("feishu-status.txt")).unwrap_or_default()
}
