//! 飞书开放平台 HTTP 接口（reqwest，不走系统代理：飞书在国内，梯子挂了也要能用）。
//! 请求怎么拼、响应怎么解析都是纯函数，有单元测试；网络调用只是薄薄一层。
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const BASE_URL: &str = "https://open.feishu.cn";

/// 长连接配置（取地址时返回，pong 里也可能更新）；单位秒。
#[derive(Debug, Clone, PartialEq)]
pub struct WsConfig {
    pub ping_interval: u64,
    pub reconnect_interval: u64,
    pub reconnect_nonce: u64,
}

impl Default for WsConfig {
    fn default() -> Self {
        // 官方 SDK 的本地默认值
        Self { ping_interval: 120, reconnect_interval: 120, reconnect_nonce: 30 }
    }
}

impl WsConfig {
    /// 用服务端给的 ClientConfig 覆盖（缺的字段保留原值）。
    pub fn merge(&mut self, v: &Value) {
        let get = |k: &str| v.get(k).and_then(Value::as_u64).filter(|n| *n > 0);
        if let Some(n) = get("PingInterval") {
            self.ping_interval = n;
        }
        if let Some(n) = get("ReconnectInterval") {
            self.reconnect_interval = n;
        }
        if let Some(n) = get("ReconnectNonce") {
            self.reconnect_nonce = n;
        }
    }
}

/// 飞书返回 code != 0 时的报错。
fn check(v: &Value, what: &str) -> Result<(), String> {
    match v.get("code").and_then(Value::as_i64) {
        Some(0) => Ok(()),
        code => Err(format!("{what}失败：code={:?} msg={}", code, v.get("msg").and_then(Value::as_str).unwrap_or(""))),
    }
}

/// tenant_access_token 响应 → (token, 有效秒数)
pub fn parse_token(v: &Value) -> Result<(String, u64), String> {
    check(v, "获取 tenant_access_token ")?;
    let token = v["tenant_access_token"].as_str().ok_or("响应里没有 tenant_access_token")?;
    Ok((token.to_string(), v["expire"].as_u64().unwrap_or(7200)))
}

/// 长连接地址响应 → (URL, 配置, service_id)
pub fn parse_endpoint(v: &Value) -> Result<(String, WsConfig, i32), String> {
    check(v, "获取长连接地址")?;
    let url = v.pointer("/data/URL").and_then(Value::as_str).ok_or("响应里没有长连接地址")?;
    let mut config = WsConfig::default();
    if let Some(c) = v.pointer("/data/ClientConfig") {
        config.merge(c);
    }
    let service_id = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.query_pairs().find(|(k, _)| k == "service_id").and_then(|(_, v)| v.parse().ok()))
        .unwrap_or(0);
    Ok((url.to_string(), config, service_id))
}

/// 发消息的请求体；content 是序列化后的字符串。
pub fn message_body(open_id: &str, msg_type: &str, content: &Value) -> Value {
    json!({ "receive_id": open_id, "msg_type": msg_type, "content": content.to_string() })
}

pub fn parse_message_id(v: &Value) -> Result<String, String> {
    check(v, "发送消息")?;
    v.pointer("/data/message_id").and_then(Value::as_str).map(str::to_string).ok_or_else(|| "响应里没有 message_id".into())
}

struct Token {
    value: String,
    refresh_at: Instant,
}

pub struct Api {
    http: reqwest::Client,
    base: String,
    app_id: String,
    app_secret: String,
    token: Mutex<Option<Token>>,
}

