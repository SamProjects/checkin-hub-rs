use crate::config::NotifyConfig;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use reqwest::Client;
use serde_json::json;
use sha2::Sha256;
use tracing::{error, info};

#[derive(Clone)]
pub struct Notifier {
    client: std::sync::OnceLock<Client>,
    config: NotifyConfig,
}

impl Notifier {
    pub fn new(config: NotifyConfig) -> Self {
        Self { client: Default::default(), config }
    }

    fn client(&self) -> &Client {
        self.client.get_or_init(|| Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .expect("failed to build HTTP client for notifier"))
    }

    pub async fn send(&self, title: &str, body: &str) {
        if let Some(bark) = &self.config.bark {
            if bark.enabled && !bark.url.trim().is_empty() {
                let mut payload = json!({ "title": title, "body": body });
                if let Some(g) = bark.group.as_deref().filter(|s| !s.is_empty()) {
                    payload["group"] = json!(g);
                }
                if let Some(s) = bark.sound.as_deref().filter(|s| !s.is_empty()) {
                    payload["sound"] = json!(s);
                }
                if let Some(i) = bark.icon.as_deref().filter(|s| !s.is_empty()) {
                    payload["icon"] = json!(i);
                }
                self.post_json("Bark", &bark.url, payload).await;
            }
        }

        if let Some(wecom) = &self.config.wecom {
            if wecom.enabled && !wecom.webhook_url.trim().is_empty() {
                let payload = json!({
                    "msgtype": "markdown",
                    "markdown": { "content": format!("### {title}\n{body}") }
                });
                self.post_json("WeCom", &wecom.webhook_url, payload).await;
            }
        }

        if let Some(app) = &self.config.wecom_app {
            if app.enabled && !app.corpid.trim().is_empty() && !app.corpsecret.trim().is_empty() {
                let origin = app
                    .origin
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("https://qyapi.weixin.qq.com")
                    .trim_end_matches('/');
                let token_url = format!(
                    "{origin}/cgi-bin/gettoken?corpid={}&corpsecret={}",
                    urlencoding::encode(&app.corpid),
                    urlencoding::encode(&app.corpsecret)
                );
                if let Ok(resp) = self.client().get(&token_url).send().await {
                    if let Ok(v) = resp.json::<serde_json::Value>().await {
                        if let Some(access_token) = v.get("access_token").and_then(|t| t.as_str()) {
                            let send_url = format!(
                                "{origin}/cgi-bin/message/send?access_token={access_token}"
                            );
                            let payload = json!({
                                "touser": if app.touser.trim().is_empty() { "@all" } else { app.touser.trim() },
                                "msgtype": "text",
                                "agentid": app.agentid.parse::<i64>().unwrap_or(0),
                                "text": { "content": format!("{title}\n\n{body}") }
                            });
                            self.post_json("WeComApp", &send_url, payload).await;
                        }
                    }
                }
            }
        }

        if let Some(dingtalk) = &self.config.dingtalk {
            if dingtalk.enabled && !dingtalk.webhook_url.trim().is_empty() {
                let mut url = dingtalk.webhook_url.clone();
                if let Some(secret) = dingtalk.secret.as_deref().filter(|s| !s.trim().is_empty()) {
                    let ts = chrono::Utc::now().timestamp_millis();
                    let string_to_sign = format!("{ts}\n{secret}");
                    type HmacSha256 = Hmac<Sha256>;
                    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
                    mac.update(string_to_sign.as_bytes());
                    let sign = base64::engine::general_purpose::STANDARD
                        .encode(mac.finalize().into_bytes());
                    let sep = if url.contains('?') { '&' } else { '?' };
                    url = format!("{url}{sep}timestamp={ts}&sign={}", urlencoding::encode(&sign));
                }
                let payload = json!({
                    "msgtype": "markdown",
                    "markdown": { "title": title, "text": format!("### {title}\n\n{body}") }
                });
                self.post_json("DingTalk", &url, payload).await;
            }
        }

        if let Some(tg) = &self.config.telegram {
            if tg.enabled && !tg.bot_token.trim().is_empty() && !tg.chat_id.trim().is_empty() {
                let base = tg
                    .api_base
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("https://api.telegram.org")
                    .trim_end_matches('/');
                let url = format!("{base}/bot{}/sendMessage", tg.bot_token);
                let payload = json!({
                    "chat_id": tg.chat_id,
                    "text": format!("{title}\n\n{body}"),
                });
                self.post_json("Telegram", &url, payload).await;
            }
        }

        if let Some(pp) = &self.config.pushplus {
            if pp.enabled && !pp.token.trim().is_empty() {
                let mut payload = json!({
                    "token": pp.token,
                    "title": title,
                    "content": body,
                    "template": pp.template.as_deref().filter(|s| !s.is_empty()).unwrap_or("markdown"),
                    "channel": pp.channel.as_deref().filter(|s| !s.is_empty()).unwrap_or("wechat"),
                });
                if let Some(topic) = pp.topic.as_deref().filter(|s| !s.is_empty()) {
                    payload["topic"] = json!(topic);
                }
                self.post_json("PushPlus", "https://www.pushplus.plus/send", payload)
                    .await;
            }
        }

        if let Some(sc) = &self.config.serverchan {
            if sc.enabled && !sc.send_key.trim().is_empty() {
                let url = format!("https://sctapi.ftqq.com/{}.send", sc.send_key);
                let payload = json!({ "title": title, "desp": body });
                self.post_json("ServerChan", &url, payload).await;
            }
        }

        if let Some(fs) = &self.config.feishu {
            if fs.enabled && !fs.webhook_url.trim().is_empty() {
                let payload = json!({
                    "msg_type": "text",
                    "content": { "text": format!("{title}\n\n{body}") }
                });
                self.post_json("Feishu", &fs.webhook_url, payload).await;
            }
        }

        if let Some(gt) = &self.config.gotify {
            if gt.enabled && !gt.url.trim().is_empty() && !gt.token.trim().is_empty() {
                let url = format!(
                    "{}/message?token={}",
                    gt.url.trim_end_matches('/'),
                    urlencoding::encode(&gt.token)
                );
                let payload = json!({
                    "title": title,
                    "message": body,
                    "priority": gt.priority.unwrap_or(5)
                });
                self.post_json("Gotify", &url, payload).await;
            }
        }

        if let Some(pd) = &self.config.pushdeer {
            if pd.enabled && !pd.key.trim().is_empty() {
                let payload = json!({
                    "pushkey": pd.key,
                    "text": title,
                    "desp": body,
                    "type": "markdown"
                });
                self.post_json(
                    "PushDeer",
                    "https://api2.pushdeer.com/message/push",
                    payload,
                )
                .await;
            }
        }

        if let Some(pm) = &self.config.pushme {
            if pm.enabled && !pm.key.trim().is_empty() {
                let url = pm
                    .url
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("https://push.i-i.me/");
                let payload = json!({
                    "push_key": pm.key,
                    "title": title,
                    "content": body
                });
                self.post_json("PushMe", url, payload).await;
            }
        }

        if let Some(ntfy) = &self.config.ntfy {
            if ntfy.enabled && !ntfy.url.trim().is_empty() && !ntfy.topic.trim().is_empty() {
                let url = format!(
                    "{}/{}",
                    ntfy.url.trim_end_matches('/'),
                    ntfy.topic.trim_start_matches('/')
                );
                let mut req = self
                    .client()
                    .post(&url)
                    .header("Title", title)
                    .body(body.to_string());
                if let Some(p) = ntfy.priority.as_deref().filter(|s| !s.is_empty()) {
                    req = req.header("Priority", p);
                }
                if let Some(t) = ntfy.token.as_deref().filter(|s| !s.is_empty()) {
                    req = req.bearer_auth(t);
                }
                match req.send().await {
                    Ok(r) if r.status().is_success() => info!(channel = "Ntfy", "notification sent"),
                    Ok(r) => error!(channel = "Ntfy", status = %r.status(), "notification failed"),
                    Err(e) => error!(channel = "Ntfy", error = %e, "notification error"),
                }
            }
        }

        if let Some(wx) = &self.config.wxpusher {
            if wx.enabled && !wx.app_token.trim().is_empty() {
                let uids: Vec<String> = wx
                    .uids
                    .as_deref()
                    .unwrap_or("")
                    .split(';')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let topic_ids: Vec<i64> = wx
                    .topic_ids
                    .as_deref()
                    .unwrap_or("")
                    .split(';')
                    .filter_map(|s| s.trim().parse::<i64>().ok())
                    .collect();
                let payload = json!({
                    "appToken": wx.app_token,
                    "summary": title,
                    "content": format!("### {title}\n\n{body}"),
                    "contentType": 3,
                    "uids": uids,
                    "topicIds": topic_ids
                });
                self.post_json(
                    "WxPusher",
                    "https://wxpusher.zjiecode.com/api/send/message",
                    payload,
                )
                .await;
            }
        }

        if let Some(wh) = &self.config.webhook {
            if wh.enabled && !wh.url.trim().is_empty() {
                let payload = json!({ "title": title, "body": body });
                self.post_json("Webhook", &wh.url, payload).await;
            }
        }
    }

    async fn post_json(&self, channel: &str, url: &str, payload: serde_json::Value) {
        match self.client().post(url).json(&payload).send().await {
            Ok(resp) if resp.status().is_success() => {
                info!(channel, "notification sent");
            }
            Ok(resp) => {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                error!(channel, %status, body = %text, "notification failed");
            }
            Err(err) => {
                error!(channel, error = %err, "notification request error");
            }
        }
    }
}
