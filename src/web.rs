use crate::config::{AppConfig, NotifyConfig};
use crate::db::Database;
use crate::notify::Notifier;
use crate::plugin_mgr;
use crate::runner::format_notification;
use crate::store::KvStore;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Router};
use rand::RngCore;
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;
use tracing::info;

#[derive(RustEmbed)]
#[folder = "web/dist"]
struct WebAssets;

#[derive(Clone)]
pub struct WebState {
    pub db: Database,
    pub store: KvStore,
    pub config: Arc<AppConfig>,
    pub config_path: std::path::PathBuf,
}

fn sha256_hex(input: &str) -> String {
    let mut h = Sha256::new();
    h.update(input.as_bytes());
    hex::encode(h.finalize())
}

fn random_hex(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn get_or_init_secret(db: &Database) -> String {
    if let Ok(Some(s)) = db.get_setting("auth_secret") {
        return s;
    }
    let s = random_hex(32);
    let _ = db.set_setting("auth_secret", &s);
    s
}

fn issue_token(db: &Database, username: &str) -> String {
    let secret = get_or_init_secret(db);
    let exp = chrono::Utc::now().timestamp() + 7 * 86400;
    let payload = format!("{username}:{exp}");
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    let sig = hex::encode(ring::hmac::sign(&key, payload.as_bytes()));
    format!("v2.{}:{sig}", hex::encode(payload.as_bytes()))
}

fn verify_auth(db: &Database, headers: &HeaderMap) -> Result<String, (StatusCode, Json<serde_json::Value>)> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "未登录或登录已过期" })),
            )
        })?;

    let decoded;
    let token = if let Some(encoded) = token.strip_prefix("v2.") {
        decoded = encoded.split_once(':').and_then(|(payload, sig)| {
            let payload = String::from_utf8(hex::decode(payload).ok()?).ok()?;
            Some(format!("{payload}:{sig}"))
        }).ok_or_else(|| (StatusCode::UNAUTHORIZED, Json(json!({"error": "无效的会话令牌"}))))?;
        decoded.as_str()
    } else {
        token
    };
    let parts: Vec<&str> = token.split(':').collect();
    if parts.len() != 3 {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "无效的会话令牌" })),
        ));
    }
    let (user, exp_str, sig) = (parts[0], parts[1], parts[2]);
    let exp: i64 = exp_str.parse().unwrap_or(0);
    if chrono::Utc::now().timestamp() > exp {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "登录已过期，请重新登录" })),
        ));
    }
    let verified = db.get_setting("auth_secret").ok().flatten()
        .filter(|secret| secret.len() == 64)
        .is_some_and(|secret| {
            let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
            let Ok(bytes) = hex::decode(sig) else { return false };
            ring::hmac::verify(&key, format!("{user}:{exp_str}").as_bytes(), &bytes).is_ok()
        });
    if !verified || db.get_setting("auth_username").ok().flatten().as_deref() != Some(user) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "令牌校验失败" })),
        ));
    }
    Ok(user.to_string())
}

async fn reject_cross_origin_api_requests(request: Request, next: Next) -> Response {
    let headers = request.headers();
    if request.uri().path().starts_with("/api/")
        && (headers
            .get_all("sec-fetch-site")
            .iter()
            .any(|value| value == "cross-site" || value == "same-site")
            || headers.get_all(header::ORIGIN).iter().any(|value| value == "null"))
    {
        return (StatusCode::FORBIDDEN, Json(json!({"error":"拒绝跨源 API 请求"})))
            .into_response();
    }
    next.run(request).await
}

pub fn build_router(state: WebState) -> Router {
    Router::new()
        .route("/LICENSE", get(|| async { include_str!("../LICENSE") }))
        // Auth endpoints
        .route("/api/auth/status", get(auth_status))
        .route("/api/auth/setup", post(auth_setup))
        .route("/api/auth/login", post(auth_login))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/auth/password", post(auth_change_password))
        .route("/api/auth/logs", get(auth_login_logs))
        .route("/api/auth/alerts", get(get_login_alerts).post(save_login_alerts))
        // Protected API endpoints
        .route("/api/dashboard", get(get_dashboard))
        .route("/api/backups", get(backups).post(change_backup_store))
        .route("/api/cron/preview", post(preview_cron))
        .route("/api/tasks", get(list_tasks).post(create_task))
        .route("/api/tasks/{id}", put(update_task).delete(delete_task))
        .route("/api/tasks/{id}/toggle", post(toggle_task))
        .route("/api/tasks/{id}/run", post(run_task_now))
        .route("/api/envs", get(list_envs).post(create_env))
        .route("/api/envs/{id}", put(update_env).delete(delete_env))
        .route("/api/subscriptions", get(list_subs).post(create_sub))
        .route("/api/subscriptions/discover", post(discover_sub_plugins))
        .route("/api/subscriptions/{id}", put(update_sub).delete(delete_sub))
        .route("/api/subscriptions/{id}/sync", post(sync_sub))
        .route("/api/scripts", get(list_scripts).post(save_script))
        .route("/api/scripts/{*name}", get(read_script).delete(delete_script))
        .route("/api/logs", get(list_logs))
        .route("/api/notify", get(get_notify).put(save_notify))
        .route("/api/notify/test", post(test_notify))
        .route("/api/system/github-proxy", get(get_github_proxy).put(save_github_proxy))
        .route("/api/system/update/check", get(check_update))
        .route("/api/system/update/status", get(get_update_status))
        .route("/api/system/update/policy", get(get_update_policy).post(save_update_policy))
        .route("/api/system/update", post(request_update))
        .fallback(static_handler)
        .layer(axum::middleware::from_fn(reject_cross_origin_api_requests))
        .layer(axum::middleware::map_response(|mut response: Response| async move {
            let headers = response.headers_mut();
            headers.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
            headers.insert(header::REFERRER_POLICY, header::HeaderValue::from_static("no-referrer"));
            headers.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
            headers.insert(header::X_FRAME_OPTIONS, header::HeaderValue::from_static("DENY"));
            headers.insert(header::CONTENT_SECURITY_POLICY, header::HeaderValue::from_static(
                "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-ancestors 'none'; object-src 'none'; base-uri 'none'; form-action 'self'"
            ));
            response
        }))
        .layer(Extension(LoginAlerts::new()))
        .with_state(state)
}

pub async fn serve(state: WebState, host: &str, port: u16) -> anyhow::Result<()> {
    let app = build_router(state);
    let addr = format!("{host}:{port}");
    let mut listener = tokio::net::TcpListener::bind(&addr).await?;
    info!(address = %addr, "Web UI server listening");
    use hyper_util::rt::{TokioIo, TokioTimer};
    use hyper_util::service::TowerToHyperService;

    // Leave bursts in the kernel backlog instead of allocating a parser,
    // request buffers and a router future for every pending connection.
    let slots = Arc::new(tokio::sync::Semaphore::new(20));
    loop {
        let permit = slots.clone().acquire_owned().await?;
        let (socket, peer) = axum::serve::Listener::accept(&mut listener).await;
        let service = TowerToHyperService::new(app.clone().layer(Extension(peer.ip().to_canonical())));
        tokio::spawn(async move {
            let _permit = permit;
            let result = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(std::time::Duration::from_secs(10))
                .serve_connection(TokioIo::new(socket), service)
                .await;
            if let Err(err) = result {
                tracing::debug!(%err, "HTTP connection closed");
            }
        });
    }
}

async fn static_handler(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let target = if path.is_empty() { "index.html" } else { path };

    let asset = WebAssets::get(target)
        .map(|content| (target, content))
        .or_else(|| WebAssets::get("index.html").map(|content| ("index.html", content)));
    match asset {
        Some((path, content)) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref())], content.data).into_response()
        }
        None => (StatusCode::NOT_FOUND, "404 Not Found").into_response(),
    }
}

async fn auth_status(State(st): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    let initialized = st
        .db
        .get_setting("auth_password_hash")
        .ok()
        .flatten()
        .is_some();
    let username = st
        .db
        .get_setting("auth_username")
        .ok()
        .flatten()
        .unwrap_or_else(|| "admin".to_string());
    let authenticated = initialized && verify_auth(&st.db, &headers).is_ok();
    Json(json!({
        "initialized": initialized,
        "authenticated": authenticated,
        "username": if authenticated { Some(username) } else { None },
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

#[derive(Deserialize)]
struct AuthPayload {
    username: String,
    password: String,
}

// Serialize expensive password operations on small hosts. Keep them off
// the scheduler thread and retain compatibility with legacy salted hashes.
static AUTH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn derive_password(password: String, salt: String) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        let mut out = [0; 32];
        ring::pbkdf2::derive(ring::pbkdf2::PBKDF2_HMAC_SHA256,
            std::num::NonZeroU32::new(600_000).unwrap(),
            salt.as_bytes(), password.as_bytes(), &mut out);
        format!("pbkdf2:{salt}:{}", hex::encode(out))
    }).await.ok()
}

fn local_setup_request(peer: Option<std::net::IpAddr>, headers: &HeaderMap) -> bool {
    let Some(authority) = headers.get(header::HOST).and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<axum::http::uri::Authority>().ok()) else {
        return false;
    };
    let host = authority.host();
    peer.is_some_and(|ip| ip.to_canonical().is_loopback())
        && (host.eq_ignore_ascii_case("localhost") || host.trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()))
        && !["forwarded", "x-forwarded-for", "x-forwarded-host", "x-real-ip"]
            .iter().any(|name| headers.contains_key(*name))
        && headers.get_all(header::ORIGIN).iter().all(|value| {
            value.to_str().ok().and_then(|value| reqwest::Url::parse(value).ok())
                .is_some_and(|origin| {
                    origin.scheme() == "http"
                        && origin.host_str().is_some_and(|name| name.eq_ignore_ascii_case(host))
                        && origin.port_or_known_default() == Some(authority.port_u16().unwrap_or(80))
                })
        })
}

async fn auth_setup(
    State(st): State<WebState>,
    peer: Option<Extension<std::net::IpAddr>>,
    headers: HeaderMap,
    Json(body): Json<AuthPayload>,
) -> impl IntoResponse {
    let _auth = AUTH_LOCK.lock().await;
    if st
        .db
        .get_setting("auth_password_hash")
        .ok()
        .flatten()
        .is_some()
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "管理员账号已初始化，请直接登录" })),
        );
    }
    if !local_setup_request(peer.map(|Extension(ip)| ip), &headers) {
        return (StatusCode::FORBIDDEN, Json(json!({"error":"请在设备本机打开面板创建管理员，远程设备可通过 SSH 端口转发访问"})));
    }
    let user = body.username.trim();
    if user.is_empty() || user.contains(':') || body.password.len() < 6 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "用户名不能为空或包含冒号，且密码长度至少 6 位" })),
        );
    }
    let Some(hash) = derive_password(body.password, random_hex(16)).await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":"密码保存失败"})));
    };
    if st.db.save_admin(user, &hash, &random_hex(32), true).is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":"初始化保存失败"})));
    }
    let token = issue_token(&st.db, user);
    (
        StatusCode::OK,
        Json(json!({ "token": token, "username": user })),
    )
}

const LOGIN_ALERTS_KEY: &str = "auth_login_alerts";
const LOGIN_FAILURE_WINDOW: std::time::Duration = std::time::Duration::from_secs(600);
const MAX_FAILURE_IPS: usize = 1024;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default)]
struct LoginAlertSettings {
    success: bool,
    failure: bool,
    threshold: i64,
    lock_enabled: bool,
    lock_threshold: i64,
    lock_minutes: i64,
}

#[derive(Deserialize)]
struct LoginAlertUpdate {
    success: bool,
    failure: bool,
    threshold: i64,
    lock_enabled: Option<bool>,
    lock_threshold: Option<i64>,
    lock_minutes: Option<i64>,
}

impl Default for LoginAlertSettings {
    fn default() -> Self {
        Self {
            success: false,
            failure: false,
            threshold: 5,
            lock_enabled: false,
            lock_threshold: 5,
            lock_minutes: 15,
        }
    }
}

impl LoginAlertSettings {
    fn load(db: &Database) -> Self {
        db.get_setting(LOGIN_ALERTS_KEY)
            .ok()
            .flatten()
            .and_then(|value| serde_json::from_str::<Self>(&value).ok())
            .filter(|settings| settings.valid())
            .unwrap_or_default()
    }

    fn valid(self) -> bool {
        (1..=100).contains(&self.threshold)
            && (1..=100).contains(&self.lock_threshold)
            && (1..=1440).contains(&self.lock_minutes)
    }
}

struct LoginFailures {
    since: Instant,
    count: u8,
    notified: bool,
    lock_count: u8,
    locked_until: Option<Instant>,
}

impl LoginFailures {
    fn new(now: Instant) -> Self {
        Self { since: now, count: 0, notified: false, lock_count: 0, locked_until: None }
    }

    fn is_current(&self, now: Instant) -> bool {
        self.locked_until.map_or_else(
            || now.duration_since(self.since) < LOGIN_FAILURE_WINDOW,
            |until| until > now,
        )
    }
}

#[derive(Clone)]
struct LoginAlerts {
    failures: Arc<std::sync::Mutex<HashMap<IpAddr, LoginFailures>>>,
    slots: Arc<tokio::sync::Semaphore>,
    overflow_warning: Arc<std::sync::Mutex<Option<Instant>>>,
}

impl LoginAlerts {
    fn new() -> Self {
        Self {
            failures: Default::default(),
            slots: Arc::new(tokio::sync::Semaphore::new(4)),
            overflow_warning: Default::default(),
        }
    }