impl Api {
    pub fn new(base: &str, app_id: &str, app_secret: &str) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_string(),
            app_id: app_id.to_string(),
            app_secret: app_secret.to_string(),
            token: Mutex::new(None),
        })
    }

    async fn post_json(&self, path: &str, body: &Value, token: Option<&str>) -> Result<Value, String> {
        let mut req = self.http.post(format!("{}{}", self.base, path)).json(body);
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        resp.json::<Value>().await.map_err(|e| e.to_string())
    }

    async fn token(&self) -> Result<String, String> {
        if let Some(t) = self.token.lock().unwrap().as_ref().filter(|t| Instant::now() < t.refresh_at) {
            return Ok(t.value.clone());
        }
        let v = self
            .post_json(
                "/open-apis/auth/v3/tenant_access_token/internal",
                &json!({ "app_id": self.app_id, "app_secret": self.app_secret }),
                None,
            )
            .await?;
        let (value, expire) = parse_token(&v)?;
        // 提前 5 分钟换新
        let refresh_at = Instant::now() + Duration::from_secs(expire.saturating_sub(300));
        *self.token.lock().unwrap() = Some(Token { value: value.clone(), refresh_at });
        Ok(value)
    }

    /// 取长连接地址。
    pub async fn ws_endpoint(&self) -> Result<(String, WsConfig, i32), String> {
        let resp = self
            .http
            .post(format!("{}/callback/ws/endpoint", self.base))
            .header("locale", "zh")
            .json(&json!({ "AppID": self.app_id, "AppSecret": self.app_secret }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        parse_endpoint(&resp.json::<Value>().await.map_err(|e| e.to_string())?)
    }

    /// 给本人发一条消息，返回飞书消息 ID。
    pub async fn send(&self, open_id: &str, msg_type: &str, content: &Value) -> Result<String, String> {
        let token = self.token().await?;
        let v = self
            .post_json("/open-apis/im/v1/messages?receive_id_type=open_id", &message_body(open_id, msg_type, content), Some(&token))
            .await?;
        parse_message_id(&v)
    }

    pub async fn send_card(&self, open_id: &str, card: &Value) -> Result<String, String> {
        self.send(open_id, "interactive", card).await
    }

    pub async fn send_text(&self, open_id: &str, text: &str) -> Result<String, String> {
        self.send(open_id, "text", &json!({ "text": text })).await
    }

    /// 原地更新卡片（前后两份都要带 update_multi；只能改 14 天内的消息）。
    pub async fn patch_card(&self, message_id: &str, card: &Value) -> Result<(), String> {
        let token = self.token().await?;
        let resp = self
            .http
            .patch(format!("{}/open-apis/im/v1/messages/{}", self.base, message_id))
            .bearer_auth(token)
            .json(&json!({ "content": card.to_string() }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        check(&resp.json::<Value>().await.map_err(|e| e.to_string())?, "更新卡片")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_response() {
        assert_eq!(
            parse_token(&json!({"code": 0, "tenant_access_token": "t-1", "expire": 7000})),
            Ok(("t-1".into(), 7000))
        );
        assert!(parse_token(&json!({"code": 10003, "msg": "invalid param"})).unwrap_err().contains("10003"));
    }

    #[test]
    fn endpoint_response_with_service_id_and_config() {
        let v = json!({"code": 0, "data": {
            "URL": "wss://msg-frontier.feishu.cn/ws/v2?fpid=1&device_id=d&service_id=33554678&ticket=x",
            "ClientConfig": {"PingInterval": 90, "ReconnectCount": -1, "ReconnectInterval": 60, "ReconnectNonce": 0}
        }});
        let (url, config, service) = parse_endpoint(&v).unwrap();
        assert!(url.starts_with("wss://"));
        assert_eq!(service, 33554678);
        assert_eq!(config, WsConfig { ping_interval: 90, reconnect_interval: 60, reconnect_nonce: 30 });
        assert!(parse_endpoint(&json!({"code": 1000040350, "msg": "超过连接数"})).unwrap_err().contains("1000040350"));
    }

    #[test]
    fn message_body_serializes_content() {
        let body = message_body("ou_me", "text", &json!({"text": "好"}));
        assert_eq!(body["receive_id"], "ou_me");
        assert_eq!(body["msg_type"], "text");
        assert_eq!(body["content"], r#"{"text":"好"}"#);
        assert_eq!(parse_message_id(&json!({"code": 0, "data": {"message_id": "om_1"}})), Ok("om_1".into()));
        assert!(parse_message_id(&json!({"code": 230002, "msg": "bot not in chat"})).is_err());
    }
}
