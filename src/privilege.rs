//! Linux startup policy. Run before Tokio, configuration parsing or file creation.
use anyhow::{bail, ensure, Context, Result};
use std::io;

pub fn parse_ids(value: &str) -> Result<(u32, u32)> {
    let (uid, gid) = value.split_once(':').context("--run-as requires UID:GID")?;
    let (uid, gid) = (uid.parse::<u32>()?, gid.parse::<u32>()?);
    // Linux treats -1 specially in setresuid/setresgid.
    ensure!(
        (1..u32::MAX).contains(&uid) && (1..u32::MAX).contains(&gid),
        "请指定非零的专用 UID 和 GID"
    );
    Ok((uid, gid))
}

fn service_account() -> Result<(u32, u32)> {
    let passwd = std::fs::read_to_string("/etc/passwd")?;
    for entry in passwd.lines() {
        let mut fields = entry.split(':');
        if fields.next() == Some("checkin-hub") {
            let uid = fields.nth(1).context("missing service UID")?;
            let gid = fields.next().context("missing service GID")?;
            return parse_ids(&format!("{uid}:{gid}"));
        }
    }
    bail!("拒绝以 root 运行。请创建专用账户 checkin-hub，或用 --run-as UID:GID 指定专用非特权账户。确认配置可读，数据与插件目录可写。")
}

fn check(rc: libc::c_int, action: &str) -> Result<()> {
    if rc < 0 {
        return Err(io::Error::last_os_error()).context(action.to_owned());
    }
    Ok(())
}

pub fn apply(requested: Option<&str>) -> Result<()> {
    let target = requested.map(parse_ids).transpose()?;
    // SAFETY: called once on the only thread, before constructing the runtime.
    // No pointers are passed except NULL for the empty supplementary group list.
    unsafe {
        libc::umask(0o077);
        check(
            libc::prctl(
                libc::PR_SET_NO_NEW_PRIVS,
                1_usize,
                0_usize,
                0_usize,
                0_usize,
            ),
            "no_new_privs",
        )?;
        let (uid, gid) = (libc::geteuid(), libc::getegid());
        ensure!(
            uid == libc::getuid() && gid == libc::getgid(),
            "不支持 setuid/setgid 安装"
        );
        if uid != 0 {
            if let Some(ids) = target {
                ensure!(ids == (uid, gid), "非 root 进程不能切换到指定账户");
            }
            return check_unprivileged_exec();
        }
        let (uid, gid) = match target {
            Some(pair) => pair,
            None => service_account()?,
        };
        check(libc::setgroups(0, std::ptr::null()), "清空附加组失败")?;
        check(libc::setresgid(gid, gid, gid), "切换 GID 失败")?;
        check(libc::setresuid(uid, uid, uid), "切换 UID 失败")?;
        ensure!(
            libc::getgroups(0, std::ptr::null_mut()) == 0,
            "附加组未清空"
        );
        ensure!(
            libc::getuid() == uid
                && libc::geteuid() == uid
                && libc::getgid() == gid
                && libc::getegid() == gid,
            "身份切换校验失败"
        );
    }
    check_unprivileged_exec()
}

pub fn check_unprivileged_exec() -> Result<()> {
    ensure!(unsafe { libc::getuid() != 0 && libc::geteuid() != 0
        && libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0usize, 0usize, 0usize, 0usize) == 1 },
        "外部任务需要非 root 身份并启用 no_new_privs");
    // Fail closed if a custom capability policy retained any privileged rights.
    let status = std::fs::read_to_string("/proc/self/status").context("降权校验需要挂载 /proc")?;
    for key in ["CapPrm:", "CapEff:", "CapInh:"] {
        let value = status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .context("无法校验 Linux capabilities")?;
        ensure!(
            u64::from_str_radix(value.trim(), 16)? == 0,
            "降权后仍保留 {key}"
        );
    }
    Ok(())
}

#[test]
fn ids_must_be_an_unprivileged_pair() {
    assert_eq!(parse_ids("10001:10001").unwrap(), (10001, 10001));
    for value in [
        "",
        "0:1",
        "1:0",
        "4294967295:1",
        "1:4294967295",
        "1",
        "-1:2",
    ] {
        assert!(parse_ids(value).is_err());
    }
}
