use crate::config::{GlobalConfig, TaskConfig};
use super::{CheckinResult, SecurityAlert};
use crate::store::KvStore;
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use md5::{Digest as _, Md5};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{redirect::Policy, Client, ClientBuilder, Method, Url};
use rquickjs::function::Async;
use rquickjs::loader::{Resolver, ScriptLoader};
use rquickjs::{AsyncContext, AsyncRuntime, Function, Module};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, OnceCell};
use tracing::{error, info, warn};

#[derive(Debug, Deserialize)]
struct HostHttpRequest {
    method: Option<String>,
    url: String,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
    timeout_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
struct HostHttpResponse {
    status: u16,
    ok: bool,
    headers: HashMap<String, String>,
    body: String,
}

#[derive(Debug, Deserialize)]
struct JsRunOutput {
    ok: bool,
    summary: String,
    #[serde(default)]
    details: Option<String>,
    #[serde(default)]
    diagnostics: Option<String>,
}

pub fn resolve_plugin_path(plugins_dir: &Path, plugin: &str) -> Result<PathBuf> {
    let name = plugin.strip_suffix(".js").unwrap_or(plugin);
    for relative in [format!("{name}.js"), format!("{name}/index.js")] {
        let path = crate::plugin_mgr::script_path(plugins_dir, &relative)?;
        if path.is_file() {
            return Ok(path);
        }
    }
    Err(anyhow!(
        "plugin '{}' not found in {} (checked {}.js and {}/index.js)",
        plugin,
        plugins_dir.display(),
        plugin,
        plugin
    ))
}

struct PluginResolver(PathBuf);

impl Resolver for PluginResolver {
    fn resolve<'js>(&mut self, _: &rquickjs::Ctx<'js>, base: &str, name: &str) -> rquickjs::Result<String> {
        let denied = || rquickjs::Error::new_resolving(base, name);
        let module = name.strip_prefix("./").ok_or_else(denied)?;
        let parent = Path::new(base).parent().ok_or_else(denied)?;
        let rel = parent.strip_prefix(&self.0).map_err(|_| denied())?.join(module);
        let file = rel.to_str().ok_or_else(denied)?.replace('\\', "/");
        let path = crate::plugin_mgr::script_path(&self.0, &file).map_err(|_| denied())?;
        if !path.is_file() { return Err(denied()); }
        path.into_os_string().into_string().map_err(|_| denied())
    }
}

// Only static reasons are retained so denial errors cannot disclose URLs or headers.
type Denial = watch::Sender<Option<&'static str>>;

fn deny(denial: &Denial, reason: &'static str) {
    denial.send_if_modified(|first| {
        if first.is_some() {
            return false;
        }
        *first = Some(reason);
        true
    });
}

fn denied_request() -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("http", "request", "安全警报：出站请求已被阻止")
}

fn request_url(req: &HostHttpRequest, method: &Method, domains: &[String], denial: &Denial) -> rquickjs::Result<Url> {
    if denial.borrow().is_some() {
        return Err(denied_request());
    }
    let reason = if *method == Method::CONNECT {
        "禁止 CONNECT 请求"
    } else if req.headers.iter().flatten().any(|(name, _)| {
        let name = name.to_ascii_lowercase();
        matches!(name.as_str(), "host" | "connection" | "upgrade" | "forwarded")
            || name.starts_with("proxy-")
            || name.starts_with("x-forwarded-")
    }) {
        "禁止修改出站请求的目标或连接"
    } else if let Ok(url) = Url::parse(&req.url) {
        if crate::domains::allows(domains, &url) {
            return Ok(url);
        }
        "请求目的地未获授权"
    } else {
        "请求地址无效"
    };
    deny(denial, reason);
    Err(denied_request())
}

fn http_client_builder(domains: Arc<Vec<String>>, denial: Denial) -> ClientBuilder {
    let default_redirects = Policy::default();
    Client::builder()
        .no_proxy()
        .referer(false)
        .timeout(Duration::from_secs(30))
        .cookie_store(true)
        .redirect(Policy::custom(move |attempt| {
            if denial.borrow().is_some() {
                return attempt.error("出站请求已被阻止");
            }
            if !crate::domains::allows(&domains, attempt.url()) {
                deny(&denial, "重定向目的地未获授权");
                return attempt.error("重定向目的地未获授权");
            }
            default_redirects.redirect(attempt)
        }))
}

