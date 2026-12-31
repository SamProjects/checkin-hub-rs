pub mod supervisor;
use super::{download, service_command};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const INSTALL_ROOT: &str = "/opt/checkin-hub-rs";
// Older installs have a sichen symlink pointing at the legacy executable.
// Always replace the regular file so existing service definitions keep working.
fn program_in(bin: &Path) -> PathBuf {
    let program = bin.join("sichen");
    if fs::symlink_metadata(&program).is_ok_and(|meta| meta.is_file()) {
        program
    } else {
        bin.join("checkin-hub-rs")
    }
}

pub fn managed_program() -> PathBuf {
    program_in(&Path::new(INSTALL_ROOT).join("bin"))
}
const RESTART: u8 = 42;
const RESTART_ROLLBACK: u8 = 43;

#[derive(Serialize, Deserialize)]
enum Journal {
    Preparing,
    Switching { current: String, next: String },
}

struct Installation {
    program: PathBuf,
    bin: PathBuf,
    work: PathBuf,
    request: PathBuf,
    service_ids: String,
}

fn directory(path: &Path, owner: (u32, u32), mode: u32) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && (meta.uid(), meta.gid()) == owner && meta.mode() & 0o7777 == mode,
        "unsafe directory: {}",
        path.display()
    );
    Ok(meta)
}

fn regular(path: &Path, owner: (u32, u32), mode: u32) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && (meta.uid(), meta.gid()) == owner && meta.mode() & 0o7777 == mode,
        "unsafe file: {}",
        path.display()
    );
    Ok(())
}

fn read_small(path: &Path) -> Result<String> {
    let mut value = String::new();
    File::open(path)?.take(1025).read_to_string(&mut value)?;
    ensure!(value.len() <= 1024, "upgrade state exceeds size limit");
    Ok(value)
}

fn read_approved_version(path: &Path, owner: (u32, u32)) -> Result<String> {
    const LIMIT: u64 = 32; // Three u32 components and two dots.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && (meta.uid(), meta.gid()) == owner && meta.nlink() == 1,
        "unsafe approved version file"
    );
    ensure!(meta.len() <= LIMIT, "approved version exceeds size limit");
    // Reopen the inspected inode, since the service can replace its inbox entry.
    let mut value = String::new();
    File::open(format!("/proc/self/fd/{}", file.as_raw_fd()))?
        .take(LIMIT + 1)
        .read_to_string(&mut value)?;
    ensure!(
        value.len() as u64 <= LIMIT,
        "approved version exceeds size limit"
    );
    version(&value)?;
    Ok(value)
}

fn version(value: &str) -> Result<[u32; 3]> {
    let parts = value
        .split('.')
        .map(|part| {
            ensure!(
                !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()),
                "invalid version"
            );
            ensure!(part.len() == 1 || !part.starts_with('0'), "invalid version");
            Ok(part.parse::<u32>()?)
        })
        .collect::<Result<Vec<_>>>()?;
    parts
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid version"))
}

fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

impl Installation {
    fn state_dir(&self) -> &Path {
        if self.work.ends_with(".sichen-update") {
            &self.work
        } else {
            &self.bin
        }
    }

    fn open(root: &Path, service_ids: &str) -> Result<Self> {
        // SAFETY: these credential syscalls have no arguments.
        ensure!(
            unsafe {
                (
                    libc::getuid(),
                    libc::geteuid(),
                    libc::getgid(),
                    libc::getegid(),
                )
            } == (0, 0, 0, 0),
            "upgrade transactions require root:root"
        );
        let service_owner = crate::privilege::parse_ids(service_ids)?;
        for ancestor in root.ancestors().filter(|path| !path.as_os_str().is_empty()) {
            let meta = fs::symlink_metadata(ancestor)?;
            ensure!(
                meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o022 == 0,
                "unsafe installation path: {}",
                ancestor.display()
            );
        }
        let root_owner = (0, 0);
        let bin = root.join("bin");
        let bin_meta = directory(&bin, root_owner, 0o755)?;
        let work = bin.join(".work");
        ensure!(
            directory(&work, root_owner, 0o700)?.dev() == bin_meta.dev(),
            "upgrade work directory must share the binary filesystem"
        );
        let shared = root.join(".upgrade");
        directory(&shared, root_owner, 0o755)?;
        let inbox = shared.join("inbox");
        directory(&inbox, service_owner, 0o700)?;
        let program = program_in(&bin);
        regular(&program, root_owner, 0o755)?;
        regular(&bin.join("status"), root_owner, 0o644)?;
        regular(&bin.join("version"), root_owner, 0o644)?;
        Ok(Self {
            program,
            bin,
            work,
            request: inbox.join("request"),
            service_ids: service_ids.to_owned(),
        })
    }

