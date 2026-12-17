pub mod exec;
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
}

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
                TaskType::Exec => exec::run_exec_task(task, &label, &account, env_map).await,
            }
        };

        let result = match timeout(task_timeout, fut).await {
            Ok(Ok(res)) => res,
            Ok(Err(err)) => CheckinResult {
                account: label,
                ok: false,
                summary: format!("执行错误: {err}"),
                details: None,
            },
            Err(_) => CheckinResult {
                account: label,
                ok: false,
                summary: format!("执行超时 ({}s)", task_timeout.as_secs()),
                details: None,
            },
        };
        results.push(result);
    }

    Ok(results)
}

pub fn format_notification(task_name: &str, results: &[CheckinResult]) -> (String, String) {
    let total = results.len();
    let ok_count = results.iter().filter(|r| r.ok).count();
    let title = if ok_count == total {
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
