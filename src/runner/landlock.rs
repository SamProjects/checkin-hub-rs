//! Optional file access policy for Linux external tasks.
use anyhow::{ensure, Context, Result};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use tokio::process::Command;

const EXECUTE: u64 = 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
// ABI 3 covers filesystem access through TRUNCATE, including cross-directory REFER.
const HANDLED_FS: u64 = (1 << 15) - 1;

#[repr(C, packed)]
struct PathRule {
    access: u64,
    parent_fd: libc::c_int,
}

pub(super) fn restrict(
    command: &mut Command,
    executable: &Path,
    protected: &[&Path],
) -> Result<()> {
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u64>(),
            0usize,
            1u32,
        )
    };
    ensure!(
        abi >= 3,
        "外部任务文件隔离需要内核启用 Landlock ABI 3 或以上"
    );
    // The ruleset only declares filesystem rights. Network calls retain normal behavior.
    let rights = HANDLED_FS;
    let fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &rights,
            size_of::<u64>(),
            0u32,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error()).context("无法创建外部任务文件沙箱");
    }
    let ruleset = unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) };
    let protected = protected
        .iter()
        .map(fs::canonicalize)
        .collect::<io::Result<Vec<_>>>()
        .context("无法确认面板数据与插件目录")?;
    let grant = |path: &Path, access: u64, optional: bool| -> Result<()> {
        let path = match fs::canonicalize(path) {
            Ok(path) => path,
            Err(err) if optional && err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        ensure!(
            !protected
                .iter()
                .any(|private| private.starts_with(&path) || path.starts_with(private)),
            "沙箱可读路径与面板数据或插件目录重叠"
        );
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
            .open(path)?;
        let rule = PathRule {
            access: if file.metadata()?.is_dir() {
                access
            } else {
                access & !READ_DIR
            },
            parent_fd: file.as_raw_fd(),
        };
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset.as_raw_fd(),
                1u32,
                &rule,
                0u32,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error()).context("无法添加文件沙箱规则");
        }
        Ok(())
    };
    for path in [
        "/bin",
        "/sbin",
        "/usr/bin",
        "/usr/sbin",
        "/lib",
        "/lib64",
        "/usr/lib",
        "/usr/lib64",
    ] {
        grant(Path::new(path), EXECUTE | READ_FILE | READ_DIR, true)?;
    }
    for path in [
        "/etc/ssl/certs",
        "/etc/ssl/cert.pem",
        "/etc/hosts",
        "/etc/resolv.conf",
        "/etc/nsswitch.conf",
        "/etc/ld.so.cache",
        "/etc/localtime",
        "/usr/share/zoneinfo",
        "/dev/null",
        "/dev/urandom",
        "/dev/random",
    ] {
        grant(Path::new(path), READ_FILE | READ_DIR, true)?;
    }
    grant(executable, EXECUTE | READ_FILE, false)?;
    // Apply in the child between fork and exec. The parent remains unrestricted.
    unsafe {
        command.pre_exec(move || {
            if libc::syscall(libc::SYS_landlock_restrict_self, ruleset.as_raw_fd(), 0u32) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}