    fn should_notify(&self, settings: LoginAlertSettings, ip: IpAddr, ok: bool, now: Instant) -> bool {
        let mut failures = self.failures.lock().unwrap();
        if ok {
            failures.remove(&ip);
            return settings.success;
        }
        if !settings.failure && !settings.lock_enabled {
            return false;
        }
        if failures.len() >= MAX_FAILURE_IPS && !failures.contains_key(&ip) {
            failures.retain(|_, entry| entry.is_current(now));
            if failures.len() >= MAX_FAILURE_IPS {
                let mut warning = self.overflow_warning.lock().unwrap();
                if warning.is_none_or(|last| now.duration_since(last).as_secs() >= 60) {
                    tracing::warn!("登录失败跟踪已达容量上限，跳过新来源");
                    *warning = Some(now);
                }
                return false;
            }
        }
        let entry = failures.entry(ip).or_insert_with(|| LoginFailures::new(now));
        if !entry.is_current(now) {
            *entry = LoginFailures::new(now);
        } else if entry.locked_until.is_some() {
            return false;
        }
        entry.count = entry.count.saturating_add(1);
        if settings.lock_enabled {
            entry.lock_count = entry.lock_count.saturating_add(1);
            if i64::from(entry.lock_count) >= settings.lock_threshold {
                let duration = std::time::Duration::from_secs(settings.lock_minutes as u64 * 60);
                entry.locked_until = Some(now + duration);
            }
        }
        if !settings.failure || entry.notified || i64::from(entry.count) < settings.threshold {
            return false;
        }
        entry.notified = true;
        true
    }

    fn retry_after(&self, ip: IpAddr, now: Instant) -> Option<u64> {
        let mut failures = self.failures.lock().unwrap();
        let until = failures.get(&ip)?.locked_until?;
        let remaining = until.saturating_duration_since(now);
        if remaining.is_zero() {
            failures.remove(&ip);
            return None;
        }
        Some(remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0))
    }

    fn record(&self, st: &WebState, peer: Option<IpAddr>, username: &str, ok: bool) {
        let ip = peer.map(|ip| ip.to_string()).unwrap_or_default();
        let end = username.char_indices().nth(128).map_or(username.len(), |(end, _)| end);
        let username = if ok { username } else { &username[..end] };
        let _ = st.db.record_login(username, &ip, ok);

        let Some(peer) = peer else { return };
        let settings = LoginAlertSettings::load(&st.db);
        if !self.should_notify(settings, peer, ok, Instant::now()) {
            return;
        }
        let Ok(permit) = Arc::clone(&self.slots).try_acquire_owned() else {
            tracing::warn!("登录提醒并发已满，跳过本次通知");
            return;
        };
        let timezone = st.config.global.timezone.parse().unwrap_or(chrono_tz::UTC);
        let time = chrono::Utc::now().with_timezone(&timezone).to_rfc3339();
        let st = st.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let (title, body) = if ok {
                ("面板登录成功", format!("来源 IP：{peer}\n发生时间：{time}"))
            } else {
                ("面板登录失败提醒", format!("来源 IP：{peer}\n发生时间：{time}\n10 分钟内连续登录失败达到 {} 次。", settings.threshold))
            };
            let config = st.db.get_notify_config(&st.config.notify);
            Notifier::new(config).send(title, &body).await;
        });
    }
}

async fn get_login_alerts(State(st): State<WebState>, headers: HeaderMap) -> Response {
    if let Err(error) = verify_auth(&st.db, &headers) {
        return error.into_response();
    }
    Json(LoginAlertSettings::load(&st.db)).into_response()
}

async fn save_login_alerts(
    State(st): State<WebState>,
    Extension(alerts): Extension<LoginAlerts>,
    headers: HeaderMap,
    Json(update): Json<LoginAlertUpdate>,
) -> Response {
    if let Err(error) = verify_auth(&st.db, &headers) {
        return error.into_response();
    }
    let _auth = AUTH_LOCK.lock().await;
    let previous = LoginAlertSettings::load(&st.db);
    let settings = LoginAlertSettings {
        success: update.success,
        failure: update.failure,
        threshold: update.threshold,
        lock_enabled: update.lock_enabled.unwrap_or(previous.lock_enabled),
        lock_threshold: update.lock_threshold.unwrap_or(previous.lock_threshold),
        lock_minutes: update.lock_minutes.unwrap_or(previous.lock_minutes),
    };
    if !settings.valid() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "提醒和锁定的失败次数须为 1 到 100，锁定分钟须为 1 到 1440"}))).into_response();
    }
    let value = json!(settings).to_string();
    if st.db.set_setting(LOGIN_ALERTS_KEY, &value).is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "登录提醒设置保存失败"}))).into_response();
    }
    let mut failures = alerts.failures.lock().unwrap();
    if !settings.failure && !settings.lock_enabled {
        failures.clear();
    } else if !settings.lock_enabled {
        failures.retain(|_, entry| entry.locked_until.is_none());
        for entry in failures.values_mut() {
            entry.lock_count = 0;
        }
    }
    Json(settings).into_response()
}

async fn auth_login(
    State(st): State<WebState>,
    Extension(alerts): Extension<LoginAlerts>,
    peer: Option<Extension<IpAddr>>,
    Json(body): Json<AuthPayload>,
) -> Response {
    let _auth = AUTH_LOCK.lock().await;
    let peer = peer.map(|Extension(ip)| ip);
    let settings = LoginAlertSettings::load(&st.db);
    if settings.lock_enabled {
        if let Some(seconds) = peer.and_then(|ip| alerts.retry_after(ip, Instant::now())) {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, seconds.to_string())],
                Json(json!({ "error": format!("登录失败次数过多，请在 {seconds} 秒后重试") })),
            )
                .into_response();
        }
    }

    let stored_user = st
        .db
        .get_setting("auth_username")
        .ok()
        .flatten()
        .unwrap_or_default();
    let stored_hash = st
        .db
        .get_setting("auth_password_hash")
        .ok()
        .flatten()
        .unwrap_or_default();

    if stored_user.is_empty() || body.username.trim() != stored_user {
        alerts.record(&st, peer, body.username.trim(), false);
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "用户名或密码错误" })),
        ).into_response();
    }
    let valid = match stored_hash.split(':').collect::<Vec<_>>().as_slice() {
        ["pbkdf2", salt, _] => derive_password(body.password.clone(), salt.to_string()).await
            .is_some_and(|value| value == stored_hash),
        [salt, hash] => sha256_hex(&format!("{salt}:{}", body.password)) == *hash,
        _ => false,
    };
    if !valid {
        alerts.record(&st, peer, &stored_user, false);
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "用户名或密码错误" })),
        ).into_response();
    }
    if !stored_hash.starts_with("pbkdf2:") {
        if let Some(hash) = derive_password(body.password, random_hex(16)).await {
            if let Err(err) = st.db.set_setting("auth_password_hash", &hash) {
                tracing::warn!(%err, "password upgrade failed");
            }
        }
    }
    alerts.record(&st, peer, &stored_user, true);
    let token = issue_token(&st.db, &stored_user);
    (
        StatusCode::OK,
        Json(json!({ "token": token, "username": stored_user })),
    ).into_response()
}

async fn auth_change_password(
    State(st): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<AuthPayload>,
) -> impl IntoResponse {
    let _auth = AUTH_LOCK.lock().await;
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let user = body.username.trim();
    if user.is_empty() || user.contains(':') || body.password.len() < 6 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "用户名不能为空或包含冒号，且密码长度至少 6 位" })),
        )
            .into_response();
    }
    let Some(hash) = derive_password(body.password, random_hex(16)).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if st.db.save_admin(user, &hash, &random_hex(32), false).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let token = issue_token(&st.db, user);
    Json(json!({ "ok": true, "token": token, "username": user })).into_response()
}

async fn auth_logout(State(st): State<WebState>, headers: HeaderMap) -> Response {
    let _auth = AUTH_LOCK.lock().await;
    if let Err(err) = verify_auth(&st.db, &headers) {
        return err.into_response();
    }
    if st.db.set_setting("auth_secret", &random_hex(32)).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    Json(json!({"ok": true})).into_response()
}

async fn auth_login_logs(State(st): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    Json(st.db.list_login_logs(100).unwrap_or_default()).into_response()
}

async fn get_dashboard(State(st): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    match st.db.dashboard_stats(st.config.global.timezone.parse().unwrap_or(chrono_tz::UTC)) {
        Ok(stats) => Json(stats).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_tasks(State(st): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    match st.db.list_tasks() {
        Ok(mut tasks) => {
            let tz = st.config.global.timezone.parse().unwrap_or(chrono_tz::UTC);
            let now = chrono::Utc::now().with_timezone(&tz);
            for task in &mut tasks {
                task.active = crate::scheduler::active(task.id);
                if task.enabled {
                    task.next_run_at = crate::scheduler::parse_cron(&task.cron).ok()
                        .and_then(|s| s.after(&now).next()).map(|t| t.to_rfc3339());
                }
            }
            Json(tasks).into_response()
        },
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct TaskPayload {
    name: String,
    enabled: Option<bool>,
    #[serde(default = "default_js")]
    task_type: String,
    plugin: Option<String>,
    command: Option<String>,
    #[serde(default)]
    args: Option<Vec<String>>,
    cron: String,
    retry_cron: Option<String>,
    max_retries: Option<i64>,
    notify_success: Option<bool>,
    notify_failure: Option<bool>,
    #[serde(default)]
    jitter_secs: i64,
    #[serde(default = "default_unit")]
    jitter_unit: String,
    timeout_secs: Option<i64>,
    #[serde(default)]
    labels: String,
    #[serde(default)]
    subscription_name: Option<String>,
}

fn default_true() -> bool {
    true
}
fn default_js() -> String {
    "js".to_string()
}
fn default_unit() -> String {
    "s".to_string()
}
fn default_timeout() -> i64 {
    60
}

fn validate_task(
    db: &Database,
    config: &AppConfig,
    task: &TaskPayload,
    args: &[String],
) -> Result<(), Response> {
    match task.task_type.as_str() {
        "backup" => {
            if task.plugin.is_none() && task.command.is_none() && task.subscription_name.is_none() {
                crate::cloud_backup::validate(db, args).map_err(|err| {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": err.to_string()})),
                    )
                        .into_response()
                })
            } else {
                Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "内置备份任务不能绑定插件、命令或订阅"
                    })),
                )
                    .into_response())
            }
        }

        "js" if task.command.is_none() => Ok(()),
        "exec"
            if task.plugin.is_none()
                && config.permits_exec(&task.name, task.command.as_deref(), args) =>
        {
            Ok(())
        }
        _ => Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "请在本机 config.toml 启用同名外部任务，绝对命令路径及参数必须一致"
            })),
        )
            .into_response()),
    }
}

#[derive(Deserialize)]
struct CronPreviewPayload {
    cron: String,
    retry: bool,
}

fn parse_retry_cron(expression: &str) -> anyhow::Result<cron::Schedule> {
    anyhow::ensure!(
        matches!(expression.split_whitespace().count(), 5 | 6),
        "重试 Cron 须包含 5 或 6 个字段"
    );
    crate::scheduler::parse_cron(expression)
        .map_err(|err| anyhow::anyhow!("重试 Cron 无效：{err}"))
}

fn cron_preview_times(
    body: &CronPreviewPayload,
    now: chrono::DateTime<chrono_tz::Tz>,
) -> anyhow::Result<Vec<String>> {
    let schedule = if body.retry {
        parse_retry_cron(&body.cron)?
    } else {
        crate::scheduler::parse_cron(&body.cron)
            .map_err(|err| anyhow::anyhow!("Cron 表达式无效：{err}"))?
    };
    Ok(schedule
        .after(&now)
        .filter(|time| *time > now)
        .take(10)
        .map(|time| time.to_rfc3339())
        .collect())
}

