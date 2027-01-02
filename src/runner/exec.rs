use crate::config::TaskConfig;
use crate::runner::CheckinResult;
use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use tokio::process::Command;

#[cfg(windows)]
fn check_windows_token() -> Result<()> {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    // Query the same process token that a normally spawned child inherits.
    unsafe {
        let mut handle = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) == 0 {
            return Err(std::io::Error::last_os_error()).context("无法检查外部任务的 Windows 权限");
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0;
        let queried = GetTokenInformation(
            handle, TokenElevation, (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut size,
        );
        let error = (queried == 0).then(std::io::Error::last_os_error);
        CloseHandle(handle);
        if let Some(error) = error {
            return Err(error).context("无法检查外部任务的 Windows 权限");
        }
        anyhow::ensure!(elevation.TokenIsElevated == 0, "请以普通用户权限启动司辰面板后再运行外部任务");
    }
    Ok(())
}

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
    global: &crate::config::GlobalConfig,
    label: &str,
    account: &HashMap<String, serde_json::Value>,
) -> Result<CheckinResult> {
    let command = task
        .command
        .as_deref()
        .ok_or_else(|| anyhow!("外部任务 '{}' 未获得本机配置授权", task.name))?;

    #[cfg(target_os = "linux")]
    crate::privilege::check_unprivileged_exec()?;
    #[cfg(all(unix, not(target_os = "linux")))]
    anyhow::ensure!(unsafe { libc::getuid() != 0 && libc::geteuid() != 0 }, "拒绝以 root 运行外部任务");
    #[cfg(windows)]
    check_windows_token()?;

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

    if global.exec_file_sandbox {
        #[cfg(target_os = "linux")]
        super::landlock::restrict(
            &mut cmd, std::path::Path::new(command), &[&global.data_dir, &global.plugins_dir],
        )?;
        #[cfg(not(target_os = "linux"))]
        anyhow::bail!("当前系统不支持外部任务文件沙箱");
    }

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
                diagnostics: None,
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
        diagnostics: None,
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