const HOST_SHIM_JS: &str = r#"
globalThis.__buildCtx = function(accountJson, envJson) {
  const account = JSON.parse(accountJson);
  const env = JSON.parse(envJson);
  globalThis.process = { env };
  async function request(opts) {
    const raw = await __host_http(JSON.stringify(opts));
    const resp = JSON.parse(raw);
    return {
      status: resp.status,
      ok: resp.ok,
      headers: resp.headers,
      text: resp.body,
      json() {
        return JSON.parse(resp.body);
      }
    };
  }
  return {
    account,
    env,
    http: {
      request,
      get(url, opts = {}) {
        return request({ ...opts, method: "GET", url });
      },
      post(url, body, opts = {}) {
        const headers = { ...(opts.headers || {}) };
        let payload = body;
        if (body !== null && body !== undefined && typeof body === "object") {
          payload = JSON.stringify(body);
          if (!Object.keys(headers).some(k => k.toLowerCase() === "content-type")) {
            headers["Content-Type"] = "application/json";
          }
        }
        return request({ ...opts, method: "POST", url, headers, body: payload == null ? null : String(payload) });
      }
    },
    crypto: {
      md5: (s) => __host_md5(String(s)),
      sha256: (s) => __host_sha256(String(s)),
      hmacSha256: (key, data) => __host_hmac_sha256(String(key), String(data)),
      base64Encode: (s) => __host_b64_encode(String(s)),
      base64Decode: (s) => __host_b64_decode(String(s)),
      urlEncode: (s) => __host_url_encode(String(s)),
      urlDecode: (s) => __host_url_decode(String(s)),
    },
    store: {
      get: (k) => {
        const v = __host_store_get(String(k));
        return v === "" ? null : v;
      },
      set: (k, v) => __host_store_set(String(k), String(v)),
      delete: (k) => __host_store_del(String(k)),
    },
    log: {
      info: (...args) => __host_log("info", args.map(String).join(" ")),
      warn: (...args) => __host_log("warn", args.map(String).join(" ")),
      error: (...args) => __host_log("error", args.map(String).join(" ")),
    },
    sleep: (ms) => __host_sleep(Number(ms) || 0),
  };
};
"#;