async fn preview_cron(
    State(st): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<CronPreviewPayload>,
) -> Response {
    if let Err(error) = verify_auth(&st.db, &headers) {
        return error.into_response();
    }
    let Ok(timezone) = st.config.global.timezone.parse::<chrono_tz::Tz>() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "服务时区配置无效"})),
        )
            .into_response();
    };
    let now = chrono::Utc::now().with_timezone(&timezone);
    match cron_preview_times(&body, now) {
        Ok(times) => Json(json!({"timezone": timezone.name(), "times": times})).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

fn task_retry_settings<'a>(
    body: &'a TaskPayload,
    previous: Option<(&'a str, i64)>,
) -> anyhow::Result<(&'a str, i64)> {
    let (old_cron, old_max) = previous.unwrap_or_default();
    let retry_cron = body.retry_cron.as_deref().unwrap_or(old_cron).trim();
    let max_retries = body.max_retries.unwrap_or(old_max);
    anyhow::ensure!((0..=10).contains(&max_retries), "重试次数须为 0 到 10");
    if retry_cron.is_empty() {
        anyhow::ensure!(max_retries == 0, "启用重试时须填写重试 Cron");
    } else {
        parse_retry_cron(retry_cron)?;
    }
    Ok((retry_cron, max_retries))
}

async fn create_task(
    State(st): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<TaskPayload>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    if let Err(e) = crate::scheduler::parse_cron(&body.cron) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response();
    }
    if let Err(response) = validate_task(&st.db, &st.config, &body, body.args.as_deref().unwrap_or_default()) {
        return response;
    }
    let (retry_cron, max_retries) = match task_retry_settings(&body, None) {
        Ok(settings) => settings,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response()
        }
    };
    match st.db.upsert_task(
        None,
        &body.name,
        body.enabled.unwrap_or(true),
        &body.task_type,
        body.plugin.as_deref(),
        body.command.as_deref(),
        body.args.as_deref().unwrap_or_default(),
        &body.cron,
        body.jitter_secs,
        &body.jitter_unit,
        body.timeout_secs.unwrap_or_else(default_timeout),
        &body.labels,
        body.subscription_name.as_deref(),
        retry_cron,
        max_retries,
        body.notify_success.unwrap_or(true),
        body.notify_failure.unwrap_or(true),
    ) {
        Ok(id) => Json(json!({ "id": id })).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn update_task(
    State(st): State<WebState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<TaskPayload>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    if let Err(e) = crate::scheduler::parse_cron(&body.cron) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response();
    }
    let previous = match st.db.get_task(id) {
        Ok(Some(task)) => task,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if body.task_type == "backup" && previous.subscription_name.is_some() {
        return (StatusCode::BAD_REQUEST, Json(json!({
            "error": "订阅任务不能转为内置备份任务"
        }))).into_response();
    }
    if let Err(response) = validate_task(&st.db, &st.config, &body, body.args.as_deref().unwrap_or(&previous.args)) {
        return response;
    }
    let (retry_cron, max_retries) = match task_retry_settings(&body, Some((&previous.retry_cron, previous.max_retries))) {
        Ok(settings) => settings,
        Err(err) => return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        ).into_response(),
    };
    match st.db.upsert_task(
        Some(id),
        &body.name,
        body.enabled.unwrap_or(previous.enabled),
        &body.task_type,
        body.plugin.as_deref(),
        body.command.as_deref(),
        body.args.as_deref().unwrap_or(&previous.args),
        &body.cron,
        body.jitter_secs,
        &body.jitter_unit,
        body.timeout_secs.unwrap_or(previous.timeout_secs),
        &body.labels,
        previous.subscription_name.as_deref(),
        retry_cron,
        max_retries,
        body.notify_success.unwrap_or(previous.notify_success),
        body.notify_failure.unwrap_or(previous.notify_failure),
    ) {
        Ok(id) => Json(json!({ "id": id })).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_task(
    State(st): State<WebState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let _ = st.db.delete_task(id);
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct TogglePayload {
    enabled: bool,
}

async fn toggle_task(
    State(st): State<WebState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<TogglePayload>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let _ = st.db.set_task_enabled(id, body.enabled);
    Json(json!({ "ok": true })).into_response()
}

async fn run_task_now(
    State(st): State<WebState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let Some(_reservation) = crate::scheduler::reserve(id) else {
        return (StatusCode::CONFLICT, Json(json!({"error":"任务已在运行或队列已满"}))).into_response();
    };
    let Ok(_permit) = crate::scheduler::WORKERS.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    Box::pin(run_reserved_task(st, id)).await
}

// Keep queued HTTP futures small. Allocate the plugin and notification
// state machines only after a worker permit has been acquired.
async fn run_reserved_task(st: WebState, id: i64) -> Response {
    let Some(db_task) = st.db.get_task(id).ok().flatten() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "任务不存在" })),
        )
            .into_response();
    };
    let started = Instant::now();
    match crate::scheduler::execute_saved_task(
        &db_task, &st.config, &st.config_path, &st.db, &st.store, None,
    ).await {
        Ok(results) => {
            let dur_ms = started.elapsed().as_millis() as i64;
            let all_ok = results.iter().all(|r| r.ok);
            let (title, body) = format_notification(&db_task.name, &results);
            let output = crate::runner::format_run_log(&body, &results);
            let _ = st
                .db
                .record_run(Some(db_task.id), &db_task.name, all_ok, dur_ms, &title, &output);
            if crate::runner::has_security_alert(&results)
                || (all_ok && db_task.notify_success)
                || (!all_ok && db_task.notify_failure)
            {
                let notify_cfg = st.db.get_notify_config(&st.config.notify);
                Notifier::new(notify_cfg).send(&title, &body).await;
            }
            Json(json!({
                "ok": all_ok,
                "duration_ms": dur_ms,
                "title": title,
                "output": output
            }))
            .into_response()
        }
        Err(err) => {
            let dur_ms = started.elapsed().as_millis() as i64;
            let msg = err.to_string();
            let _ = st
                .db
                .record_run(Some(db_task.id), &db_task.name, false, dur_ms, "执行异常", &msg);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": msg })),
            )
                .into_response()
        }
    }
}

async fn list_envs(State(st): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    Json(st.db.list_envs().unwrap_or_default()).into_response()
}

#[derive(Deserialize)]
struct EnvPayload {
    name: String,
    value: Option<String>,
    #[serde(default)]
    remark: String,
    #[serde(default = "default_true")]
    enabled: bool,
}

async fn create_env(
    State(st): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<EnvPayload>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    match st
        .db
        .upsert_env(None, body.name.trim(), body.value.as_deref().filter(|v| !v.trim().is_empty()), &body.remark, body.enabled)
    {
        Ok(id) => Json(json!({ "id": id })).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn update_env(
    State(st): State<WebState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<EnvPayload>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    match st.db.upsert_env(
        Some(id),
        body.name.trim(),
        body.value.as_deref().filter(|v| !v.trim().is_empty()),
        &body.remark,
        body.enabled,
    ) {
        Ok(id) => Json(json!({ "id": id })).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_env(
    State(st): State<WebState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let _ = st.db.delete_env(id);
    Json(json!({ "ok": true })).into_response()
}

async fn list_subs(State(st): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    Json(st.db.list_subscriptions().unwrap_or_default()).into_response()
}

#[derive(Deserialize)]
struct SubPayload {
    name: String,
    url: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "default_true")]
    auto_add_cron: bool,
    #[serde(default)]
    auto_sync: Option<bool>,
    #[serde(default = "default_batch_size")]
    batch_size: i64,
    #[serde(default = "default_stagger_mins")]
    stagger_mins: i64,
    #[serde(default)]
    selected_plugins: Vec<String>,
}

fn default_batch_size() -> i64 {
    2
}
fn default_stagger_mins() -> i64 {
    15
}

#[derive(Deserialize)]
struct DiscoverPayload {
    url: String,
}

async fn discover_sub_plugins(
    State(st): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<DiscoverPayload>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let Some((owner, repo)) = parse_github_repo(&body.url) else {
        return Json(json!({ "is_multi_plugin": false, "plugins": [] })).into_response();
    };
    let client = reqwest::Client::builder()
        .user_agent("sichen")
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .unwrap();
    let tree_url = format!("{}/git/trees/HEAD?recursive=1", plugin_api(&owner, &repo));
    let resp = match client.get(&tree_url).send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("扫描仓库失败: HTTP {}", r.status()) })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("扫描仓库网络异常: {e}") })),
            )
                .into_response();
        }
    };
    let v: serde_json::Value = resp.json().await.unwrap_or_default();
    let paths: Vec<String> = v["tree"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter(|item| item["type"].as_str() == Some("blob"))
                .filter_map(|item| item["path"].as_str().map(|s| s.to_string()))
                .filter(|p| p.ends_with(".js"))
                .collect()
        })
        .unwrap_or_default();

    let has_plugins_dir = paths.iter().any(|p| p.starts_with("plugins/"));
    let mut folder_counts: HashMap<String, usize> = HashMap::new();
    let mut root_js_count = 0usize;

    for p in paths {
        let rel = if has_plugins_dir {
            match p.strip_prefix("plugins/") {
                Some(r) => r,
                None => continue,
            }
        } else {
            p.as_str()
        };
        if let Some((folder, _rest)) = rel.split_once('/') {
            *folder_counts.entry(folder.to_string()).or_insert(0) += 1;
        } else {
            root_js_count += 1;
        }
    }

    // If there are multiple top-level folders (and no root .js files, or >=2 plugin folders), treat as multi-plugin repo
    let mut plugins: Vec<serde_json::Value> = folder_counts
        .into_iter()
        .map(|(id, count)| json!({ "id": id, "file_count": count }))
        .collect();
    plugins.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));

    let is_multi_plugin = plugins.len() >= 2 || (plugins.len() == 1 && root_js_count == 0);
    Json(json!({
        "is_multi_plugin": is_multi_plugin,
        "plugins": plugins,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct ManifestTaskEntry {
    name: String,
    url: String,
    #[serde(default)]
    plugin: Option<String>,
    #[serde(default)]
    cron: Option<String>,
    #[serde(default)]
    jitter_secs: Option<i64>,
}

/// Shift a 5-field cron expression (`min hour dom mon dow`) by `offset_mins` for batch staggering.
fn stagger_cron(base_cron: &str, offset_mins: i64) -> String {
    if offset_mins <= 0 {
        return base_cron.to_string();
    }
    let parts: Vec<&str> = base_cron.split_whitespace().collect();
    if parts.len() == 5 {
        if let (Ok(m), Ok(h)) = (parts[0].parse::<i64>(), parts[1].parse::<i64>()) {
            let total = (h * 60 + m + offset_mins).rem_euclid(24 * 60);
            let nh = total / 60;
            let nm = total % 60;
            return format!("{nm} {nh} {} {} {}", parts[2], parts[3], parts[4]);
        }
    }
    base_cron.to_string()
}

async fn create_sub(
    State(st): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<SubPayload>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    match st.db.upsert_subscription(
        None,
        body.name.trim(),
        body.url.trim(),
        body.enabled,
        body.auto_add_cron,
        body.batch_size,
        body.stagger_mins,
        &body.selected_plugins,
        body.auto_sync,
    ) {
        Ok(id) => Json(json!({ "id": id })).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn update_sub(
    State(st): State<WebState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<SubPayload>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let _sync_guard = SUBSCRIPTION_SYNC_LOCK.lock().await;
    match st.db.upsert_subscription(
        Some(id),
        body.name.trim(),
        body.url.trim(),
        body.enabled,
        body.auto_add_cron,
        body.batch_size,
        body.stagger_mins,
        &body.selected_plugins,
        body.auto_sync,
    ) {
        Ok(id) => Json(json!({ "id": id })).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_sub(
    State(st): State<WebState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let _sync_guard = SUBSCRIPTION_SYNC_LOCK.lock().await;
    let _ = st.db.delete_subscription(id);
    Json(json!({ "ok": true })).into_response()
}

/// Extract `(owner, repo)` from GitHub or GitHub mirror URLs like `https://github.com/owner/repo(.git)`.
fn parse_github_repo(url: &str) -> Option<(String, String)> {
    let cleaned = url
        .trim()
        .trim_end_matches('/')
        .trim_end_matches(".git");
    if cleaned.ends_with(".js") || cleaned.ends_with(".json") {
        return None;
    }
    let after_scheme = cleaned
        .strip_prefix("https://")
        .or_else(|| cleaned.strip_prefix("http://"))?;
    let parts: Vec<&str> = after_scheme.split('/').collect();
    if parts.len() == 3 && (parts[0].contains("github")) {
        return Some((parts[1].to_string(), parts[2].to_string()));
    }
    None
}

const OFFICIAL_PLUGINS: [&str; 2] = ["checkin-hub-rs-plugins", "sichen-plugins"];

fn official_plugins(owner: &str, repo: &str) -> bool {
    owner.eq_ignore_ascii_case("SamProjects")
        && OFFICIAL_PLUGINS.iter().any(|name| name.eq_ignore_ascii_case(repo))
}

fn plugin_api(owner: &str, repo: &str) -> String {
    if official_plugins(owner, repo) {
        "https://api.github.com/repositories/1501486407".into()
    } else {
        format!("https://api.github.com/repos/{owner}/{repo}")
    }
}

fn plugin_download_repo<'a>(owner: &str, repo: &'a str, url: &str, sha: &str) -> anyhow::Result<&'a str> {
    if !official_plugins(owner, repo) {
        return Ok(repo);
    }
    OFFICIAL_PLUGINS.into_iter().find(|name| {
        url.eq_ignore_ascii_case(&format!("https://github.com/SamProjects/{name}/commit/{sha}"))
    }).ok_or_else(|| anyhow::anyhow!("官方插件仓库的提交地址不匹配"))
}

const MAX_GITHUB_SCRIPT_BYTES: usize = 1024 * 1024;
const MAX_GITHUB_TREE_BYTES: usize = 8 * 1024 * 1024;
static SUBSCRIPTION_SYNC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Deserialize)]
struct GitHubCommit {
    #[serde(default)]
    html_url: String,
    sha: String,
    commit: GitHubCommitDetails,
}

#[derive(Deserialize)]
struct GitHubCommitDetails {
    tree: GitHubTreeRef,
}

#[derive(Deserialize)]
struct GitHubTreeRef {
    sha: String,
}

#[derive(Deserialize)]
struct GitHubTree {
    sha: String,
    truncated: bool,
    tree: Vec<GitHubTreeEntry>,
}

#[derive(Deserialize)]
struct GitHubTreeEntry {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    sha: String,
}

impl GitHubTree {
    fn scripts(self, selected: &[String]) -> anyhow::Result<Vec<GitHubTreeEntry>> {
        anyhow::ensure!(!self.truncated, "GitHub 仓库文件列表已截断");
        let mut scripts: Vec<_> = self.tree.into_iter()
            .filter(|entry| entry.kind == "blob" && entry.path.ends_with(".js"))
            .collect();
        if scripts.iter().any(|entry| entry.path.starts_with("plugins/")) {
            scripts.retain(|entry| entry.path.starts_with("plugins/"));
        }
        if !selected.is_empty() {
            scripts.retain(|entry| {
                let path = entry.path.strip_prefix("plugins/").unwrap_or(&entry.path);
                path.split_once('/').is_some_and(|(folder, _)| selected.iter().any(|name| name == folder))
            });
        }
        anyhow::ensure!(!scripts.is_empty(), "仓库中没有匹配的脚本");
        Ok(scripts)
    }
}

async fn github_response_bytes(
    request: reqwest::RequestBuilder,
    limit: usize,
) -> anyhow::Result<Vec<u8>> {
    let mut response = request.send().await?.error_for_status()?;
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(chunk.len() <= limit - data.len(), "GitHub 响应超过 {limit} 字节");
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

fn is_github_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn verified_github_script(bytes: Vec<u8>, sha: &str) -> anyhow::Result<String> {
    let mut hash = ring::digest::Context::new(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY);
    hash.update(format!("blob {}\0", bytes.len()).as_bytes());
    hash.update(&bytes);
    anyhow::ensure!(hex::encode(hash.finish().as_ref()) == sha, "脚本内容与 Git blob SHA 不符");
    Ok(String::from_utf8(bytes)?)
}

async fn download_github_script(
    client: &reqwest::Client,
    api: &str,
    raw_root: &reqwest::Url,
    proxy: &str,
    entry: &GitHubTreeEntry,
) -> anyhow::Result<String> {
    anyhow::ensure!(is_github_sha(&entry.sha), "无效的 Git blob SHA");
    let mut url = raw_root.clone();
    url.path_segments_mut().expect("GitHub HTTPS URL")
        .extend(entry.path.split('/'));
    let raw = github_response_bytes(
        client.get(apply_gh_proxy(proxy, url.as_str())), MAX_GITHUB_SCRIPT_BYTES,
    ).await.and_then(|data| verified_github_script(data, &entry.sha));
    if let Ok(content) = raw {
        return Ok(content);
    }
    let blob_url = format!("{api}/git/blobs/{}", entry.sha);
    let data = github_response_bytes(
        client.get(blob_url)
            .header(header::CACHE_CONTROL, "no-cache")
            .header(header::ACCEPT, "application/vnd.github.raw+json"),
        MAX_GITHUB_SCRIPT_BYTES,
    ).await?;
    verified_github_script(data, &entry.sha)
}

#[derive(Default, Deserialize)]
struct ScriptApprovals {
    #[serde(default)]
    approvals: Vec<String>,
}

#[derive(Serialize)]
struct ScriptReview {
    name: String,
    domains: Vec<String>,
    sha256: String,
}

impl ScriptReview {
    fn new(name: String, content: &str) -> anyhow::Result<Self> {
        let domains =
            crate::domains::parse(content).map_err(|err| anyhow::anyhow!("{name}: {err}"))?;
        let mut hash = Sha256::new();
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name.as_bytes());
        hash.update(content.as_bytes());
        let sha256 = hex::encode(hash.finalize());
        Ok(Self {
            name,
            domains,
            sha256,
        })
    }
}

fn pending_script_review<'a>(
    reviews: impl IntoIterator<Item = &'a ScriptReview>,
    approvals: &[String],
) -> Option<Response> {
    let reviews: Vec<_> = reviews.into_iter().collect();
    let expected: std::collections::HashSet<_> = reviews
        .iter()
        .map(|review| review.sha256.as_str())
        .collect();
    let provided: std::collections::HashSet<_> = approvals.iter().map(String::as_str).collect();
    (provided != expected).then(|| Json(json!({"ok": false, "review": reviews})).into_response())
}

#[derive(Default)]
struct SubscriptionTask {
    title: Option<String>,
    plugin: Option<String>,
    cron: Option<String>,
    jitter_secs: Option<i64>,
}

struct SubscriptionScript {
    review: ScriptReview,
    content: String,
    source: String,
    task: Option<SubscriptionTask>,
}

#[derive(Default)]
struct SubscriptionScripts {
    scripts: Vec<SubscriptionScript>,
    total_bytes: usize,
}

impl SubscriptionScripts {
    fn add(
        &mut self,
        name: String,
        content: String,
        source: &str,
        task: Option<SubscriptionTask>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.scripts.len() < 512 && content.len() <= 8 * 1024 * 1024 - self.total_bytes,
            "订阅脚本超过审阅大小限制"
        );
        anyhow::ensure!(
            !self.scripts.iter().any(|script| script.review.name == name),
            "订阅包含重复脚本 {name}"
        );
        let review = ScriptReview::new(name, &content)?;
        self.total_bytes += content.len();
        self.scripts.push(SubscriptionScript {
            review,
            content,
            source: source.to_owned(),
            task,
        });
        Ok(())
    }
}

struct SubscriptionReview<'a> {
    review: ScriptReview,
    source: &'a str,
}

