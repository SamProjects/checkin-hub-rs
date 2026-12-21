#[cfg(target_os = "linux")]
#[path = "updater/download.rs"]
mod download;
#[cfg(target_os = "linux")]
#[path = "../privilege.rs"]
mod privilege;
#[cfg(target_os = "linux")]
#[path = "updater/transaction.rs"]
mod transaction;

#[cfg(target_os = "linux")]
fn run() -> anyhow::Result<u8> {
    use anyhow::{bail, ensure};
    use std::{env, os::unix::process::CommandExt, process::Command};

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
        [command, ids] if matches!(command.as_str(), "start" | "apply" | "verify") => {
            privilege::apply(Some(ids))?;
        }
        [command, ids, host] if command == "start" => {
            let _: std::net::IpAddr = host.parse()?;
            privilege::apply(Some(ids))?;
        }
        [command, ids, _] if command == "ready" => {
            privilege::apply(Some(ids))?;
        }
        _ => bail!("usage: checkin-updater start UID:GID [IP] | apply UID:GID | verify UID:GID | ready UID:GID EXPECTED_VERSION"),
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
            .args([
                "-c",
                "config.toml",
                "daemon",
                "--host",
                host,
                "--port",
                "5700",
            ])
            .exec()
            .into());
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    if args[0] == "ready" {
        runtime.block_on(transaction::ready(&args[2]))?;
        return Ok(0);
    }
    runtime.block_on(transaction::run(&args[0]))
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
