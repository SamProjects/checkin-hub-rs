use crate::config::{GlobalConfig, TaskConfig};
use crate::runner::CheckinResult;
use crate::store::KvStore;
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use md5::{Digest as _, Md5};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method};
use rquickjs::function::Async;
use rquickjs::loader::{Resolver, ScriptLoader};
use rquickjs::{AsyncContext, AsyncRuntime, Function, Module};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;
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

    let plugin_dir = plugin_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    let runtime = AsyncRuntime::new()?;
    runtime.set_memory_limit(4 * 1024 * 1024).await;
    runtime.set_max_stack_size(256 * 1024).await;
    let started = std::time::Instant::now();
    let budget = Duration::from_secs(task.timeout_secs.unwrap_or(global.timeout_secs));
    runtime.set_interrupt_handler(Some(Box::new(move || started.elapsed() >= budget))).await;
    runtime.set_loader(PluginResolver(plugin_dir), ScriptLoader::default()).await;

    let ctx = AsyncContext::full(&runtime).await?;
    // A cookie jar belongs to one account and is created only on first use.
    let http_client = std::sync::Arc::new(tokio::sync::OnceCell::<Client>::new());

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

    let raw_result: String = rquickjs::async_with!(ctx => |qctx| {
        let globals = qctx.globals();

        // HTTP binding
        let client_clone = http_client.clone();
        globals.set(
            "__host_http",
            Function::new(
                qctx.clone(),
                Async(move |req_json: String| {
                    let client = client_clone.clone();
                    async move {
                        let req: HostHttpRequest = serde_json::from_str(&req_json)
                            .map_err(|e| rquickjs::Error::new_from_js_message("string", "HostHttpRequest", e.to_string()))?;
                        let method = Method::from_str(
                            req.method.as_deref().unwrap_or("GET").to_uppercase().as_str(),
                        )
                        .map_err(|e| rquickjs::Error::new_from_js_message("string", "Method", e.to_string()))?;

                        let http = client.get_or_try_init(|| async {
                            Client::builder().timeout(Duration::from_secs(30))
                                .cookie_store(true).build()
                        }).await.map_err(|e| rquickjs::Error::new_from_js_message(
                            "http", "client", e.to_string()))?;
                        let mut builder = http.request(method, &req.url);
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
    })
    .await
    .map_err(|e| anyhow!("js execution error: {e}"))?;

    let parsed: JsRunOutput = serde_json::from_str(&raw_result)
        .context("插件须返回 { ok, summary, details? }")?;

    Ok(CheckinResult {
        account: label.to_string(),
        ok: parsed.ok,
        summary: parsed.summary,
        details: parsed.details,
    })
}

fn store_error(err: anyhow::Error) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("store", "sqlite", err.to_string())
}