    fn lock(&self) -> Result<Option<File>> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.work.join("lock"))?;
        // SAFETY: the File owns an open descriptor until the returned guard drops.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(file));
        }
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            return Ok(None);
        }
        Err(error.into())
    }

    fn publish(&self, target: &Path, bytes: &[u8], mode: u32) -> Result<()> {
        let temp = self.work.join("publish");
        remove_if_present(&temp)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&temp, target)?;
        sync_dir(target.parent().context("missing file parent")?)?;
        Ok(())
    }

    fn status(&self, value: &str) -> Result<()> {
        self.publish(
            &self.state_dir().join("status"),
            format!("{value}\n").as_bytes(),
            0o644,
        )
    }

    fn save_version(&self, value: &str) -> Result<()> {
        self.publish(
            &self.state_dir().join("version"),
            format!("{value}\n").as_bytes(),
            0o644,
        )
    }

    fn journal(&self) -> Result<Option<Journal>> {
        let path = self.work.join("transaction");
        match read_small(&path) {
            Ok(state) => Ok(Some(serde_json::from_str(&state)?)),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn save_journal(&self, journal: &Journal) -> Result<()> {
        self.publish(
            &self.work.join("transaction"),
            &serde_json::to_vec(journal)?,
            0o600,
        )
    }

    fn cleanup(&self) -> Result<()> {
        remove_if_present(&self.work.join("transaction"))?;
        sync_dir(&self.work)?;
        for name in ["backup", "program", "restore"] {
            remove_if_present(&self.work.join(name))?;
        }
        Ok(())
    }

    fn rollback(&self, journal: &Journal) -> Result<u8> {
        if let Journal::Switching { current, .. } = journal {
            version(current)?;
            let restore = self.work.join("restore");
            remove_if_present(&restore)?;
            fs::hard_link(self.work.join("backup"), &restore)?;
            fs::rename(restore, &self.program)?;
            sync_dir(&self.bin)?;
            self.save_version(current)?;
        }
        self.status("rollback")?;
        self.cleanup()?;
        Ok(RESTART_ROLLBACK)
    }

    async fn apply(&self) -> Result<u8> {
        if let Some(journal) = self.journal()? {
            return self.rollback(&journal);
        }
        match fs::symlink_metadata(&self.request) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Ok(0),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error.into()),
        }

        self.cleanup()?;
        self.save_journal(&Journal::Preparing)?;
        let result = self.prepare().await;
        if let Err(error) = result {
            if let Some(journal @ Journal::Switching { .. }) = self.journal()? {
                eprintln!("checkin-updater: upgrade rolled back: {error:#}");
                return self.rollback(&journal);
            }
            self.status("failed")?;
            self.cleanup()?;
            return Err(error);
        }
        result
    }

    async fn prepare(&self) -> Result<u8> {
        self.status("running")?;
        let approved_path = self.request.with_file_name("approved-version");
        let owner = crate::privilege::parse_ids(&self.service_ids)?;
        let approved = read_approved_version(&approved_path, owner);
        let cleanup = remove_if_present(&approved_path);
        // Removing a directory never follows a symlink and fails if it contains files.
        fs::remove_dir(&self.request).context("cannot consume empty upgrade request")?;
        let approved = approved.context("cannot read approved upgrade version")?;
        cleanup.context("cannot consume approved upgrade version")?;

        let saved = read_small(&self.state_dir().join("version"))?;
        let current = saved.strip_suffix('\n').unwrap_or(&saved);
        let old = version(current)?;
        let new = version(&approved)?;
        ensure!(
            old[..2] == new[..2] && old[2] < new[2],
            "approved release is not a newer patch"
        );
        let program = self.work.join("program");
        download::fetch(current, &approved, &program, &self.service_ids).await?;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755))?;
        File::open(&program)?.sync_all()?;
        fs::hard_link(&self.program, self.work.join("backup"))?;
        sync_dir(&self.work)?;
        self.save_journal(&Journal::Switching {
            current: current.to_owned(),
            next: approved,
        })?;
        fs::rename(program, &self.program)?;
        sync_dir(&self.bin)?;
        Ok(RESTART)
    }

    async fn probe(&self, version: &str, port: u16) -> Result<bool> {
        let command = service_command(&self.service_ids)?;
        let status = tokio::process::Command::from(command)
            .args([
                "maintenance",
                "probe",
                &self.service_ids,
                version,
                &port.to_string(),
            ])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .status();
        Ok(tokio::time::timeout(Duration::from_secs(35), status)
            .await??
            .success())
    }

    async fn verify(&self, port: u16) -> Result<u8> {
        let Some(journal) = self.journal()? else {
            return Ok(0);
        };
        if let Journal::Switching { next, .. } = &journal {
            version(next)?;
            if self.probe(next, port).await.unwrap_or(false) {
                self.save_version(next)?;
                self.status("success")?;
                self.cleanup()?;
                return Ok(0);
            }
        }
        self.rollback(&journal)
    }
}