fn sorted_domains(domains: &[String]) -> Vec<String> {
    let mut domains: Vec<_> = domains
        .iter()
        .map(|domain| domain.to_ascii_lowercase())
        .collect();
    domains.sort_unstable();
    domains.dedup();
    domains
}

#[derive(Default)]
struct SubscriptionPlan<'a> {
    pending: Vec<SubscriptionReview<'a>>,
    unchanged: HashMap<String, std::path::PathBuf>,
}

fn subscription_plan<'a>(
    st: &WebState,
    sub: &crate::db::DbSubscription,
    all_subs: &[crate::db::DbSubscription],
    batch: &'a SubscriptionScripts,
) -> anyhow::Result<SubscriptionPlan<'a>> {
    let grants: HashMap<_, _> = st
        .db
        .load_subscription_script_grants(sub.id, &sub.url)?
        .into_iter()
        .map(|(path, source, domains)| (path, (source, domains)))
        .collect();
    // Old JSON manifests did not record each script URL, so their child sources
    // cannot be recovered. GitHub and single-script subscriptions have known paths.
    let legacy = !sub.url.ends_with(".json")
        && st
            .db
            .may_use_legacy_subscription_scripts(sub.id, &sub.url)?;
    let mut plan = SubscriptionPlan::default();
    for script in &batch.scripts {
        let name = &script.review.name;
        let domains = sorted_domains(&script.review.domains);
        let path = plugin_mgr::script_path(&st.config.global.plugins_dir, name)?;
        let installed = std::fs::metadata(&path)
            .ok()
            .filter(|meta| meta.len() <= MAX_GITHUB_SCRIPT_BYTES as u64)
            .and_then(|_| std::fs::read_to_string(&path).ok());
        let installed_domains = installed
            .as_deref()
            .and_then(|script| crate::domains::parse(script).ok())
            .map(|domains| sorted_domains(&domains));
        let is_subset_of = |prior: &[String]| {
            domains
                .iter()
                .all(|domain| prior.binary_search(domain).is_ok())
        };
        let permitted = grants.get(name).is_some_and(|(source, granted)| {
            let granted = sorted_domains(granted);
            source == &script.source
                && installed_domains.as_ref() == Some(&granted)
                && is_subset_of(&granted)
        });
        if permitted {
            if installed.as_deref() == Some(script.content.as_str()) {
                plan.unchanged.insert(name.clone(), path);
            }
            continue;
        }
        if legacy
            && script.source == sub.url
            && installed_domains.as_deref().is_some_and(is_subset_of)
            && !all_subs
                .iter()
                .any(|other| other.id != sub.id && subscription_claims_script(other, name))
            && !st.db.subscription_script_has_grant(name)?
        {
            continue;
        }
        // Include both source URLs and the subscription ID so an in-flight
        // approval cannot be reused after changing the subscription source.
        let sha256 =
            sha256_hex(&json!([sub.id, sub.url, script.source, script.review.sha256]).to_string());
        let review = ScriptReview {
            name: name.clone(),
            domains,
            sha256,
        };
        plan.pending.push(SubscriptionReview {
            review,
            source: &script.source,
        });
    }
    Ok(plan)
}

fn subscription_claims_script(sub: &crate::db::DbSubscription, name: &str) -> bool {
    if let Some((_, repo)) = parse_github_repo(&sub.url) {
        return name
            .split_once('/')
            .is_some_and(|(prefix, _)| prefix.eq_ignore_ascii_case(&repo));
    }
    sub.url.ends_with(".json")
        || name
            .strip_suffix(".js")
            .is_some_and(|path| path == sub.name.trim_end_matches(".js"))
}

fn permission_fingerprint(
    sub: &crate::db::DbSubscription,
    pending: &[SubscriptionReview<'_>],
) -> String {
    let mut scopes: Vec<_> = pending
        .iter()
        .map(|item| {
            (
                &item.review.name,
                item.source,
                sorted_domains(&item.review.domains),
            )
        })
        .collect();
    scopes.sort_unstable();
    sha256_hex(&json!([sub.url, scopes]).to_string())
}

fn subscription_state_error(st: &WebState, id: i64, err: anyhow::Error) -> Response {
    tracing::warn!(subscription_id = id, %err, "无法更新订阅授权状态");
    let status = "同步失败：无法更新订阅授权状态";
    let _ = st.db.update_subscription_sync(id, status);
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "ok": false, "error": status })),
    )
        .into_response()
}

async fn sync_sub(
    State(st): State<WebState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    if st.config.global.lock_plugins || st.config.global.plugin_env.is_some() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error":"本机已锁定插件，请由部署管理员维护脚本"})),
        )
            .into_response();
    }
    let approvals = if body.is_empty() {
        ScriptApprovals::default()
    } else {
        match serde_json::from_slice::<ScriptApprovals>(&body) {
            Ok(approvals) => approvals,
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "无效的审批 JSON"})),
                )
                    .into_response()
            }
        }
    };
    sync_subscription(st, id, approvals, false).await
}

pub async fn auto_sync_subscription(st: WebState, id: i64) {
    let response = sync_subscription(st, id, ScriptApprovals::default(), true).await;
    if response.status().is_server_error() {
        tracing::warn!(subscription_id = id, status = %response.status(), "订阅自动同步失败");
    }
}

async fn sync_subscription(
    st: WebState,
    id: i64,
    approvals: ScriptApprovals,
    automatic: bool,
) -> Response {
    let guard = SUBSCRIPTION_SYNC_LOCK.lock().await;
    if st.config.global.lock_plugins || st.config.global.plugin_env.is_some() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let subs = match st.db.list_subscriptions() {
        Ok(subs) => subs,
        Err(err) => {
            tracing::warn!(%err, "无法读取订阅");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let Some(sub) = subs.iter().find(|s| s.id == id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "订阅不存在" })),
        )
            .into_response();
    };
    if automatic
        && !(sub.enabled
            && sub.auto_sync
            && crate::scheduler::subscription_sync_due(sub.last_sync_at.as_deref()))
    {
        return StatusCode::NO_CONTENT.into_response();
    }

    let mut batch = SubscriptionScripts::default();
    let mut revision = None;
    let fetch_result = async {
        if let Some((owner, repo)) = parse_github_repo(&sub.url) {
            let client = reqwest::Client::builder()
                .user_agent("sichen")
                .timeout(std::time::Duration::from_secs(30))
                .build()?;
            let api = plugin_api(&owner, &repo);
            let data = github_response_bytes(
                client
                    .get(format!("{api}/commits/HEAD"))
                    .header(header::CACHE_CONTROL, "no-cache")
                    .header(header::ACCEPT, "application/vnd.github+json"),
                1024 * 1024,
            )
            .await?;
            let head: GitHubCommit = serde_json::from_slice(&data)?;
            anyhow::ensure!(is_github_sha(&head.sha), "无效的 GitHub 提交 SHA");
            revision = Some(head.sha[..12].to_owned());
            let tree_sha = head.commit.tree.sha;
            anyhow::ensure!(is_github_sha(&tree_sha), "无效的 GitHub 文件树 SHA");
            let data = github_response_bytes(
                client.get(format!("{api}/git/trees/{tree_sha}?recursive=1")),
                MAX_GITHUB_TREE_BYTES,
            )
            .await?;
            let tree: GitHubTree = serde_json::from_slice(&data)?;
            anyhow::ensure!(tree.sha == tree_sha, "GitHub 文件树 SHA 与提交不符");
            // Only change the download source. Task paths retain the subscribed name.
            let raw_repo = plugin_download_repo(&owner, &repo, &head.html_url, &head.sha)?;
            let raw_root = reqwest::Url::parse(&format!(
                "https://raw.githubusercontent.com/{owner}/{raw_repo}/{}",
                head.sha
            ))?;
            let scripts = tree.scripts(&sub.selected_plugins)?;
            let gh_proxy = get_gh_proxy_prefix(&st.db);
            for entry in scripts {
                let content = download_github_script(&client, &api, &raw_root, &gh_proxy, &entry)
                    .await
                    .map_err(|err| anyhow::anyhow!("{}: {err}", entry.path))?;
                let local_rel = entry.path.strip_prefix("plugins/").unwrap_or(&entry.path);
                let name = format!("{repo}/{local_rel}");
                let task = (content.contains("export async function run")
                    || content.contains("export function run"))
                .then(SubscriptionTask::default);
                batch.add(name, content, &sub.url, task)?;
            }
        } else if sub.url.ends_with(".json") {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()?;
            let data = github_response_bytes(client.get(&sub.url), 1024 * 1024).await?;
            for item in serde_json::from_slice::<Vec<ManifestTaskEntry>>(&data)? {
                let requested_name = item.plugin.as_deref().unwrap_or(&item.name);
                let (name, content) =
                    plugin_mgr::fetch_plugin(&item.url, Some(requested_name)).await?;
                let task = SubscriptionTask {
                    title: Some(item.name),
                    plugin: item.plugin,
                    cron: item.cron,
                    jitter_secs: item.jitter_secs,
                };
                batch.add(name, content, &item.url, Some(task))?;
            }
        } else {
            let (name, content) = plugin_mgr::fetch_plugin(&sub.url, Some(&sub.name)).await?;
            let task = SubscriptionTask {
                plugin: Some(sub.name.clone()),
                ..Default::default()
            };
            batch.add(name, content, &sub.url, Some(task))?;
        }
        anyhow::ensure!(!batch.scripts.is_empty(), "订阅中没有匹配的脚本");
        for script in &batch.scripts {
            plugin_mgr::script_path(&st.config.global.plugins_dir, &script.review.name)?;
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    let revision = revision.map(|sha| format!(" [{sha}]")).unwrap_or_default();
    if let Err(err) = fetch_result {
        let status = format!("同步失败{revision}: {err}");
        let _ = st.db.update_subscription_sync(id, &status);
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": status })),
        )
            .into_response();
    }
    let SubscriptionPlan { pending, unchanged } = match subscription_plan(&st, sub, &subs, &batch) {
        Ok(plan) => plan,
        Err(err) => return subscription_state_error(&st, id, err),
    };
    if automatic && !pending.is_empty() {
        let status = format!("待授权：{} 个脚本需要确认域名权限", pending.len());
        let fingerprint = permission_fingerprint(sub, &pending);
        let notify = match st.db.record_subscription_pending(id, &fingerprint, &status) {
            Ok(notify) => notify,
            Err(err) => return subscription_state_error(&st, id, err),
        };
        drop(guard);
        if notify {
            let body = pending
                .iter()
                .map(|item| {
                    let review = &item.review;
                    let domains = if review.domains.is_empty() {
                        "无".to_owned()
                    } else {
                        review.domains.join(", ")
                    };
                    format!("{}（域名：{}）", review.name, domains)
                })
                .collect::<Vec<_>>()
                .join("\n");
            let notify_cfg = st.db.get_notify_config(&st.config.notify);
            Notifier::new(notify_cfg)
                .send(&format!("订阅待授权 {}", sub.name), &body)
                .await;
        }
        return Json(json!({ "ok": false, "status": status })).into_response();
    }
    let pending_reviews = pending.iter().map(|pending| &pending.review);
    if pending.is_empty() && !approvals.approvals.is_empty() {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "订阅授权清单已变化，请重新同步" })),
        )
            .into_response();
    }
    if let Some(response) = pending_script_review(pending_reviews, &approvals.approvals) {
        return response;
    }
    let total = batch.scripts.len();
    if !automatic || unchanged.len() != total {
        if let Err(err) = st.db.save_subscription_script_grants(id, &sub.url, &[]) {
            return subscription_state_error(&st, id, err);
        }
    }
    let mut installed = 0;
    let mut tasks = 0;
    let mut failures = 0;
    for script in batch.scripts {
        let path = if let Some(path) = unchanged.get(&script.review.name).filter(|_| automatic) {
            path.clone()
        } else {
            if let Err(err) = st.db.clear_subscription_script_grant(&script.review.name) {
                return subscription_state_error(&st, id, err);
            }
            let path = match plugin_mgr::write_script(
                &st.config.global.plugins_dir,
                &script.review.name,
                &script.content,
            ) {
                Ok(path) => path,
                Err(err) => {
                    tracing::warn!(path = %script.review.name, %err, "订阅脚本写入失败");
                    failures += 1;
                    continue;
                }
            };
            let grant = (
                script.review.name.clone(),
                script.source,
                sorted_domains(&script.review.domains),
            );
            if let Err(err) = st
                .db
                .save_subscription_script_grants(id, &sub.url, &[grant])
            {
                return subscription_state_error(&st, id, err);
            }
            path
        };
        installed += 1;
        if let Some(task) = script.task.filter(|_| sub.auto_add_cron) {
            let plugin = task
                .plugin
                .unwrap_or_else(|| script.review.name.trim_end_matches(".js").to_owned());
            let meta = plugin_mgr::parse_meta(&path, plugin.clone());
            let cron = task
                .cron
                .or(meta.cron)
                .unwrap_or_else(|| "0 8 * * *".to_owned());
            let batch_idx = tasks as i64 / sub.batch_size.max(1);
            let cron = stagger_cron(&cron, batch_idx * sub.stagger_mins);
            let title = task.title.as_deref().unwrap_or(&meta.title);
            if st
                .db
                .insert_subscription_task(
                    title,
                    true,
                    "js",
                    Some(&plugin),
                    None,
                    &[],
                    &cron,
                    task.jitter_secs.unwrap_or(180),
                    "s",
                    60,
                    &sub.name,
                    Some(&sub.name),
                )
                .is_ok()
            {
                tasks += 1;
            } else {
                failures += 1;
            }
        }
    }
    if failures == 0 {
        if let Err(err) = st.db.clear_subscription_pending(id) {
            return subscription_state_error(&st, id, err);
        }
    }
    let result = if failures == 0 { "成功" } else { "失败" };
    let status =
        format!("同步{result}{revision}: {installed}/{total} 个脚本，已处理 {tasks} 个子任务");
    let _ = st.db.update_subscription_sync(id, &status);
    Json(json!({ "ok": failures == 0, "status": status })).into_response()
}

