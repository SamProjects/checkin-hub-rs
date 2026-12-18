use crate::config::TaskConfig;
use crate::runner::CheckinResult;
use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use tokio::process::Command;

#[derive(Debug, Deserialize)]
struct ExecOutputJson {
    ok: bool,
    summary: String,
    #[serde(default)]
    details: Option<String>,
}

/// Runs an external binary or script using the standard `exec` protocol:
/// - Passes `CHECKIN_ACCOUNT_JSON` and `CHECKIN_ACCOUNT_LABEL` via environment variables
/// - Parses the last non-empty JSON line from stdout if present, otherwise falls back to exit code + output tail
pub async fn run_exec_task(
    task: &TaskConfig,
    label: &str,
    account: &HashMap<String, serde_json::Value>,
    env_map: &HashMap<String, String>,
) -> Result<CheckinResult> {
    let command = task
        .command
        .as_deref()
        .ok_or_else(|| anyhow!("exec task '{}' is missing 'command'", task.name))?;

    let mut cmd = Command::new(command);
    cmd.kill_on_drop(true).args(&task.args);
    if let Some(dir) = &task.workdir {
        cmd.current_dir(dir);
    }
    for (k, v) in env_map {
        cmd.env(k, v);
    }
    for (k, v) in &task.env {
        cmd.env(k, v);
    }
    cmd.env("CHECKIN_TASK_NAME", &task.name);
    cmd.env("CHECKIN_ACCOUNT_LABEL", label);
    cmd.env("CHECKIN_ACCOUNT_JSON", serde_json::to_string(account)?);

    let output = cmd
        .output()
        .await
        .with_context(|| format!("failed to spawn command: {command}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    if let Some(last_line) = stdout.lines().rev().find(|l| !l.trim().is_empty()) {
        if let Ok(parsed) = serde_json::from_str::<ExecOutputJson>(last_line.trim()) {
            return Ok(CheckinResult {
                account: label.to_string(),
                ok: parsed.ok,
                summary: parsed.summary,
                details: parsed.details,
            });
        }
    }

    let ok = output.status.success();
    let combined = if !stdout.is_empty() {
        tail_lines(&stdout, 5)
    } else if !stderr.is_empty() {
        tail_lines(&stderr, 5)
    } else {
        format!("exit code: {:?}", output.status.code())
    };

    Ok(CheckinResult {
        account: label.to_string(),
        ok,
        summary: if ok {
            "执行成功".to_string()
        } else {
            format!("执行失败 (exit={:?})", output.status.code())
        },
        details: Some(combined),
    })
}

fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}