pub async fn run_js_task(
    task: &TaskConfig,
    global: &GlobalConfig,
    store: &KvStore,
    label: &str,
    account: &HashMap<String, serde_json::Value>,
    env_map: &HashMap<String, String>,
) -> Result<CheckinResult> {
    let plugin_name = task
        .plugin
        .as_deref()
        .ok_or_else(|| anyhow!("js task '{}' is missing 'plugin'", task.name))?;
    let plugin_path = resolve_plugin_path(&global.plugins_dir, plugin_name)?;
    let plugin_source = std::fs::read_to_string(&plugin_path)
        .with_context(|| format!("failed to read plugin: {}", plugin_path.display()))?;

    let domains = Arc::new(crate::domains::parse(&plugin_source)
        .map_err(|_| SecurityAlert("插件的出站域名声明无效"))?);
    let (denial, mut denied) = watch::channel(None);

    let plugin_dir = plugin_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    let runtime = AsyncRuntime::new()?;
    runtime.set_memory_limit(4 * 1024 * 1024).await;
    runtime.set_max_stack_size(256 * 1024).await;
    let started = std::time::Instant::now();
    let budget = Duration::from_secs(task.timeout_secs.unwrap_or(global.timeout_secs));
    let interrupt = denied.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        interrupt.borrow().is_some() || started.elapsed() >= budget
    }))).await;
    runtime.set_loader(PluginResolver(plugin_dir), ScriptLoader::default()).await;

    let ctx = AsyncContext::full(&runtime).await?;
    // A cookie jar belongs to one account and is created only on first use.
    let client_cell = Arc::new(OnceCell::<Client>::new());

    let store_ns = plugin_name.to_string();
    let task_name = task.name.clone();
    let account_json = serde_json::to_string(account)?;
    let meta = crate::plugin_mgr::parse_source(&plugin_path, plugin_name.to_owned(), &plugin_source);
    let mut scoped = std::collections::BTreeMap::new();
    for field in &meta.fields {
        if let Some(policy) = &global.plugin_env {
            if !policy.get(plugin_name).is_some_and(|fields| fields.contains(field)) {
                continue;
            }
        }
        if let Some(value) = env_map.get(field) {
            scoped.insert(field, value);
        }
    }
    scoped.extend(task.env.iter());
    let env_json = serde_json::to_string(&scoped)?;
    let module_name = plugin_path.to_string_lossy().into_owned();

    let http_denial = denial.clone();
    let execution = rquickjs::async_with!(ctx => |qctx| {
        let globals = qctx.globals();

        // HTTP binding
        let client_clone = client_cell.clone();
        globals.set(
            "__host_http",
            Function::new(
                qctx.clone(),
                Async(move |req_json: String| {
                    let client = client_clone.clone();
                    let domains = domains.clone();
                    let denial = http_denial.clone();
                    async move {
                        let req: HostHttpRequest = serde_json::from_str(&req_json)
                            .map_err(|e| rquickjs::Error::new_from_js_message("string", "HostHttpRequest", e.to_string()))?;
                        let method = Method::from_str(
                            req.method.as_deref().unwrap_or("GET").to_uppercase().as_str(),
                        )
                        .map_err(|e| rquickjs::Error::new_from_js_message("string", "Method", e.to_string()))?;

                        let url = request_url(&req, &method, &domains, &denial)?;
                        let http = client.get_or_try_init(|| async {
                            http_client_builder(domains.clone(), denial.clone()).build()
                        }).await.map_err(|e| rquickjs::Error::new_from_js_message(
                            "http", "client", e.without_url().to_string()))?;
                        if denial.borrow().is_some() {
                            return Err(denied_request());
                        }
                        let mut builder = http.request(method, url);
                        if let Some(ms) = req.timeout_ms {
                            builder = builder.timeout(Duration::from_millis(ms));
                        }
                        if let Some(hdrs) = req.headers {
                            let mut map = HeaderMap::new();
                            for (k, v) in hdrs {
                                if let (Ok(name), Ok(val)) =
                                    (HeaderName::from_str(&k), HeaderValue::from_str(&v))
                                {
                                    map.insert(name, val);
                                }
                            }
                            builder = builder.headers(map);
                        }
                        if let Some(body) = req.body {
                            builder = builder.body(body);
                        }

                        let mut resp = builder
                            .send()
                            .await
                            .map_err(|e| rquickjs::Error::new_from_js_message("http", "response", e.without_url().to_string()))?;
                        let status = resp.status().as_u16();
                        let ok = resp.status().is_success();
                        let mut resp_headers = HashMap::new();
                        for (k, v) in resp.headers() {
                            if let Ok(val) = v.to_str() {
                                resp_headers.insert(k.to_string(), val.to_string());
                            }
                        }
                        let mut bytes = Vec::new();
                        while let Some(chunk) = resp.chunk().await.map_err(|e|
                            rquickjs::Error::new_from_js_message("http", "body", e.without_url().to_string()))? {
                            if bytes.len() + chunk.len() > 1024 * 1024 {
                                return Err(rquickjs::Error::new_from_js_message("http", "body", "响应超过 1 MiB"));
                            }
                            bytes.extend_from_slice(&chunk);
                        }
                        let body = String::from_utf8(bytes).unwrap_or_else(|e|
                            String::from_utf8_lossy(e.as_bytes()).into_owned());

                        let out = HostHttpResponse {
                            status,
                            ok,
                            headers: resp_headers,
                            body,
                        };
                        serde_json::to_string(&out)
                            .map_err(|e| rquickjs::Error::new_from_js_message("http", "json", e.to_string()))
                    }
                }),
            )?,
        )?;

        // Sleep binding
        globals.set(
            "__host_sleep",
            Function::new(
                qctx.clone(),
                Async(move |ms: u64| async move {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }),
            )?,
        )?;

        // Crypto bindings
        globals.set(
            "__host_md5",
            Function::new(qctx.clone(), |s: String| {
                let mut hasher = Md5::new();
                hasher.update(s.as_bytes());
                hex::encode(hasher.finalize())
            })?,
        )?;
        globals.set(
            "__host_sha256",
            Function::new(qctx.clone(), |s: String| {
                let mut hasher = Sha256::new();
                hasher.update(s.as_bytes());
                hex::encode(hasher.finalize())
            })?,
        )?;
        globals.set(
            "__host_hmac_sha256",
            Function::new(qctx.clone(), |key: String, data: String| {
                type HmacSha256 = Hmac<Sha256>;
                let mut mac =
                    HmacSha256::new_from_slice(key.as_bytes()).expect("hmac accepts any key");
                mac.update(data.as_bytes());
                hex::encode(mac.finalize().into_bytes())
            })?,
        )?;
        globals.set(
            "__host_b64_encode",
            Function::new(qctx.clone(), |s: String| {
                base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
            })?,
        )?;
        globals.set(
            "__host_b64_decode",
            Function::new(qctx.clone(), |s: String| {
                base64::engine::general_purpose::STANDARD
                    .decode(s.as_bytes())
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_default()
            })?,
        )?;
        globals.set(
            "__host_url_encode",
            Function::new(qctx.clone(), |s: String| urlencoding::encode(&s).into_owned())?,
        )?;
        globals.set(
            "__host_url_decode",
            Function::new(qctx.clone(), |s: String| {
                urlencoding::decode(&s)
                    .map(|c| c.into_owned())
                    .unwrap_or(s)
            })?,
        )?;

        // Store bindings
        let s_get = store.clone();
        let ns_get = store_ns.clone();
        globals.set(
            "__host_store_get",
            Function::new(qctx.clone(), move |k: String| {
                s_get.get(&ns_get, &k).map(Option::unwrap_or_default).map_err(store_error)
            })?,
        )?;
        let s_set = store.clone();
        let ns_set = store_ns.clone();
        globals.set(
            "__host_store_set",
            Function::new(qctx.clone(), move |k: String, v: String| {
                s_set.set(&ns_set, &k, v).map_err(store_error)
            })?,
        )?;
        let s_del = store.clone();
        let ns_del = store_ns.clone();
        globals.set(
            "__host_store_del",
            Function::new(qctx.clone(), move |k: String| {
                s_del.delete(&ns_del, &k).map_err(store_error)
            })?,
        )?;

        // Log binding
        let log_task = task_name.clone();
        let log_values: Vec<String> = scoped.values().map(|v| (*v).clone())
            .chain(account.values().filter_map(|v| v.as_str().map(str::to_owned))).collect();
        globals.set(
            "__host_log",
            Function::new(qctx.clone(), move |level: String, mut msg: String| {
                for value in &log_values { super::redact(&mut msg, value); }
                match level.as_str() {
                    "warn" => warn!(task = %log_task, "{msg}"),
                    "error" => error!(task = %log_task, "{msg}"),
                    _ => info!(task = %log_task, "{msg}"),
                }
            })?,
        )?;

        // Load host shim
        qctx.eval::<(), _>(HOST_SHIM_JS)?;

        // Evaluate plugin as ES Module and invoke exported `run(ctx)`
        let run_res: rquickjs::Result<String> = async {
            let module = Module::declare(qctx.clone(), module_name, plugin_source)?;
            let (evaluated, eval_promise) = module.eval()?;
            eval_promise.into_future::<()>().await?;

            let run_fn: Function = evaluated.get("run")?;
            let build_ctx: Function = globals.get("__buildCtx")?;
            let js_ctx: rquickjs::Value = build_ctx.call((account_json, env_json))?;

            let ret: rquickjs::Value = run_fn.call((js_ctx,))?;
            let final_val = if let Some(promise) = ret.as_promise() {
                promise.clone().into_future::<rquickjs::Value>().await?
            } else {
                ret
            };

            let json_str = qctx
                .json_stringify(final_val)?
                .and_then(|s| s.to_string().ok())
                .ok_or_else(|| rquickjs::Error::new_from_js_message("run", "result", "插件缺少有效返回值"))?;
            Ok(json_str)
        }
        .await;

        match run_res {
            Ok(s) => Ok::<String, rquickjs::Error>(s),
            Err(rquickjs::Error::Exception) => {
                let exc = qctx.catch();
                let msg = if let Some(obj) = exc.as_object() {
                    let m: String = obj.get("message").unwrap_or_default();
                    let stack: String = obj.get("stack").unwrap_or_default();
                    if stack.is_empty() { m } else { format!("{m}\n{stack}") }
                } else {
                    format!("{exc:?}")
                };
                Err(rquickjs::Error::new_from_js_message("js", "exception", msg))
            }
            Err(e) => Err(e),
        }
    });

    let result = tokio::select! {
        biased;
        violation = denied.wait_for(Option::is_some) => {
            if let Ok(reason) = violation {
                return Err(SecurityAlert(reason.expect("matched denial")).into());
            }
            return Err(anyhow!("插件出站权限状态不可用"));
        }
        result = execution => result,
    };
    if let Some(reason) = *denied.borrow() {
        return Err(SecurityAlert(reason).into());
    }
    let raw_result = result.map_err(|e| anyhow!("js execution error: {e}"))?;

    let parsed: JsRunOutput = serde_json::from_str(&raw_result)
        .context("插件须返回 { ok, summary, details?, diagnostics? }")?;

    Ok(CheckinResult {
        account: label.to_string(),
        ok: parsed.ok,
        summary: parsed.summary,
        details: parsed.details,
        diagnostics: parsed.diagnostics,
        security_alert: false,
    })
}