#[derive(Serialize)]
struct ScriptInfo {
    name: String,
    title: String,
    cron: Option<String>,
    fields: Vec<String>,
    url: Option<String>,
    guide: Option<String>,
    snippet: Option<String>,
}

async fn list_scripts(State(st): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let list: Vec<ScriptInfo> = plugin_mgr::list_plugins(&st.config.global.plugins_dir)
        .unwrap_or_default()
        .into_iter()
        .map(|p| ScriptInfo {
            name: p.name,
            title: p.title,
            cron: p.cron,
            fields: p.fields,
            url: p.url,
            guide: p.guide,
            snippet: p.snippet,
        })
        .collect();
    Json(list).into_response()
}

fn sanitize_script_name(name: &str) -> Option<String> {
    let decoded = urlencoding::decode(name)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| name.to_string());
    let trimmed = decoded.trim().trim_end_matches(".js");
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.starts_with('/')
    {
        return None;
    }
    Some(format!("{trimmed}.js"))
}

async fn read_script(
    State(st): State<WebState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let Some(filename) = sanitize_script_name(&name) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "非法文件名" }))).into_response();
    };
    let Ok(path) = plugin_mgr::script_path(&st.config.global.plugins_dir, &filename) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match std::fs::read_to_string(&path) {
        Ok(content) => Json(json!({ "name": name, "content": content })).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, Json(json!({ "error": "脚本不存在" }))).into_response(),
    }
}

#[derive(Deserialize)]
struct SaveScriptPayload {
    name: String,
    content: String,
    #[serde(default)]
    approvals: Vec<String>,
}

async fn save_script(
    State(st): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<SaveScriptPayload>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    if st.config.global.lock_plugins || st.config.global.plugin_env.is_some() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error":"本机已锁定插件，请由部署管理员维护脚本"})),
        )
            .into_response();
    }
    let Some(filename) = sanitize_script_name(&body.name) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "非法文件名" })),
        )
            .into_response();
    };
    let review = match ScriptReview::new(filename.clone(), &body.content) {
        Ok(review) => review,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": err.to_string()})),
            )
                .into_response()
        }
    };
    if let Some(response) = pending_script_review([&review], &body.approvals) {
        return response;
    }
    let _sync_guard = SUBSCRIPTION_SYNC_LOCK.lock().await;
    if let Err(err) = st.db.clear_subscription_script_grant(&filename) {
        tracing::warn!(%err, "无法更新脚本授权来源");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    match plugin_mgr::write_script(&st.config.global.plugins_dir, &filename, &body.content) {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_script(
    State(st): State<WebState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    if st.config.global.lock_plugins || st.config.global.plugin_env.is_some() {
        return (StatusCode::FORBIDDEN, Json(json!({"error":"本机已锁定插件，请由部署管理员维护脚本"}))).into_response();
    }
    let Some(filename) = sanitize_script_name(&name) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "非法文件名" }))).into_response();
    };
    let _sync_guard = SUBSCRIPTION_SYNC_LOCK.lock().await;
    let Ok(path) = plugin_mgr::script_path(&st.config.global.plugins_dir, &filename) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if let Err(err) = st.db.clear_subscription_script_grant(&filename) {
        tracing::warn!(%err, "无法更新脚本授权来源");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let _ = std::fs::remove_file(path);
    Json(json!({ "ok": true })).into_response()
}

async fn list_logs(
    State(st): State<WebState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let task_name = q.get("task").map(|s| s.as_str()).filter(|s| !s.is_empty());
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    Json(st.db.list_logs(task_name, limit).unwrap_or_default()).into_response()
}

async fn get_notify(State(st): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let settings = json!(st.db.get_notify_config(&st.config.notify));
    let channels: std::collections::BTreeMap<_, _> = settings.as_object().into_iter()
        .flatten().filter_map(|(key, value)| {
            value.get("enabled")?.as_bool().map(|flag| (key, flag))
        }).collect();
    Json(json!({"channels":channels})).into_response()
}

async fn save_notify(
    State(st): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let Some(patch) = body.as_object() else { return StatusCode::BAD_REQUEST.into_response() };
    let mut settings = json!(st.db.get_notify_config(&st.config.notify));
    // Replace complete channels only. Never send an existing secret to a new URL.
    for (name, channel) in patch {
        let Some(current) = settings.get_mut(name) else { return StatusCode::BAD_REQUEST.into_response() };
        *current = channel.clone();
    }
    let Ok(updated) = serde_json::from_value::<NotifyConfig>(settings) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"请完整填写要替换的通知渠道"}))).into_response();
    };
    if st.db.set_setting("notify", &json!(updated).to_string()).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    Json(json!({ "ok": true })).into_response()
}

async fn test_notify(State(st): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let cfg = st.db.get_notify_config(&st.config.notify);
    Notifier::new(cfg)
        .send("司辰面板 · 测试通知", "如果你看到这条消息，说明通知渠道配置成功！")
        .await;
    Json(json!({ "ok": true })).into_response()
}

fn get_gh_proxy_prefix(db: &Database) -> String {
    db.get_setting("github_proxy")
        .ok()
        .flatten()
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn apply_gh_proxy(proxy: &str, url: &str) -> String {
    let p = proxy.trim();
    if p.is_empty() {
        return url.to_string();
    }
    let prefix = if p.ends_with('/') {
        p.to_string()
    } else {
        format!("{p}/")
    };
    format!("{prefix}{url}")
}

fn current_target_triple() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "aarch64") => "aarch64-unknown-linux-musl",
        ("linux", "arm") => "armv7-unknown-linux-musleabihf",
        ("linux", "x86_64") => "x86_64-unknown-linux-musl",
        ("windows", "x86_64") => "x86_64-pc-windows-gnu",
        _ => "x86_64-unknown-linux-musl",
    }
}

#[derive(Deserialize)]
struct ProxyPayload {
    proxy: String,
}

async fn get_github_proxy(State(st): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    Json(json!({ "proxy": get_gh_proxy_prefix(&st.db) })).into_response()
}

async fn save_github_proxy(
    State(st): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<ProxyPayload>,
) -> impl IntoResponse {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    let _ = st.db.set_setting("github_proxy", body.proxy.trim());
    Json(json!({ "ok": true, "proxy": body.proxy.trim() })).into_response()
}

const UPDATE_REQUEST: &str = "/opt/checkin-hub-rs/.upgrade/inbox/request";
static UPDATE_REQUEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum UpdateStatus {
    Disabled,
    Idle,
    Pending,
    Running,
    Success,
    Failed,
    Rollback,
}

impl UpdateStatus {
    fn parse(status: &str) -> Option<Self> {
        match status {
            "idle" => Some(Self::Idle),
            "pending" => Some(Self::Pending),
            "running" => Some(Self::Running),
            "success" => Some(Self::Success),
            "failed" => Some(Self::Failed),
            "rollback" => Some(Self::Rollback),
            _ => None,
        }
    }

    fn enabled(self) -> bool {
        self != Self::Disabled
    }

    fn response(self, code: StatusCode) -> Response {
        (
            code,
            Json(json!({
                "enabled": self.enabled(),
                "status": self,
                "current": env!("CARGO_PKG_VERSION"),
            })),
        )
            .into_response()
    }
}

#[cfg(target_os = "linux")]
fn installed_update_status() -> UpdateStatus {
    use std::fs::{self, OpenOptions};
    use std::io::{ErrorKind, Read};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;

    if !crate::updater::supervisor::supervised() {
        return UpdateStatus::Disabled;
    }
    if let Some(work) = crate::updater::supervisor::personal_dir() {
        if work.join("request").is_dir() {
            return UpdateStatus::Pending;
        }
        return fs::read_to_string(work.join("status"))
            .ok()
            .and_then(|s| UpdateStatus::parse(s.trim()))
            .unwrap_or(UpdateStatus::Disabled);
    }
    let root_owned_file = |path: &Path, mode| {
        fs::symlink_metadata(path).is_ok_and(|meta| {
            meta.is_file() && (meta.uid(), meta.gid()) == (0, 0) && meta.mode() & 0o7777 == mode
        })
    };
    let probe = || -> Option<UpdateStatus> {
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        let exe = std::env::current_exe().ok()?;
        let root = Path::new("/opt/checkin-hub-rs");
        let bin_dir = root.join("bin");
        let panel_bin = crate::updater::managed_program();
        if uid == 0 || gid == 0 || exe != panel_bin {
            return None;
        }

        let upgrade_dir = root.join(".upgrade");
        for dir in [Path::new("/opt"), &root, &upgrade_dir] {
            let meta = fs::symlink_metadata(dir).ok()?;
            if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                return None;
            }
        }

        let inbox = fs::symlink_metadata(upgrade_dir.join("inbox")).ok()?;
        if !inbox.is_dir() || inbox.uid() != uid {
            return None;
        }
        let bin = fs::symlink_metadata(&bin_dir).ok()?;
        if !bin.is_dir()
            || (bin.uid(), bin.gid()) != (0, 0)
            || bin.mode() & 0o7777 != 0o755
            || inbox.gid() != gid
            || inbox.mode() & 0o7777 != 0o700
            || !root_owned_file(&panel_bin, 0o755)
            || !root_owned_file(&bin_dir.join("version"), 0o644)
        {
            return None;
        }

        let status_path = bin_dir.join("status");
        if !root_owned_file(&status_path, 0o644) {
            return None;
        }
        let status_file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(status_path)
            .ok()?;
        let meta = status_file.metadata().ok()?;
        if !meta.is_file() || (meta.uid(), meta.gid()) != (0, 0) || meta.mode() & 0o7777 != 0o644 {
            return None;
        }
        let mut value = String::new();
        status_file.take(33).read_to_string(&mut value).ok()?;
        if value.len() > 32 {
            return None;
        }
        let status = UpdateStatus::parse(value.trim())?;
        if status == UpdateStatus::Running {
            return Some(status);
        }
        match fs::symlink_metadata(UPDATE_REQUEST) {
            Ok(request) if request.is_dir() && request.uid() == uid => Some(UpdateStatus::Pending),
            Err(err) if err.kind() == ErrorKind::NotFound => Some(status),
            _ => None,
        }
    };
    probe().unwrap_or(UpdateStatus::Disabled)
}

#[cfg(not(target_os = "linux"))]
fn installed_update_status() -> UpdateStatus {
    UpdateStatus::Disabled
}

