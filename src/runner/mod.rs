pub mod exec;
#[cfg(target_os = "linux")]
mod landlock;
pub mod js;

use crate::config::{GlobalConfig, TaskConfig, TaskType};
use crate::store::KvStore;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::timeout;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckinResult {
    pub account: String,
    pub ok: bool,
    pub summary: String,
    #[serde(default)]
    pub details: Option<String>,
    #[serde(skip)]
    diagnostics: Option<String>,
    #[serde(skip)]
    security_alert: bool,
}

impl CheckinResult {
    pub(crate) fn backup(result: Result<String>) -> Self {
        let (ok, summary) = match result {
            Ok(summary) => (true, summary),
            Err(error) => (false, error.to_string()),
        };
        Self {
            account: "备份".into(),
            ok,
            summary,
            details: None,
            diagnostics: None,
            security_alert: false,
        }
    }
}

#[derive(Debug)]
struct SecurityAlert(&'static str);

impl std::fmt::Display for SecurityAlert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "安全警报：{}", self.0)
    }
}

impl std::error::Error for SecurityAlert {}

pub async fn execute_task(
    task: &TaskConfig,
    global: &GlobalConfig,
    store: &KvStore,
    env_map: &HashMap<String, String>,
) -> Result<Vec<CheckinResult>> {
    let accounts: Vec<HashMap<String, serde_json::Value>> = if task.accounts.is_empty() {
        vec![HashMap::new()]
    } else {
        task.accounts.clone()
    };

    let task_timeout = Duration::from_secs(task.timeout_secs.unwrap_or(global.timeout_secs));
    let mut results = Vec::with_capacity(accounts.len());

    for (idx, account) in accounts.into_iter().enumerate() {
        let label = account
            .get("remark")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("账号#{}", idx + 1));

        let fut = async {
            match task.task_type {
                TaskType::Js => {
                    js::run_js_task(task, global, store, &label, &account, env_map).await
                }
                TaskType::Exec => exec::run_exec_task(task, global, &label, &account).await,
            }
        };

        let mut result = match timeout(task_timeout, fut).await {
            Ok(Ok(res)) => res,
            Ok(Err(err)) if err.is::<SecurityAlert>() => {
                results.push(CheckinResult {
                    account: format!("账号#{}", idx + 1),
                    ok: false,
                    summary: err.to_string(),
                    details: None,
                    diagnostics: None,
                    security_alert: true,
                });
                break;
            }
            Ok(Err(err)) => CheckinResult {
                account: label,
                ok: false,
                summary: format!("执行错误: {err}"),
                details: None,
                diagnostics: None,
                security_alert: false,
            },
            Err(_) => CheckinResult {
                account: label,
                ok: false,
                summary: format!("执行超时 ({}s)", task_timeout.as_secs()),
                details: None,
                diagnostics: None,
                security_alert: false,
            },
        };
        clean_result(&mut result, &account, task, env_map);
        results.push(result);
    }

    Ok(results)
}

pub fn has_security_alert(results: &[CheckinResult]) -> bool {
    results.iter().any(|result| result.security_alert)
}

pub fn format_notification(task_name: &str, results: &[CheckinResult]) -> (String, String) {
    let total = results.len();
    let ok_count = results.iter().filter(|r| r.ok).count();
    let title = if has_security_alert(results) {
        format!("安全警报 {task_name}")
    } else if ok_count == total {
        format!("成功 {task_name}")
    } else if ok_count == 0 {
        format!("失败 {task_name}")
    } else {
        format!("部分成功 {task_name} ({ok_count}/{total})")
    };

    let mut lines = Vec::new();
    for r in results {
        let status = if r.ok { "成功" } else { "失败" };
        lines.push(format!("[{status}] {}: {}", r.account, r.summary));
        if let Some(details) = &r.details {
            if !details.trim().is_empty() {
                lines.push(details.trim().to_string());
            }
        }
    }
    (title, lines.join("\n"))
}

/// Extra plugin diagnostics are only included in the saved run and manual output.
pub fn format_run_log(body: &str, results: &[CheckinResult]) -> String {
    let mut output = body.to_owned();
    for result in results {
        if let Some(log) = result.diagnostics.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            output.push_str(&format!("\n\n【{} · 执行诊断】\n", result.account));
            output.extend(log.chars().take(4096));
            if log.chars().nth(4096).is_some() {
                output.push_str("…（已截断）");
            }
        }
    }
    output
}

/// Remove exact account values, Cookie components and coalesced multi-account
/// values before the same result is used by the CLI, HTTP, database and notifier.
fn redact(text: &mut String, secret: &str) {
    let mut mask = |value: &str| {
        let value = value.trim();
        if !value.is_empty() && text.contains(value) {
            *text = text.replace(value, "[已隐藏]");
        }
    };
    mask(secret);
    for item in secret.split(['&', '\n', ';']) {
        if item.len() >= 6 {
            mask(item);
        }
        if let Some((_, value)) = item.split_once('=') {
            if value.len() >= 6 {
                mask(value);
            }
        }
    }
}

fn clean_result(
    result: &mut CheckinResult,
    account: &HashMap<String, serde_json::Value>,
    task: &TaskConfig,
    env: &HashMap<String, String>,
) {
    let mut scrub = |value: &str| {
        redact(&mut result.account, value);
        redact(&mut result.summary, value);
        if let Some(details) = &mut result.details {
            redact(details, value);
        }
        if let Some(log) = &mut result.diagnostics {
            redact(log, value);
        }
    };
    for value in env.values().chain(task.env.values()) {
        scrub(value);
    }
    for (name, value) in account {
        if name != "remark" {
            if let Some(s) = value.as_str() {
                scrub(s);
            }
        }
    }
}

#[test]
fn redact_multi_account_and_cookie_values() {
    let mut text = "Cookie fragment secret-token | account-second".to_string();
    redact(&mut text, "sid=secret-token; id=123456&account-second");
    assert_eq!(text, "Cookie fragment [已隐藏] | [已隐藏]");
}

#[test]
fn only_runtime_security_alerts_get_security_notification() {
    let mut result: CheckinResult = serde_json::from_value(serde_json::json!({
        "account": "test",
        "ok": false,
        "summary": "安全警报：测试",
        "security_alert": true,
    }))
    .unwrap();
    assert!(!has_security_alert(std::slice::from_ref(&result)));
    assert_eq!(
        format_notification("demo", std::slice::from_ref(&result)).0,
        "失败 demo"
    );
    result.security_alert = true;
    assert!(has_security_alert(std::slice::from_ref(&result)));
    assert_eq!(format_notification("demo", &[result]).0, "安全警报 demo");
}

#[test]
fn diagnostics_are_only_in_run_log() {
    let mut result = CheckinResult::backup(Ok("完成".into()));
    let (_, body) = format_notification("demo", std::slice::from_ref(&result));
    assert_eq!(format_run_log(&body, std::slice::from_ref(&result)), body);
    result.diagnostics = Some("诊断".repeat(3000));
    let results = [result];
    assert_eq!(format_notification("demo", &results).1, body);
    let output = format_run_log(&body, &results);
    assert!(output.contains("执行诊断"));
    assert!(output.ends_with("（已截断）"));
}
