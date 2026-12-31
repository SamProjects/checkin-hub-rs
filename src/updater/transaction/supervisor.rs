use super::*;
use std::os::unix::{fs::DirBuilderExt, process::CommandExt};
use std::process::{Child, Command};

const CHILD: &str = "SICHEN_SUPERVISOR_PID";

pub fn supervised() -> bool {
    std::env::var(CHILD)
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
        == Some(unsafe { libc::getppid() })
}

pub(super) fn exclusive(path: &Path) -> Result<Option<File>> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "invalid supervisor lock");
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::WouldBlock {
        return Ok(None);
    }
    Err(err.into())
}

pub fn personal_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let uid = unsafe { libc::geteuid() };
    let valid =
        |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.uid() == uid && m.mode() & 0o6022 == 0);
    if uid == 0
        || unsafe { libc::getegid() } == 0
        || !matches!(exe.file_name()?.to_str()?, "sichen" | "checkin-hub-rs")
        || !valid(&exe)
        || !valid(dir)
        || fs::metadata(dir).ok()?.mode() & 0o300 != 0o300
        || download::public_key().is_err()
    {
        return None;
    }
    Some(dir.join(".sichen-update"))
}

pub fn personal(host: &str, port: Option<u16>, config: &Path) -> Result<Option<u8>> {
    if supervised() || !matches!(host, "127.0.0.1" | "0.0.0.0") {
        return Ok(None);
    }
    let Some(work) = personal_dir() else {
        return Ok(None);
    };
    let program = std::env::current_exe()?;
    let bin = work.parent().unwrap().to_owned();
    let owner = unsafe { (libc::geteuid(), libc::getegid()) };
    let setup = || -> Result<File> {
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&work)?;
        ensure!(
            directory(&work, owner, 0o700)?.dev() == fs::metadata(&bin)?.dev(),
            "different filesystem"
        );
        let guard = exclusive(&work.join("supervisor"))?.context("supervisor busy")?;
        let test = work.join("link-test");
        remove_if_present(&test)?;
        fs::hard_link(&program, &test)?;
        fs::remove_file(test)?;
        Ok(guard)
    };
    let _guard = match setup() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("在线升级不可用: {e}");
            return Ok(None);
        }
    };
    let install = Installation {
        program,
        bin,
        request: work.join("request"),
        work,
        service_ids: format!("{}:{}", owner.0, owner.1),
    };
    if install.journal()?.is_none() {
        install.save_version(env!("CARGO_PKG_VERSION"))?;
        if !install.work.join("status").exists() {
            install.status("idle")?;
        }
    }
    let launch = || {
        let mut cmd = Command::new(&install.program);
        cmd.args(std::env::args_os().skip(1));
        Ok(cmd)
    };
    install
        .watch(
            launch,
            || match port {
                Some(p) => Ok(p),
                None => crate::port::configured_port(config),
            },
            None,
        )
        .map(Some)
}

pub fn managed(ids: &str, host: &str) -> Result<Option<u8>> {
    let root = Path::new(INSTALL_ROOT);
    let install = match Installation::open(root, ids) {
        Ok(install) => install,
        Err(err) => {
            eprintln!("托管升级不可用，按普通服务启动: {err}");
            return Ok(None);
        }
    };
    let _guard = match exclusive(&install.work.join("supervisor")) {
        Ok(guard) => guard.context("supervisor already active")?,
        Err(err) => {
            eprintln!("无法锁定升级目录，按普通服务启动: {err}");
            return Ok(None);
        }
    };
    let launch = || {
        let mut cmd = service_command(ids)?;
        cmd.args(["-c", "config.toml", "daemon", "--host", host]);
        Ok(cmd)
    };
    let port = || {
        let output = service_command(ids)?
            .args(["maintenance", "port", ids])
            .output()?;
        ensure!(output.status.success(), "cannot read configured port");
        super::super::parse_port(std::str::from_utf8(&output.stdout)?.trim())
    };
    install
        .watch(launch, port, Some(root.join(".update-trigger.lock")))
        .map(Some)
}

fn spawn(mut cmd: Command) -> Result<Child> {
    let pid = std::process::id() as i32;
    cmd.env(CHILD, pid.to_string());
    // Set this after dropping credentials. A service stop must not orphan the Web process.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) < 0 || libc::getppid() != pid {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(cmd.spawn()?)
}

fn stop(child: &mut Child) -> Result<()> {
    if child.try_wait()?.is_none() {
        child.kill()?;
    }
    child.wait()?;
    Ok(())
}

impl Installation {
    fn watch(
        &self,
        launch: impl Fn() -> Result<Command>,
        port: impl Fn() -> Result<u16>,
        legacy: Option<PathBuf>,
    ) -> Result<u8> {
        let journal = self.work.join("transaction");
        let acquire = || match &legacy {
            Some(path) => exclusive(path),
            None => exclusive(&self.work.join("trigger")),
        };
        // During the first migration the old external trigger owns verification.
        if journal.exists() {
            if let Some(_guard) = acquire()? {
                let _lock = self.lock()?.context("upgrade busy")?;
                if let Some(state) = self.journal()? {
                    self.rollback(&state)?;
                }
            }
        }
        let mut child = spawn(launch()?)?;
        loop {
            std::thread::sleep(Duration::from_secs(2));
            if let Some(status) = child.try_wait()? {
                return Ok(status.code().unwrap_or(1) as u8);
            }
            if !fs::symlink_metadata(&self.request).is_ok_and(|m| m.is_dir()) && !journal.exists() {
                continue;
            }
            let Some(_guard) = acquire()? else { continue };
            let Some(_lock) = self.lock()? else { continue };
            let runtime = super::super::runtime()?;
            match runtime.block_on(self.apply()) {
                Ok(RESTART) => {
                    stop(&mut child)?;
                    let mut candidate = launch().and_then(spawn);
                    let verified = candidate.is_ok()
                        && port()
                            .and_then(|p| runtime.block_on(self.verify(p)))
                            .is_ok_and(|v| v == 0);
                    if verified {
                        child = candidate?;
                    } else {
                        if let Ok(c) = &mut candidate {
                            stop(c)?;
                        }
                        if let Some(state) = self.journal()? {
                            self.rollback(&state)?;
                        }
                        child = spawn(launch()?)?;
                    }
                }
                Ok(RESTART_ROLLBACK) => {
                    stop(&mut child)?;
                    child = spawn(launch()?)?;
                }
                Err(e) => eprintln!("升级失败: {e:#}"),
                _ => {}
            }
        }
    }
}