async fn get_update_status(State(st): State<WebState>, headers: HeaderMap) -> Response {
    if let Err(err) = verify_auth(&st.db, &headers) {
        return err.into_response();
    }
    installed_update_status().response(StatusCode::OK)
}

#[derive(Deserialize, Serialize)]
pub(crate) struct UpdatePolicy {
    enabled: bool,
    pub(crate) mode: String,
    pub(crate) keep: u32,
}

impl Default for UpdatePolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: "count".into(),
            keep: 3,
        }
    }
}

impl UpdatePolicy {
    fn valid(&self) -> bool {
        match self.mode.as_str() {
            "count" => (1..=30).contains(&self.keep),
            "days" => (1..=365).contains(&self.keep),
            _ => false,
        }
    }
}

pub(crate) fn load_update_policy(db: &Database) -> anyhow::Result<UpdatePolicy> {
    let Some(value) = db.get_setting("update_policy")? else {
        return Ok(UpdatePolicy::default());
    };
    let policy: UpdatePolicy = serde_json::from_str(&value)?;
    anyhow::ensure!(policy.valid(), "invalid persisted update policy");
    Ok(policy)
}

fn update_error(code: StatusCode, message: &str) -> Response {
    (code, Json(json!({"error": message}))).into_response()
}

async fn get_update_policy(State(st): State<WebState>, headers: HeaderMap) -> Response {
    if let Err(err) = verify_auth(&st.db, &headers) {
        return err.into_response();
    }
    match load_update_policy(&st.db) {
        Ok(policy) => Json(policy).into_response(),
        Err(_) => update_error(StatusCode::INTERNAL_SERVER_ERROR, "无法读取更新策略"),
    }
}

async fn save_update_policy(
    State(st): State<WebState>,
    headers: HeaderMap,
    Json(policy): Json<UpdatePolicy>,
) -> Response {
    if let Err(err) = verify_auth(&st.db, &headers) {
        return err.into_response();
    }
    if !policy.valid() {
        return update_error(StatusCode::BAD_REQUEST, "备份保留设置无效");
    }
    let _guard = UPDATE_REQUEST_LOCK.lock().await;
    match serde_json::to_string(&policy)
        .map_err(anyhow::Error::from)
        .and_then(|value| st.db.set_setting("update_policy", &value))
    {
        Ok(()) => Json(policy).into_response(),
        Err(_) => update_error(StatusCode::INTERNAL_SERVER_ERROR, "无法保存更新策略"),
    }
}

#[derive(Deserialize)]
struct UpdateConfirmation {
    version: String,
    confirmed: bool,
}

