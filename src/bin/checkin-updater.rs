#[cfg(target_os = "linux")]
#[path = "updater/download.rs"]
mod download;
#[cfg(target_os = "linux")]
#[path = "../port.rs"]
mod port;
#[cfg(target_os = "linux")]
#[path = "../privilege.rs"]
mod privilege;
#[cfg(target_os = "linux")]
#[path = "updater/transaction.rs"]
mod transaction;

#[cfg(target_os = "linux")]
fn run() -> anyhow::Result<u8> {
    use anyhow::{bail, ensure};
    use std::{env, os::unix::process::CommandExt, path::Path, process::Command};

    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [flag] if flag == "--version" => {
            println!("checkin-updater {}", env!("CARGO_PKG_VERSION"));
            return Ok(0);
        }
        [flag] if flag == "--print-update-key" => {
            println!("{}", download::public_key()?);
            return Ok(0);
        }
        [command, ids] if matches!(command.as_str(), "start" | "apply" | "verify" | "port") => {
            privilege::apply(Some(ids))?;
        }
        [command, ids, host] if command == "start" => {
            let _: std::net::IpAddr = host.parse()?;
            privilege::apply(Some(ids))?;
        }
        [command, ids, _] if matches!(command.as_str(), "ready" | "verify") => {
            privilege::apply(Some(ids))?;
        }
        _ => bail!("usage: checkin-updater start UID:GID [IP] | apply UID:GID | verify UID:GID [PORT] | ready UID:GID EXPECTED_VERSION | port UID:GID"),
    }

    // SAFETY: getuid reads the process identity without using raw pointers.
    ensure!(
        unsafe { libc::getuid() } != 0,
        "refusing privileged operation"
    );
    if args[0] == "start" {
        env::set_current_dir(transaction::INSTALL_ROOT)?;
        let host = args.get(2).map(String::as_str).unwrap_or("0.0.0.0");
        return Err(Command::new("./bin/checkin-hub-rs")
            .args(["-c", "config.toml", "daemon", "--host", host])
            .exec()
            .into());
    }
    let service_port = || port::configured_port(&Path::new(transaction::INSTALL_ROOT).join("config.toml"));
    if args[0] == "port" {
        println!("{}", service_port()?);
        return Ok(0);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    match args[0].as_str() {
        "ready" => {
            runtime.block_on(transaction::ready(&args[2], service_port()?))?;
            Ok(0)
        }
        "verify" => {
            let port = args.get(2).map(|value| parse_port(value)).transpose()?.unwrap_or(5700);
            runtime.block_on(transaction::run("verify", port))
        }
        "apply" => runtime.block_on(transaction::run("apply", 5700)),
        _ => unreachable!(),
    }
}

#[cfg(target_os = "linux")]
fn parse_port(value: &str) -> anyhow::Result<u16> {
    anyhow::ensure!(value.bytes().all(|byte| byte.is_ascii_digit()), "invalid port");
    let port = value.parse()?;
    anyhow::ensure!(port != 0, "invalid port");
    Ok(port)
}

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match run() {
        Ok(code) => code.into(),
        Err(error) => {
            eprintln!("checkin-updater: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("checkin-updater requires Linux");
    std::process::ExitCode::FAILURE
}