async fn healthy(expected: &str, port: u16) -> Result<bool> {
    #[derive(Deserialize)]
    struct Health {
        version: String,
    }

    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()?;
    let url = format!("http://127.0.0.1:{port}/api/auth/status");
    for attempt in 0..10 {
        let response = async {
            let mut response = client.get(&url).send().await?.error_for_status()?;
            ensure!(
                response.status().is_success(),
                "unexpected health status code"
            );
            let mut json = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                ensure!(
                    json.len() + chunk.len() <= 8192,
                    "oversized health response"
                );
                json.extend_from_slice(&chunk);
            }
            Ok::<Health, anyhow::Error>(serde_json::from_slice(&json)?)
        }
        .await;
        if response.is_ok_and(|health| health.version == expected) {
            return Ok(true);
        }
        if attempt < 9 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    Ok(false)
}

pub async fn ready(expected: &str, port: u16) -> Result<()> {
    version(expected)?;
    ensure!(
        healthy(expected, port).await?,
        "service did not report the expected healthy version"
    );
    Ok(())
}

pub async fn run(service_ids: &str, port: Option<u16>) -> Result<u8> {
    let installation = Installation::open(Path::new(INSTALL_ROOT), service_ids)?;
    // Legacy cron may still be installed. Leave active supervision to the service.
    if port.is_none()
        && installation.journal()?.is_none()
        && supervisor::exclusive(&installation.work.join("supervisor"))?.is_none()
    {
        return Ok(0);
    }
    let Some(_lock) = installation.lock()? else {
        return Ok(0);
    };
    match port {
        Some(port) => installation.verify(port).await,
        None => installation.apply().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_bounded_canonical_service_owned_approval() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("checkin-approval-{}", rand::random::<u64>()));
        fs::create_dir(&dir)?;
        let result = (|| -> Result<()> {
            let approved = dir.join("approved");
            fs::write(&approved, "0.3.10")?;
            let meta = fs::metadata(&approved)?;
            let owner = (meta.uid(), meta.gid());
            assert_eq!(read_approved_version(&approved, owner)?, "0.3.10");
            assert!(read_approved_version(&approved, (owner.0 ^ 1, owner.1)).is_err());
            let alias = dir.join("alias");
            std::os::unix::fs::symlink(&approved, &alias)?;
            assert!(read_approved_version(&alias, owner).is_err());
            fs::remove_file(&alias)?;
            fs::hard_link(&approved, &alias)?;
            assert!(read_approved_version(&approved, owner).is_err());
            fs::remove_file(&alias)?;
            assert!(read_approved_version(&dir, owner).is_err());
            for value in ["v0.3.10", "0.3.10\n", "0.3.010", &"1".repeat(33)] {
                fs::write(&approved, value)?;
                assert!(read_approved_version(&approved, owner).is_err());
            }
            Ok(())
        })();
        fs::remove_dir_all(dir)?;
        result
    }

    #[test]
    fn pending_replacement_recovers_program_and_version_once() -> Result<()> {
        let bin =
            std::env::temp_dir().join(format!("checkin-transaction-{}", rand::random::<u64>()));
        let work = bin.join(".work");
        fs::create_dir_all(&work)?;
        let install = Installation {
            program: bin.join("sichen"),
            bin: bin.clone(),
            work,
            request: bin.join("request"),
            service_ids: "1:1".to_owned(),
        };
        let result = (|| -> Result<()> {
            fs::write(install.work.join("backup"), b"old executable")?;
            fs::write(bin.join("sichen"), b"new executable")?;
            install.save_version("1.2.4")?;
            install.save_journal(&Journal::Switching {
                current: "1.2.3".to_owned(),
                next: "1.2.4".to_owned(),
            })?;

            let pending = install.journal()?.unwrap();
            assert_eq!(install.rollback(&pending)?, RESTART_ROLLBACK);
            assert_eq!(fs::read(bin.join("sichen"))?, b"old executable");
            assert_eq!(read_small(&bin.join("version"))?, "1.2.3\n");
            assert_eq!(read_small(&bin.join("status"))?, "rollback\n");
            assert!(install.journal()?.is_none());
            assert!(!install.work.join("backup").exists());
            Ok(())
        })();
        fs::remove_dir_all(bin)?;
        result
    }

    #[test]
    fn stable_version_requires_three_canonical_numeric_components() {
        assert_eq!(version("1.2.3").unwrap(), [1, 2, 3]);
        for invalid in [
            "v1.2.3",
            "1.2.03",
            "1.2.3-rc",
            "1.2.3.4",
            "1.2.",
            "1.2.4294967296",
        ] {
            assert!(version(invalid).is_err());
        }
    }
}