#[cfg(target_os = "linux")]
fn publish_update(version: &str) -> anyhow::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let request = crate::updater::supervisor::personal_dir()
        .map(|dir| dir.join("request"))
        .unwrap_or_else(|| std::path::PathBuf::from(UPDATE_REQUEST));
    let approved = request.with_file_name("approved-version");
    let temporary = request.with_file_name(format!(".approved-{}", random_hex(16)));
    let result = (|| -> anyhow::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(version.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temporary, &approved)?;
        if let Err(error) = std::fs::create_dir(request) {
            let _ = std::fs::remove_file(&approved);
            return Err(error.into());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

#[cfg(not(target_os = "linux"))]
fn publish_update(_: &str) -> anyhow::Result<()> {
    anyhow::bail!("online updates require a managed Linux installation")
}

// Call with UPDATE_REQUEST_LOCK held throughout backup and request publication.
async fn backup_and_queue(st: &WebState, policy: UpdatePolicy, latest: &str) -> anyhow::Result<()> {
    let approved = latest.strip_prefix('v').unwrap_or(latest).to_owned();
    anyhow::ensure!(
        release_version(&approved).is_some(),
        "invalid approved version"
    );
    let config = st.config_path.clone();
    let data = st.config.global.data_dir.clone();
    let plugins = st.config.global.plugins_dir.clone();
    tokio::task::spawn_blocking(move || {
        crate::backup::create(&config, &data, &plugins, &policy.mode, policy.keep)?;
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    for task in st
        .db
        .list_tasks()?
        .into_iter()
        .filter(|t| t.enabled && t.task_type == "backup")
    {
        if crate::cloud_backup::plan(&task.args)?.before_update {
            let result =
                crate::cloud_backup::run(&task, &st.config_path, &st.config, &st.db, None).await;
            let msg = match &result {
                Ok(s) => s.clone(),
                Err(e) => e.to_string(),
            };
            st.db.record_run(
                Some(task.id),
                &task.name,
                result.is_ok(),
                0,
                "升级前附加备份",
                &msg,
            )?;
            result?;
        }
    }
    publish_update(&approved)?;
    Ok(())
}

async fn request_update(
    State(st): State<WebState>,
    headers: HeaderMap,
    Json(request): Json<UpdateConfirmation>,
) -> Response {
    if let Err(err) = verify_auth(&st.db, &headers) {
        return err.into_response();
    }
    if !request.confirmed || release_version(&request.version).is_none() {
        return update_error(StatusCode::BAD_REQUEST, "请确认检查结果中的升级版本");
    }
    // Keep the shared lock held even if the HTTP connection drops during backup.
    tokio::spawn(async move {
        let _guard = UPDATE_REQUEST_LOCK.lock().await;
        let status = installed_update_status();
        match status {
            UpdateStatus::Disabled => return status.response(StatusCode::FORBIDDEN),
            UpdateStatus::Pending | UpdateStatus::Running => {
                return status.response(StatusCode::CONFLICT)
            }
            _ => (),
        }
        let release = match latest_release().await {
            Ok(release) => release,
            Err(err) => return update_error(StatusCode::BAD_GATEWAY, &err.to_string()),
        };
        if release.latest != request.version || !release.online_eligible {
            return update_error(
                StatusCode::CONFLICT,
                "发布版本已变化或不可在线升级，请重新检查",
            );
        }
        let queued = async {
            let policy = load_update_policy(&st.db)?;
            // Preserve the same-version suppression if this manual update rolls back.
            st.db
                .set_setting(&format!("update_attempted:{}", release.latest), "1")?;
            backup_and_queue(&st, policy, &release.latest).await
        }
        .await;
        match queued {
            Ok(()) => UpdateStatus::Pending.response(StatusCode::ACCEPTED),
            Err(err) => {
                tracing::warn!(%err, "无法备份或提交在线升级请求");
                update_error(StatusCode::INTERNAL_SERVER_ERROR, "备份或提交升级请求失败")
            }
        }
    })
    .await
    .unwrap_or_else(|_| update_error(StatusCode::INTERNAL_SERVER_ERROR, "升级请求未完成"))
}

pub(crate) fn release_version(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.strip_prefix('v').unwrap_or(version).split('.');
    let mut number = || {
        let part = parts.next()?;
        if (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        part.parse().ok()
    };
    let version = [number()?, number()?, number()?];
    parts.next().is_none().then_some(version)
}

fn release_is_newer(current: &str, latest: &str) -> bool {
    release_version(current)
        .zip(release_version(latest))
        .is_some_and(|(current, latest)| latest > current)
}

fn release_is_eligible(
    current: &str,
    latest: &str,
    target: &str,
    assets: &serde_json::Value,
) -> bool {
    let eligible_patch = release_version(current)
        .zip(release_version(latest))
        .is_some_and(|(current, latest)| latest[..2] == current[..2] && latest[2] > current[2]);
    eligible_patch && signed_release_assets(target, assets)
}

fn signed_release_assets(target: &str, assets: &serde_json::Value) -> bool {
    let asset_name = format!("sichen-{target}.tar.gz");
    let signature_name = format!("{asset_name}.sig");
    let has_https_download = |asset: &serde_json::Value| {
        asset["browser_download_url"].as_str().is_some_and(|url| {
            reqwest::Url::parse(url)
                .is_ok_and(|url| url.scheme() == "https" && url.host_str().is_some())
        })
    };
    let Some(assets) = assets.as_array() else {
        return false;
    };
    let exact_asset = |name: &str| {
        let mut matching = assets
            .iter()
            .filter(|asset| asset["name"].as_str() == Some(name));
        let asset = matching.next()?;
        (matching.next().is_none() && has_https_download(asset)).then_some(asset)
    };
    exact_asset(&signature_name).is_some()
        && exact_asset(&asset_name).is_some_and(|asset| {
            asset["digest"]
                .as_str()
                .and_then(|value| value.strip_prefix("sha256:"))
                .is_some_and(|digest| {
                    digest.len() == 64
                        && digest
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                })
        })
}

#[derive(Serialize)]
struct ReleaseCheck {
    current: &'static str,
    latest: String,
    has_update: bool,
    online_eligible: bool,
    auto_eligible: bool,
    #[serde(skip)]
    signed_assets: bool,
    review_reason: String,
    target: &'static str,
    asset_url: Option<String>,
    notes: String,
}

async fn latest_release() -> anyhow::Result<ReleaseCheck> {
    let current = env!("CARGO_PKG_VERSION");
    let target = current_target_triple();
    let client = reqwest::Client::builder()
        .user_agent("sichen")
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(20))
        .build()?;

    let url = format!("{}/latest", crate::release_source::RELEASES);
    let mut response = client.get(url).send().await?.error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(chunk.len() <= 1024 * 1024 - body.len(), "发布信息过大");
        body.extend_from_slice(&chunk);
    }
    let v: serde_json::Value = serde_json::from_slice(&body)?;
    let latest = v["tag_name"].as_str().unwrap_or("");
    anyhow::ensure!(
        latest.starts_with('v') && release_version(latest).is_some(),
        "发布版本无效"
    );
    anyhow::ensure!(
        v["draft"].as_bool() == Some(false) && v["prerelease"].as_bool() == Some(false),
        "发布版本不稳定"
    );
    anyhow::ensure!(
        crate::release_source::repository(v["html_url"].as_str().unwrap_or(""), latest).is_some(),
        "发布仓库与预期不符"
    );
    let has_update = release_is_newer(current, latest);
    let online_eligible = installed_update_status().enabled()
        && matches!(std::env::consts::ARCH, "aarch64" | "arm" | "x86_64")
        && release_is_eligible(current, latest, target, &v["assets"]);
    let notes = v["body"].as_str().unwrap_or("");
    let review_reason = if has_update {
        crate::update_policy::review_reason(current, latest, notes)
            .or_else(|| (!online_eligible).then_some("缺少当前平台的签名资产或未启用在线升级"))
    } else {
        None
    };
    let asset_url = v["assets"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|a| a["name"].as_str().is_some_and(|name| name.contains(target)))
        })
        .and_then(|a| a["browser_download_url"].as_str())
        .map(str::to_owned);

    Ok(ReleaseCheck {
        current,
        latest: latest.to_owned(),
        has_update,
        online_eligible,
        auto_eligible: has_update && online_eligible && review_reason.is_none(),
        signed_assets: signed_release_assets(target, &v["assets"]),
        review_reason: review_reason.unwrap_or("").to_owned(),
        target,
        asset_url,
        notes: notes.to_owned(),
    })
}

#[derive(Debug, PartialEq, Eq)]
enum AutoUpdateDecision {
    Wait,
    Review,
    Queue,
}

fn auto_update_decision(release: &ReleaseCheck) -> AutoUpdateDecision {
    if !release.has_update {
        return AutoUpdateDecision::Wait;
    }
    if release.auto_eligible {
        return AutoUpdateDecision::Queue;
    }
    if release.signed_assets
        || crate::update_policy::immediate_review_reason(
            release.current,
            &release.latest,
            &release.notes,
        )
        .is_some()
    {
        return AutoUpdateDecision::Review;
    }
    AutoUpdateDecision::Wait
}

fn apply_update_history(db: &Database, release: &mut ReleaseCheck) -> anyhow::Result<()> {
    if !release.auto_eligible {
        return Ok(());
    }
    let latest = &release.latest;
    if db
        .get_setting(&format!("update_attempted:{latest}"))?
        .is_some()
    {
        release.auto_eligible = false;
        release.review_reason = "此版本已有升级尝试，需要管理员确认后重试".into();
    } else if db
        .get_setting(&format!("update_notice:{latest}:review"))?
        .is_some()
    {
        release.auto_eligible = false;
        release.review_reason = "此版本已标记为需要管理员确认".into();
    }
    Ok(())
}

async fn check_update(State(st): State<WebState>, headers: HeaderMap) -> Response {
    if let Err(e) = verify_auth(&st.db, &headers) {
        return e.into_response();
    }
    match latest_release().await {
        Ok(mut release) => {
            if apply_update_history(&st.db, &mut release).is_err() {
                return update_error(StatusCode::INTERNAL_SERVER_ERROR, "无法读取升级记录");
            }
            Json(release).into_response()
        }
        Err(err) => update_error(StatusCode::BAD_GATEWAY, &format!("检查更新失败：{err}")),
    }
}

async fn notify_update_once(
    st: &WebState,
    version: &str,
    kind: &str,
    message: &str,
) -> anyhow::Result<()> {
    let key = format!("update_notice:{version}:{kind}");
    if st.db.get_setting(&key)?.is_none() {
        st.db.set_setting(&key, "1")?;
        let config = st.db.get_notify_config(&st.config.notify);
        Notifier::new(config)
            .send("司辰面板升级", message)
            .await;
    }
    Ok(())
}

async fn automatic_update_tick(st: &WebState) -> anyhow::Result<()> {
    let _guard = UPDATE_REQUEST_LOCK.lock().await;
    let policy = load_update_policy(&st.db)?;
    if !policy.enabled {
        return Ok(());
    }
    let status = installed_update_status();
    if matches!(
        status,
        UpdateStatus::Disabled | UpdateStatus::Pending | UpdateStatus::Running
    ) {
        return Ok(());
    }
    if let Some(queued) = st
        .db
        .get_setting("update_queued")?
        .filter(|value| !value.is_empty())
    {
        if matches!(status, UpdateStatus::Failed | UpdateStatus::Rollback) {
            notify_update_once(
                st,
                &queued,
                "install",
                &format!("{queued} 安装失败或已回滚，请在面板检查升级状态。"),
            )
            .await?;
        }
        st.db.set_setting("update_queued", "")?;
    }

    let release = latest_release().await?;
    let version = &release.latest;
    match auto_update_decision(&release) {
        AutoUpdateDecision::Wait => return Ok(()),
        AutoUpdateDecision::Review => {
            return notify_update_once(
                st,
                version,
                "review",
                &format!("{version} 需要管理员确认：{}", release.review_reason),
            )
            .await;
        }
        AutoUpdateDecision::Queue => (),
    }
    let attempt = format!("update_attempted:{version}");
    if st.db.get_setting(&attempt)?.is_some()
        || st
            .db
            .get_setting(&format!("update_notice:{version}:review"))?
            .is_some()
    {
        return Ok(());
    }
    st.db.set_setting(&attempt, "1")?;
    st.db.set_setting("update_queued", version)?;
    if let Err(err) = backup_and_queue(st, policy, version).await {
        tracing::warn!(%err, %version, "自动升级备份或提交请求失败");
        st.db.set_setting("update_queued", "")?;
        notify_update_once(
            st,
            version,
            "backup",
            &format!("{version} 备份或提交请求失败，请在面板检查。"),
        )
        .await?;
    }
    Ok(())
}

pub async fn check_automatic_updates(st: WebState) {
    use std::time::Duration;
    tokio::time::sleep(Duration::from_secs(60)).await;
    loop {
        // As with manual requests, a cancelled supervisor cannot release the
        // lock while the in-flight backup task is still writing.
        let state = st.clone();
        match tokio::spawn(async move { automatic_update_tick(&state).await }).await {
            Ok(Err(err)) => tracing::warn!(%err, "自动检查升级失败"),
            Err(err) => tracing::warn!(%err, "自动升级任务异常退出"),
            Ok(Ok(())) => (),
        }
        tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_rename_preserves_source_identity() {
        for repo in OFFICIAL_PLUGINS {
            assert_eq!(plugin_api("samprojects", repo), "https://api.github.com/repositories/1501486407");
            for current in OFFICIAL_PLUGINS {
                let url = format!("https://github.com/SamProjects/{current}/commit/abc");
                assert_eq!(plugin_download_repo("SamProjects", repo, &url, "abc").unwrap(), current);
                assert!(plugin_download_repo("SamProjects", repo, &url, "def").is_err());
            }
            assert_eq!(plugin_api("other", repo), format!("https://api.github.com/repos/other/{repo}"));
        }
    }

    #[test]
    fn waits_for_assets_only_on_an_adjacent_patch_without_explicit_risk() {
        let mut release = ReleaseCheck {
            current: "0.3.9",
            latest: "v0.3.10".into(),
            has_update: true,
            online_eligible: false,
            auto_eligible: false,
            signed_assets: false,
            review_reason: String::new(),
            target: "x86_64-unknown-linux-musl",
            asset_url: None,
            notes: "Regular fixes".into(),
        };
        assert_eq!(auto_update_decision(&release), AutoUpdateDecision::Wait);
        release.notes = "Requires manual migration".into();
        assert_eq!(auto_update_decision(&release), AutoUpdateDecision::Review);
        release.notes.clear();
        for latest in ["v0.3.11", "v0.4.0"] {
            release.latest = latest.into();
            assert_eq!(auto_update_decision(&release), AutoUpdateDecision::Review);
        }
        release.latest = "v0.3.10".into();
        release.signed_assets = true;
        assert_eq!(auto_update_decision(&release), AutoUpdateDecision::Review);
        release.auto_eligible = true;
        assert_eq!(auto_update_decision(&release), AutoUpdateDecision::Queue);
    }

    #[test]
    fn login_lock_expires_without_extension_and_resets_failed_attempts() {
        use std::time::Duration;

        let legacy = r#"{"success":false,"failure":true,"threshold":7}"#;
        let previous: LoginAlertSettings = serde_json::from_str(legacy).unwrap();
        assert!(!previous.lock_enabled);
        assert_eq!((previous.lock_threshold, previous.lock_minutes), (5, 15));
        let update: LoginAlertUpdate = serde_json::from_str(legacy).unwrap();
        assert!(update.lock_enabled.is_none());

        let settings = LoginAlertSettings {
            lock_enabled: true,
            lock_threshold: 2,
            lock_minutes: 15,
            ..Default::default()
        };
        assert!(!LoginAlertSettings { lock_minutes: 1441, ..settings }.valid());
        assert!(!LoginAlertSettings { lock_threshold: 0, ..settings }.valid());
        let alerts = LoginAlerts::new();
        let ip = "192.0.2.1".parse().unwrap();
        let other = "192.0.2.2".parse().unwrap();
        let now = Instant::now();
        assert!(!alerts.should_notify(settings, ip, false, now));
        assert_eq!(alerts.retry_after(ip, now), None);
        assert!(!alerts.should_notify(settings, ip, true, now));
        assert!(!alerts.should_notify(settings, ip, false, now));
        assert_eq!(alerts.retry_after(ip, now), None);
        assert!(!alerts.should_notify(settings, ip, false, now));
        assert_eq!(alerts.retry_after(ip, now), Some(900));
        assert_eq!(alerts.retry_after(other, now), None);
        let later = now + Duration::from_millis(600_500);
        assert!(!alerts.should_notify(settings, ip, false, later));
        assert_eq!(alerts.retry_after(ip, later), Some(300));
        let expired = now + Duration::from_secs(900);
        assert_eq!(alerts.retry_after(ip, expired), None);
        assert!(!alerts.should_notify(settings, ip, false, expired));
        assert_eq!(alerts.retry_after(ip, expired), None);
    }

    #[test]
    fn login_alerts_count_consecutive_failures_per_peer() {
        let settings = LoginAlertSettings { success: true, failure: true, threshold: 2, ..Default::default() };
        assert!(!LoginAlertSettings::default().success);
        assert!(!LoginAlertSettings::default().failure);
        assert_eq!(LoginAlertSettings::default().threshold, 5);
        assert!(!LoginAlertSettings { threshold: 101, ..settings }.valid());

        let alerts = LoginAlerts::new();
        let ip = "192.0.2.1".parse().unwrap();
        let other = "192.0.2.2".parse().unwrap();
        let now = Instant::now();
        assert!(!alerts.should_notify(settings, ip, false, now));
        assert!(!alerts.should_notify(settings, other, false, now));
        assert!(alerts.should_notify(settings, ip, false, now));
        assert!(!alerts.should_notify(settings, ip, false, now));
        assert!(alerts.should_notify(settings, ip, true, now));
        assert!(!alerts.should_notify(settings, ip, false, now));
        assert!(alerts.should_notify(settings, ip, false, now));
        let later = now + LOGIN_FAILURE_WINDOW;
        assert!(!alerts.should_notify(settings, other, false, later));
        assert!(alerts.should_notify(settings, other, false, later));
    }

    #[test]
    fn login_alert_tracker_caps_unique_sources_and_expires_old_entries() {
        let settings = LoginAlertSettings { failure: true, threshold: 1, ..Default::default() };
        let alerts = LoginAlerts::new();
        let now = Instant::now();
        for i in 0..MAX_FAILURE_IPS {
            let ip = IpAddr::V4(std::net::Ipv4Addr::from(i as u32));
            assert!(alerts.should_notify(settings, ip, false, now));
        }
        let new_ip = "192.0.2.1".parse().unwrap();
        assert!(!alerts.should_notify(settings, new_ip, false, now));
        assert_eq!(alerts.failures.lock().unwrap().len(), MAX_FAILURE_IPS);
        assert!(alerts.should_notify(settings, new_ip, false, now + LOGIN_FAILURE_WINDOW));
        assert_eq!(alerts.failures.lock().unwrap().len(), 1);
    }

    #[test]
    fn previews_regular_and_retry_crons_in_the_service_timezone() {
        use chrono::TimeZone;

        let now = chrono_tz::Asia::Shanghai
            .with_ymd_and_hms(2026, 1, 1, 8, 0, 0)
            .unwrap();
        let preview = |cron: &str, retry| {
            cron_preview_times(
                &CronPreviewPayload {
                    cron: cron.to_owned(),
                    retry,
                },
                now,
            )
        };

        for retry in [false, true] {
            let times = preview("* * * * *", retry).unwrap();
            assert_eq!(times.len(), 10);
            assert_eq!(times[0], "2026-01-01T08:01:00+08:00");
            let times = preview("*/5 * * * * *", retry).unwrap();
            assert_eq!(times.len(), 10);
            assert_eq!(times[0], "2026-01-01T08:00:05+08:00");
        }

        let yearly = "0 0 9 1 1 * 2026";
        assert_eq!(
            preview(yearly, false).unwrap(),
            ["2026-01-01T09:00:00+08:00"]
        );
        assert!(preview(yearly, true).is_err());
        assert!(preview("0 0 8 1 1 * 2026", false).unwrap().is_empty());
        assert!(preview("61 * * * *", false)
            .unwrap_err()
            .to_string()
            .contains("无效"));
        assert!(preview("", true).is_err());
    }

    #[test]
    fn task_retry_options_validate_and_preserve_existing_settings() {
        let payload = |extra: serde_json::Value| {
            let mut body = json!({ "name": "retry-example", "cron": "0 8 * * *" });
            body.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            serde_json::from_value::<TaskPayload>(body).unwrap()
        };
        let omitted = payload(json!({}));
        assert_eq!(task_retry_settings(&omitted, None).unwrap(), ("", 0));
        let previous = ("*/5 * * * *", 3);
        assert_eq!(
            task_retry_settings(&omitted, Some(previous)).unwrap(),
            previous
        );
        let disabled = payload(json!({ "max_retries": 0, "retry_cron": "" }));
        assert_eq!(
            task_retry_settings(&disabled, Some(previous)).unwrap(),
            ("", 0)
        );
        let seconds = payload(json!({ "max_retries": 10, "retry_cron": "  */5 * * * * *  " }));
        assert_eq!(
            task_retry_settings(&seconds, None).unwrap(),
            ("*/5 * * * * *", 10)
        );

        for invalid in [
            json!({ "max_retries": -1 }),
            json!({ "max_retries": 11, "retry_cron": "* * * * *" }),
            json!({ "max_retries": 1 }),
            json!({ "max_retries": 1, "retry_cron": "61 * * * *" }),
            json!({ "max_retries": 1, "retry_cron": "0 0 0 * * * 2026" }),
        ] {
            assert!(task_retry_settings(&payload(invalid), None).is_err());
        }
    }

    #[test]
    fn subscription_plan_checks_source_permissions_and_content() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("checkin-sync-plan-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir)?;
        let result = (|| -> anyhow::Result<()> {
            let mut config: AppConfig = toml::from_str("")?;
            config.global.plugins_dir = dir.join("plugins");
            let st = WebState {
                db: Database::open(&dir)?,
                store: KvStore::open(&dir)?,
                config: Arc::new(config),
                config_path: dir.join("config.toml"),
            };
            let source = "https://example.com/demo.js";
            let id = st.db.upsert_subscription(
                None,
                "demo",
                source,
                true,
                true,
                1,
                0,
                &[],
                Some(true),
            )?;
            let subs = st.db.list_subscriptions()?;
            let sub = &subs[0];
            let name = "demo.js";
            let content = "// @domains none\n";
            plugin_mgr::write_script(&st.config.global.plugins_dir, name, content)?;
            let mut batch = SubscriptionScripts::default();
            batch.add(name.into(), content.into(), source, None)?;

            let first = subscription_plan(&st, sub, &subs, &batch)?;
            assert_eq!(first.pending.len(), 1);
            assert!(first.unchanged.is_empty());

            plugin_mgr::write_script(
                &st.config.global.plugins_dir,
                name,
                "// @domains api.example.com\n",
            )?;
            rusqlite::Connection::open(dir.join("checkin.db"))?.execute(
                "INSERT INTO subscription_legacy_grants(id, url) VALUES (?1, ?2)",
                rusqlite::params![id, source],
            )?;
            let legacy = subscription_plan(&st, sub, &subs, &batch)?;
            assert!(legacy.pending.is_empty());
            assert!(legacy.unchanged.is_empty());
            plugin_mgr::write_script(&st.config.global.plugins_dir, name, content)?;

            st.db.save_subscription_script_grants(
                id,
                source,
                &[(name.into(), source.into(), vec![])],
            )?;
            let unchanged = subscription_plan(&st, sub, &subs, &batch)?;
            assert!(unchanged.pending.is_empty());
            assert!(unchanged.unchanged.contains_key(name));

            let mut changed_batch = SubscriptionScripts::default();
            changed_batch.add(name.into(), format!("{content}// updated\n"), source, None)?;
            let changed = subscription_plan(&st, sub, &subs, &changed_batch)?;
            assert!(changed.pending.is_empty());
            assert!(changed.unchanged.is_empty());

            let allowed = "// @domains api.example.com, cdn.example.com\n";
            plugin_mgr::write_script(&st.config.global.plugins_dir, name, allowed)?;
            st.db.save_subscription_script_grants(
                id,
                source,
                &[(
                    name.into(),
                    source.into(),
                    vec!["CDN.EXAMPLE.COM".into(), "api.example.com".into()],
                )],
            )?;
            let plan = |declaration: &str, script_source: &str| -> anyhow::Result<usize> {
                let mut batch = SubscriptionScripts::default();
                batch.add(
                    name.into(),
                    format!("// @domains {declaration}\n"),
                    script_source,
                    None,
                )?;
                Ok(subscription_plan(&st, sub, &subs, &batch)?.pending.len())
            };
            assert_eq!(plan("API.EXAMPLE.COM", source)?, 0);
            assert_eq!(plan("none", source)?, 0);
            assert_eq!(plan("*.example.com", source)?, 1);
            assert_eq!(plan("cdn.example.com, new.example.com", source)?, 1);
            assert_eq!(plan("none", "https://other.example/demo.js")?, 1);

            plugin_mgr::write_script(&st.config.global.plugins_dir, name, content)?;
            // A local edit without the matching persisted grant cannot approve a sync.
            assert_eq!(plan("none", source)?, 1);
            st.db.save_subscription_script_grants(
                id,
                source,
                &[(name.into(), source.into(), vec![])],
            )?;
            assert_eq!(plan("api.example.com", source)?, 1);
            Ok(())
        })();
        std::fs::remove_dir_all(dir)?;
        result
    }

    #[test]
    fn checks_release_versions_and_exact_online_asset() {
        assert!(release_is_newer("0.3.9", "v0.3.10"));
        assert!(!release_is_newer("0.3.10", "v0.3.9"));
        assert!(!release_is_newer("0.3.9", "v0.3.9"));
        assert!(!release_is_newer("0.3.9", "v0.3.10-rc.1"));
        let target = "aarch64-unknown-linux-musl";
        let assets = json!([{
            "name": format!("sichen-{target}.tar.gz"),
            "digest": format!("sha256:{}", "a".repeat(64)),
            "browser_download_url": "https://github.com/example/releases/download/v0.3.10/sample.tar.gz",
        }, {
            "name": format!("sichen-{target}.tar.gz.sig"),
            "browser_download_url": "https://github.com/example/releases/download/v0.3.10/sample.tar.gz.sig",
        }]);
        assert!(release_is_eligible("0.3.9", "v0.3.10", target, &assets));
        assert!(!release_is_eligible("0.3.9", "v0.4.10", target, &assets));
        assert!(!release_is_eligible(
            "0.3.9",
            "v0.3.10",
            "armv7-unknown-linux-musleabihf",
            &assets
        ));

        let unsigned = json!([assets[0]]);
        assert!(!release_is_eligible("0.3.9", "v0.3.10", target, &unsigned));
        let mut wrong_signature = assets.clone();
        wrong_signature[1]["name"] = json!("sichen-x86_64-unknown-linux-musl.tar.gz.sig");
        assert!(!release_is_eligible("0.3.9", "v0.3.10", target, &wrong_signature));

        let mut bad = assets;
        bad[0]["digest"] = json!("sha256:1234");
        assert!(!release_is_eligible("0.3.9", "v0.3.10", target, &bad));
    }

    #[test]
    fn approval_requires_every_exact_script_path_and_content() {
        let first = ScriptReview::new("first.js".into(), "// @domains none\n").unwrap();
        let second = ScriptReview::new("second.js".into(), "// @domains none\n").unwrap();
        let changed = ScriptReview::new("first.js".into(), "// @domains none\n// changed").unwrap();
        let approvals = [first.sha256.clone(), second.sha256.clone()];
        assert_ne!(first.sha256, second.sha256);
        assert!(pending_script_review([&first, &second], &approvals).is_none());
        assert!(pending_script_review([&first, &second], &approvals[..1]).is_some());
        assert!(pending_script_review([&changed, &second], &approvals).is_some());
        assert!(ScriptReview::new("first.js".into(), "// undeclared").is_err());
    }

    #[test]
    fn github_script_verification_uses_original_bytes() {
        let sha = "ce013625030ba8dba906f756967f9e9ca394464a";
        assert_eq!(verified_github_script(b"hello\n".to_vec(), sha).unwrap(), "hello\n");
        assert!(verified_github_script(b"hello\r\n".to_vec(), sha).is_err());
    }

    #[test]
    fn github_tree_rejects_incomplete_and_empty_selections() {
        let tree = |truncated| GitHubTree {
            sha: "ce013625030ba8dba906f756967f9e9ca394464a".to_owned(),
            truncated,
            tree: vec![GitHubTreeEntry {
                path: "plugins/demo/main.js".to_owned(),
                kind: "blob".to_owned(),
                sha: "ce013625030ba8dba906f756967f9e9ca394464a".to_owned(),
            }],
        };
        assert!(tree(true).scripts(&[]).is_err());
        assert!(tree(false).scripts(&["missing".to_owned()]).is_err());
        assert_eq!(tree(false).scripts(&["demo".to_owned()]).unwrap()[0].path, "plugins/demo/main.js");
    }

    #[tokio::test]
    async fn api_rejects_cross_origin_browser_requests() {
        use hyper::service::Service;
        use hyper_util::service::TowerToHyperService;

        let dir = std::env::temp_dir().join(format!("checkin-fetch-site-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let app = TowerToHyperService::new(build_router(WebState {
            db: Database::open(&dir).unwrap(),
            store: KvStore::open(&dir).unwrap(),
            config: Arc::new(toml::from_str("").unwrap()),
                config_path: dir.join("config.toml"),
        }));
        for (site, origin, expected) in [
            (Some("cross-site"), None, StatusCode::FORBIDDEN),
            (Some("same-site"), None, StatusCode::FORBIDDEN),
            (Some("same-origin"), Some("null"), StatusCode::FORBIDDEN),
            (None, Some("null"), StatusCode::FORBIDDEN),
            (None, None, StatusCode::OK),
            (Some("none"), None, StatusCode::OK),
            (Some("same-origin"), Some("https://proxy.example"), StatusCode::OK),
        ] {
            let mut request = Request::builder().uri("/api/auth/status");
            if let Some(site) = site {
                request = request.header("sec-fetch-site", site);
            }
            if let Some(origin) = origin {
                request = request.header(header::ORIGIN, origin);
            }
            let response = app.call(request.body(axum::body::Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(), expected, "{site:?}, {origin:?}");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
            assert_eq!(response.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
            assert!(response.headers().contains_key(header::CONTENT_SECURITY_POLICY));
        }
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn spa_fallback_uses_index_html_content_type() {
        let index = WebAssets::get("index.html").unwrap();
        for path in ["/", "/missing-spa-route", "/missing-spa-route.js"] {
            let response = static_handler(path.parse().unwrap()).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "text/html");
            let body = axum::body::to_bytes(response.into_body(), index.data.len())
                .await
                .unwrap();
            assert_eq!(body.as_ref(), index.data.as_ref());
        }
    }

    #[tokio::test]
    async fn bootstrap_and_session_lifecycle() {
        let dir = std::env::temp_dir().join(format!("checkin-auth-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let db = Database::open(&dir).unwrap();
        let mut cfg: AppConfig = toml::from_str("").unwrap();
        cfg.global.data_dir = dir.clone();
        cfg.global.plugins_dir = dir.join("plugins");
        let state = WebState {
            db: db.clone(), store: KvStore::open(&dir).unwrap(),
            config: Arc::new(cfg), config_path: dir.join("config.toml"),
        };
        let payload = || Json(AuthPayload {
            username: "管理员".to_owned(), password: random_hex(16),
        });
        let mut local = HeaderMap::new();
        local.insert(header::HOST, "127.0.0.1:5701".parse().unwrap());
        local.insert(header::ORIGIN, "http://127.0.0.1:5701".parse().unwrap());
        let denied = auth_setup(State(state.clone()), Some(Extension("192.0.2.1".parse().unwrap())), local.clone(), payload()).await.into_response();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let loopback = Some(Extension("127.0.0.1".parse().unwrap()));
        let mut cross_origin = local.clone();
        cross_origin.insert(header::ORIGIN, "http://example.com".parse().unwrap());
        let denied = auth_setup(State(state.clone()), loopback, cross_origin, payload()).await.into_response();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let ok = auth_setup(State(state.clone()), loopback, local.clone(), payload()).await.into_response();
        assert_eq!(ok.status(), StatusCode::OK);
        let repeated = auth_setup(State(state.clone()), loopback, local, payload()).await.into_response();
        assert_eq!(repeated.status(), StatusCode::BAD_REQUEST);
        let mut headers = HeaderMap::new();
        let token = issue_token(&db, "管理员");
        headers.insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        assert!(verify_auth(&db, &headers).is_ok());
        let update_status = get_update_status(State(state.clone()), headers.clone()).await;
        assert_eq!(update_status.status(), StatusCode::OK);
        let update_status = axum::body::to_bytes(update_status.into_body(), 4096)
            .await
            .unwrap();
        let update_status: serde_json::Value = serde_json::from_slice(&update_status).unwrap();
        assert_eq!(update_status["status"], "disabled");
        assert_eq!(update_status["enabled"], false);
        for (version, confirmed, expected) in [
            ("v0.3.10", false, StatusCode::BAD_REQUEST),
            ("invalid", true, StatusCode::BAD_REQUEST),
            ("v0.3.10", true, StatusCode::FORBIDDEN),
        ] {
            let response = request_update(
                State(state.clone()),
                headers.clone(),
                Json(UpdateConfirmation { version: version.into(), confirmed }),
            )
            .await;
            assert_eq!(response.status(), expected);
        }
        assert_eq!(load_update_policy(&db).unwrap().keep, 3);
        assert!(!load_update_policy(&db).unwrap().enabled);
        let invalid = save_update_policy(
            State(state.clone()), headers.clone(),
            Json(UpdatePolicy { enabled: true, mode: "count".into(), keep: 31 }),
        ).await;
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        let saved = save_update_policy(
            State(state.clone()), headers.clone(),
            Json(UpdatePolicy { enabled: true, mode: "days".into(), keep: 365 }),
        ).await;
        assert_eq!(saved.status(), StatusCode::OK);
        assert_eq!(load_update_policy(&db).unwrap().keep, 365);
        let content = "// @domains none\nexport function run() {}";
        let save = |approvals| Json(SaveScriptPayload {
            name: "reviewed.js".to_owned(),
            content: content.to_owned(),
            approvals,
        });
        let review = save_script(State(state.clone()), headers.clone(), save(vec![]))
            .await
            .into_response();
        assert_eq!(review.status(), StatusCode::OK);
        let body = axum::body::to_bytes(review.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["ok"], false);
        assert_eq!(body["review"][0]["name"], "reviewed.js");
        let path = state.config.global.plugins_dir.join("reviewed.js");
        assert!(!path.exists());
        let approval = body["review"][0]["sha256"].as_str().unwrap().to_owned();
        let saved = save_script(State(state.clone()), headers.clone(), save(vec![approval]))
            .await
            .into_response();
        assert_eq!(saved.status(), StatusCode::OK);
        assert_eq!(std::fs::read_to_string(path).unwrap(), content);
        let changed = auth_change_password(State(state), headers.clone(), payload()).await.into_response();
        assert!(changed.status().is_success());
        assert!(verify_auth(&db, &headers).is_err());
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

async fn backups(State(st): State<WebState>, headers: HeaderMap) -> Response {
    if let Err(err) = verify_auth(&st.db, &headers) {
        return err.into_response();
    }
    match crate::cloud_backup::overview(&st.db) {
        Ok(v) => Json(v).into_response(),
        Err(_) => update_error(StatusCode::INTERNAL_SERVER_ERROR, "无法读取备份设置"),
    }
}

#[derive(Deserialize)]
struct BackupChange {
    #[serde(default)]
    password: String,
    action: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    recipient: String,
    #[serde(default)]
    passphrase: String,
    #[serde(default)]
    account: crate::cloud_backup::Store,
}
async fn change_backup_store(
    State(st): State<WebState>,
    Extension(alerts): Extension<LoginAlerts>,
    peer: Option<Extension<IpAddr>>,
    headers: HeaderMap,
    Json(change): Json<BackupChange>,
) -> Response {
    let _auth = AUTH_LOCK.lock().await;
    let user = match verify_auth(&st.db, &headers) {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    let ip = peer.map(|p| p.0);
    if LoginAlertSettings::load(&st.db).lock_enabled
        && ip
            .and_then(|p| alerts.retry_after(p, Instant::now()))
            .is_some()
    {
        return update_error(StatusCode::TOO_MANY_REQUESTS, "请在登录锁定解除后重试");
    }
    let reused = matches!(change.action.as_str(), "passphrase" | "init_passphrase")
        && change.passphrase == change.password;
    if !matches!(change.action.as_str(), "add" | "edit" | "test" | "delete") {
        let hash = st
            .db
            .get_setting("auth_password_hash")
            .ok()
            .flatten()
            .unwrap_or_default();
        let valid = match hash.split(':').collect::<Vec<_>>().as_slice() {
            ["pbkdf2", salt, _] => derive_password(change.password, salt.to_string())
                .await
                .is_some_and(|h| h == hash),
            _ => false,
        };
        if !valid {
            alerts.record(&st, ip, &user, false);
            return update_error(StatusCode::FORBIDDEN, "请核对管理员密码，旧账户请重新登录");
        }
    }
    drop(_auth);
    let Ok(_lock) = crate::cloud_backup::LOCK.try_lock() else {
        return update_error(StatusCode::CONFLICT, "备份处理中，请稍后再试");
    };
    if let Err(err) = verify_auth(&st.db, &headers) {
        return err.into_response();
    }
    if reused {
        return update_error(StatusCode::BAD_REQUEST, "备份密码不能与管理员密码相同");
    }
    if change.action == "download" {
        return match crate::cloud_backup::download(&st.db, &st.config.global.data_dir, &change.id)
            .await
        {
            Ok(file) => {
                let reader = tokio_util::io::ReaderStream::new(tokio::fs::File::from_std(file));
                tracing::info!("管理员下载备份");
                (
                    [
                        (header::CONTENT_TYPE, "application/octet-stream"),
                        (header::CACHE_CONTROL, "no-store"),
                        (header::CONTENT_DISPOSITION, "attachment"),
                    ],
                    axum::body::Body::from_stream(reader),
                )
                    .into_response()
            }
            Err(_) => update_error(StatusCode::BAD_REQUEST, "无法读取备份或文件校验失败"),
        };
    }
    let result = crate::cloud_backup::change(
        &st.db,
        &change.action,
        &change.id,
        change.account,
        change.recipient,
        change.passphrase,
    )
    .await;
    match result {
        Ok(()) => {
            tracing::info!(action=%change.action,"备份存储操作完成");
            Json(json!({"ok":true})).into_response()
        }
        Err(e) => update_error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}
