//! IM 通道抽象（ADR-0007 第 2 步）：Telegram、飞书都实现它，回答逻辑不关心是哪一家。
use std::future::Future;
use std::pin::Pin;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 发到 IM 上的一张卡片。
#[derive(Debug, Clone, PartialEq)]
pub struct CardView {
    /// 提问编号（`request.id`）
    pub id: String,
    pub message: String,
    pub options: Vec<String>,
    pub is_markdown: bool,
    /// 来源标签（项目 · 分支），飞书卡片标题和「答哪张」反问里用
    pub label: String,
}

/// 手机上发生的事。`card_id` 是通道认定的归属卡片（引用了哪张、按钮在哪张上）；None = 没法判断。
#[derive(Debug, Clone, PartialEq)]
pub enum ImEvent {
    /// 点了某个选项按钮
    Toggle { card_id: String, option: String },
    /// 发了一段文字
    Text { card_id: Option<String>, text: String },
    /// 点了「发送」
    Send { card_id: Option<String> },
    /// 点了「继续」
    Continue { card_id: Option<String> },
    /// 在「答哪张」的反问里选了一张（ADR-0007 第 4 步）
    Pick { card_id: String },
}

pub trait ImChannel: Send + Sync {
    /// 来源名：写进回答的 `metadata.source`、「已在 X 端回答」
    fn name(&self) -> &'static str;
    /// 把卡片发到手机。
    fn post_card<'a>(&'a self, card: &'a CardView) -> BoxFuture<'a, Result<(), String>>;
    /// 选项勾选变了，刷新手机上的按钮。
    fn show_selection<'a>(&'a self, card_id: &'a str, selected: &'a [String]) -> BoxFuture<'a, Result<(), String>>;
    /// 卡片在别处答掉了：手机上那张原地改成「已在 X 端回答」。
    fn mark_answered<'a>(&'a self, card_id: &'a str, by: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// 多张卡片时反问刚才那段话答哪张；candidates = (卡片编号, 标签)，选了发回 `ImEvent::Pick`。
    fn ask_which<'a>(&'a self, text: &'a str, candidates: &'a [(String, String)]) -> BoxFuture<'a, Result<(), String>>;
    /// 发一条普通消息（回答结果、报错）。
    fn notify<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// 等下一批事件（长轮询）。Err = 这一轮出错（网络、409 等），调用方稍后重试。
    fn poll_events(&self) -> BoxFuture<'_, Result<Vec<ImEvent>, String>>;
}
