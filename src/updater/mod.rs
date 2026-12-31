mod download;
mod transaction;
pub use transaction::supervisor;

use crate::{port, privilege};
use anyhow::{bail, ensure, Result};
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use transaction::INSTALL_ROOT;
pub use transaction::managed_program;

pub fn run(args: &[String]) -> Result<u8> {
    let [command, ids, rest @ ..] = args else {
        bail!("usage: sichen maintenance COMMAND UID:GID [ARGUMENTS]");
    };

    match (command.as_str(), rest) {
        ("start", [host]) => {
            let _: std::net::IpAddr = host.parse()?;
            if unsafe { libc::geteuid() } == 0 && download::public_key().is_ok() {
                if let Some(code) = supervisor::managed(ids, host)? {
                    return Ok(code);
                }
            }
            privilege::apply(Some(ids))?;
            return Err(Command::new(managed_program())
                .current_dir(INSTALL_ROOT)
                .args(["-c", "config.toml", "daemon", "--host", host])
                .exec()
                .into());
        }
        ("port", []) => {
            privilege::apply(Some(ids))?;
            println!("{}", configured_port()?);
            return Ok(0);
        }
        ("apply", []) => {
            return runtime()?.block_on(transaction::run(ids, None));
        }
        ("verify", [port]) => {
            return runtime()?.block_on(transaction::run(ids, Some(parse_port(port)?)));
        }
        ("ready", [_]) | ("probe" | "fetch", [_, _]) => privilege::apply(Some(ids))?,
        _ => bail!("invalid maintenance command or arguments"),
    }

    let runtime = runtime()?;
    match (command.as_str(), rest) {
        ("ready", [version]) => {
            runtime.block_on(transaction::ready(version, configured_port()?))?
        }
        ("probe", [version, port]) => {
            runtime.block_on(transaction::ready(version, parse_port(port)?))?
        }
        ("fetch", [current, approved]) => runtime.block_on(download::stream(current, approved))?,
        _ => unreachable!(),
    }
    Ok(0)
}

fn configured_port() -> Result<u16> {
    port::configured_port(&Path::new(INSTALL_ROOT).join("config.toml"))
}

fn parse_port(value: &str) -> Result<u16> {
    ensure!(
        value.bytes().all(|byte| byte.is_ascii_digit()),
        "invalid port"
    );
    let port = value.parse()?;
    ensure!(port != 0, "invalid port");
    Ok(port)
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

fn service_command(ids: &str) -> Result<Command> {
    let (uid, gid) = privilege::parse_ids(ids)?;
    if unsafe { libc::geteuid() } != 0 {
        ensure!(
            unsafe { (libc::geteuid(), libc::getegid()) } == (uid, gid),
            "unexpected service identity"
        );
        return Ok(Command::new("/proc/self/exe"));
    }
    let mut command = Command::new(managed_program());
    command.env_clear().current_dir(INSTALL_ROOT);
    // SAFETY: use only direct credential syscalls in the child between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(
                libc::PR_SET_NO_NEW_PRIVS,
                1_usize,
                0_usize,
                0_usize,
                0_usize,
            ) < 0
                || libc::setgroups(0, std::ptr::null()) < 0
                || libc::setresgid(gid, gid, gid) < 0
                || libc::setresuid(uid, uid, uid) < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(command)
}