fn store_error(err: anyhow::Error) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("store", "sqlite", err.to_string())
}

#[cfg(test)]
mod outbound_tests {
    use super::*;
    use crate::runner::{execute_task, format_notification};
    #[tokio::test]
    async fn plugin_diagnostics_are_redacted_and_excluded_from_notifications() {
        let root = std::env::temp_dir().join(format!("sichen-log-{}", rand::random::<u64>()));
        let plugins_dir = root.join("plugins");
        std::fs::create_dir_all(&plugins_dir).unwrap();
        std::fs::write(plugins_dir.join("main.js"), r#"
            // @domains good.example
            export async function run(ctx) {
                return { ok: false, summary: "失败", diagnostics: "all_reward " + ctx.account.cookie };
            }
        "#).unwrap();
        let task: TaskConfig = toml::from_str(r#"
            name = "diagnostics"
            type = "js"
            plugin = "main"
            cron = "0 0 * * *"
            accounts = [{ cookie = "private-cookie" }]
        "#).unwrap();
        let global = GlobalConfig { plugins_dir, ..GlobalConfig::default() };
        let store = KvStore::open(&root).unwrap();
        let results = execute_task(&task, &global, &store, &HashMap::new()).await.unwrap();
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
        let (_, body) = format_notification(&task.name, &results);
        assert!(!body.contains("all_reward"));
        let output = crate::runner::format_run_log(&body, &results);
        assert!(output.contains("all_reward [已隐藏]"), "{output}");
        assert!(!output.contains("private-cookie"));
    }


    #[tokio::test]
    async fn denial_from_import_stops_catching_plugin_and_remaining_accounts() {
        let root = std::env::temp_dir().join(format!("checkin-outbound-{}", rand::random::<u64>()));
        let plugins_dir = root.join("plugins");
        std::fs::create_dir_all(&plugins_dir).unwrap();
        std::fs::write(plugins_dir.join("main.js"), r#"
            // @domains good.example
            import { request } from './helper.js';
            export async function run(ctx) {
                if (ctx.account.remark === 'first') {
                    try { await request(ctx); } catch (_) {}
                    await Promise.all([ctx.sleep(60000), ctx.http.get('https://good.example/')]);
                }
                return { ok: true, summary: 'plugin returned successfully' };
            }
        "#).unwrap();
        std::fs::write(plugins_dir.join("helper.js"), r#"
            // @domains other.example
            export function request(ctx) {
                return ctx.http.get('https://other.example/?token=must-not-leak');
            }
        "#).unwrap();
        let task: TaskConfig = toml::from_str(r#"
            name = "outbound"
            type = "js"
            plugin = "main"
            cron = "0 0 * * *"
            timeout_secs = 2
            accounts = [{ remark = "first" }, { remark = "second" }]
        "#).unwrap();
        let global = GlobalConfig { plugins_dir, ..GlobalConfig::default() };
        let store = KvStore::open(&root).unwrap();
        let results = execute_task(&task, &global, &store, &HashMap::new()).await.unwrap();
        drop(store);
        std::fs::remove_dir_all(root).unwrap();

        assert_eq!(results.len(), 1);
        assert!(!results[0].ok);
        assert_eq!(results[0].summary, "安全警报：请求目的地未获授权");
        let (title, body) = format_notification(&task.name, &results);
        assert_eq!(title, "安全警报 outbound");
        assert!(!body.contains("must-not-leak"));
    }

    #[tokio::test]
    async fn redirect_is_checked_before_following() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            socket.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: https://other.example/?token=must-not-leak\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ).await.unwrap();
        });
        let domains = Arc::new(vec!["good.example".to_owned()]);
        let (denial, denied) = watch::channel(None);
        let client = http_client_builder(domains, denial)
            .resolve("good.example", addr)
            .timeout(Duration::from_secs(2))
            .build().unwrap();
        let result = client.get(format!("http://good.example:{}/", addr.port())).send().await;
        assert!(result.unwrap_err().is_redirect());
        server.await.unwrap();
        assert_eq!(*denied.borrow(), Some("重定向目的地未获授权"));
    }

    #[test]
    fn denied_target_controls_latch_subsequent_requests() {
        let (denial, _) = watch::channel(None);
        let domains = vec!["good.example".to_owned()];
        let mut request = HostHttpRequest {
            method: None,
            url: "https://good.example/path".to_owned(),
            headers: Some(HashMap::from([("hOsT".to_owned(), "other.example".to_owned())])),
            body: None,
            timeout_ms: None,
        };
        assert!(request_url(&request, &Method::GET, &domains, &denial).is_err());
        request.headers = None;
        assert!(request_url(&request, &Method::GET, &domains, &denial).is_err());
        let (denial, _) = watch::channel(None);
        assert!(request_url(&request, &Method::CONNECT, &domains, &denial).is_err());
        let (denial, _) = watch::channel(None);
        assert_eq!(request_url(&request, &Method::GET, &domains, &denial).unwrap().as_str(), &request.url);
    }
}
