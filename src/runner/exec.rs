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
) -> Result<CheckinResult> {
    let command = task
        .command
        .as_deref()
        .ok_or_else(|| anyhow!("外部任务 '{}' 未获得本机配置授权", task.name))?;

    let mut cmd = Command::new(command);
    cmd.kill_on_drop(true).args(&task.args);
    if let Some(dir) = &task.workdir {
        cmd.current_dir(dir);
    }
    // Only the deployment owner's TOML may supply a process environment.
    cmd.env_clear();
    #[cfg(unix)]
    cmd.env("PATH", "/usr/bin:/bin");
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    for (k, v) in &task.env {
        cmd.env(k, v);
    }
    cmd.env("CHECKIN_TASK_NAME", &task.name);
    cmd.env("CHECKIN_ACCOUNT_LABEL", label);
    cmd.env("CHECKIN_ACCOUNT_JSON", serde_json::to_string(account)?);

    use std::process::Stdio;
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().with_context(|| format!("failed to spawn command: {command}"))?;
    let (out, err) = tokio::try_join!(
        read_limited(child.stdout.take().context("missing stdout")?),
        read_limited(child.stderr.take().context("missing stderr")?)
    )?;
    let status = child.wait().await?;
    let stdout = String::from_utf8_lossy(&out);
    let stderr = String::from_utf8_lossy(&err);
    let stdout = stdout.trim();
    let stderr = stderr.trim();

    if let Some(last_line) = stdout.lines().rev().find(|l| !l.trim().is_empty()) {
        if let Ok(parsed) = serde_json::from_str::<ExecOutputJson>(last_line.trim()) {
            return Ok(CheckinResult {
                account: label.to_string(),
                ok: parsed.ok,
                summary: parsed.summary,
                details: parsed.details,
                security_alert: false,
            });
        }
    }

    let ok = status.success();
    let combined = if !stdout.is_empty() {
        tail_lines(stdout, 5)
    } else if !stderr.is_empty() {
        tail_lines(stderr, 5)
    } else {
        format!("exit code: {:?}", status.code())
    };

    Ok(CheckinResult {
        account: label.to_string(),
        ok,
        summary: if ok {
            "执行成功".to_string()
        } else {
            format!("执行失败 (exit={:?})", status.code())
        },
        details: Some(combined),
        security_alert: false,
    })
}

async fn read_limited(reader: impl tokio::io::AsyncRead + Unpin) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    const LIMIT: u64 = 64 * 1024;
    let mut out = Vec::new();
    reader.take(LIMIT + 1).read_to_end(&mut out).await?;
    anyhow::ensure!(out.len() <= LIMIT as usize, "外部程序单路输出超过 64 KiB");
    Ok(out)
}

fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}
