use anyhow::{bail, ensure, Context, Result};
use flate2::{write::GzEncoder, Compression};
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, OpenFlags,
};
use std::{
    fs::{self, DirBuilder, File, Metadata, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};
use tar::{Builder, EntryType, Header};

const BACKUPS: &str = "update-backups";
const DATABASE: &str = "checkin.db";
const SECRETS: &str = "secrets.key";
const BACKUP_PREFIX: &str = "checkin-backup-";
const BACKUP_SUFFIX: &str = ".tar.gz";
static BACKUP_LOCK: Mutex<()> = Mutex::new(());

struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            tracing::warn!(%error, "无法清理备份临时目录");
        }
    }
}

fn private_directory(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn validate_path(path: &Path, directory: bool) -> Result<Metadata> {
    let meta =
        fs::symlink_metadata(path).with_context(|| format!("无法读取 {}", path.display()))?;
    if directory {
        ensure!(meta.is_dir(), "备份目录不安全：{}", path.display());
    } else {
        ensure!(meta.is_file(), "备份只接受常规文件：{}", path.display());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(meta.nlink() == 1, "备份拒绝硬链接：{}", path.display());
        }
    }
    Ok(meta)
}

fn validate_ancestors(path: &Path) -> Result<()> {
    for ancestor in path
        .ancestors()
        .skip(1)
        .filter(|path| !path.as_os_str().is_empty())
    {
        validate_path(ancestor, true)?;
    }
    Ok(())
}

pub(crate) fn secure_open(path: &Path) -> Result<File> {
    let expected = validate_path(path, false)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let actual = file.metadata()?;
    ensure!(actual.is_file(), "备份只接受常规文件：{}", path.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            actual.nlink() == 1 && actual.ino() == expected.ino() && actual.dev() == expected.dev(),
            "文件在备份时发生替换：{}",
            path.display()
        );
    }
    let _ = expected;
    Ok(file)
}

fn snapshot_database(source: &Path, destination: &Path) -> Result<()> {
    validate_path(source, false)?;
    for suffix in ["checkin.db-wal", "checkin.db-shm", "checkin.db-journal"] {
        let sidecar = source.with_file_name(suffix);
        match fs::symlink_metadata(&sidecar) {
            Ok(_) => {
                validate_path(&sidecar, false)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    let source = Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    source.busy_timeout(Duration::from_secs(1))?;
    let mut destination = Connection::open(destination)?;
    destination.execute_batch("PRAGMA cache_size = -256")?;
    let backup = Backup::new(&source, &mut destination)?;
    let start = Instant::now();
    loop {
        if matches!(backup.step(128)?, StepResult::Done) {
            return Ok(());
        }
        ensure!(
            start.elapsed() < Duration::from_secs(60),
            "SQLite 在线备份超时"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn append_file<W: io::Write>(archive: &mut Builder<W>, path: &Path, name: &Path) -> Result<()> {
    let file = secure_open(path)?;
    let meta = file.metadata()?;
    let mut header = Header::new_gnu();
    header.set_metadata(&meta);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        header.set_mode(meta.permissions().mode() & 0o777);
    }
    let mut input = file.take(meta.len());
    archive.append_data(&mut header, name, &mut input)?;
    ensure!(input.limit() == 0, "文件在备份时缩短：{}", path.display());
    Ok(())
}

fn append_directory<W: io::Write>(archive: &mut Builder<W>, name: &Path) -> Result<()> {
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::Directory);
    header.set_mode(0o700);
    header.set_size(0);
    archive.append_data(&mut header, name, io::empty())?;
    Ok(())
}

fn append_tree<W: io::Write>(
    archive: &mut Builder<W>,
    path: &Path,
    name: &Path,
    data_root: &Path,
    snapshot: &Path,
    backups: &Path,
) -> Result<()> {
    validate_path(path, true)?;
    append_directory(archive, name)?;
    if path == data_root {
        append_file(archive, snapshot, &name.join(DATABASE))?;
        append_file(archive, &path.join(SECRETS), &name.join(SECRETS))?;
    }
    for child in fs::read_dir(path)? {
        let child = child?;
        let source = child.path();
        let file_name = child.file_name();
        let entry_name = name.join(&file_name);
        let kind = child.file_type()?;
        if source == backups || (path == data_root && file_name == "task-backups") {
            continue;
        }
        ensure!(!kind.is_symlink(), "备份拒绝符号链接：{}", source.display());
        if path == data_root {
            match file_name.to_str() {
                Some(
                    DATABASE | SECRETS | "checkin.db-wal" | "checkin.db-shm" | "checkin.db-journal",
                ) => continue,
                _ => {}
            }
        }
        if kind.is_dir() {
            append_tree(archive, &source, &entry_name, data_root, snapshot, backups)?;
        } else {
            append_file(archive, &source, &entry_name)?;
        }
    }
    Ok(())
}

fn backup_name(name: &str) -> bool {
    name.strip_prefix(BACKUP_PREFIX)
        .and_then(|name| name.strip_suffix(BACKUP_SUFFIX))
        .and_then(|name| name.split_once('-'))
        .is_some_and(|(time, random)| {
            time.len() == 20
                && time.bytes().all(|byte| byte.is_ascii_digit())
                && random.len() == 32
                && random
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        })
}

fn prune(directory: &Path, latest: &Path, mode: &str, keep: u32) -> Result<()> {
    let mut archives = Vec::new();
    let now = SystemTime::now();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if path == latest
            || !entry.file_name().to_str().is_some_and(backup_name)
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid takes no arguments.
            if meta.uid() != unsafe { libc::geteuid() }
                || meta.nlink() != 1
                || meta.mode() & 0o7777 != 0o600
            {
                continue;
            }
        }
        if mode == "days" {
            let age = now.duration_since(meta.modified()?).unwrap_or_default();
            if age >= Duration::from_secs(u64::from(keep) * 86400) {
                fs::remove_file(path)?;
            }
        } else {
            archives.push(path);
        }
    }
    if mode == "count" {
        archives.sort_unstable_by(|a, b| b.cmp(a));
        for old in archives.into_iter().skip((keep - 1) as usize) {
            fs::remove_file(old)?;
        }
    }
    Ok(())
}

pub fn create(
    config_path: &Path,
    data: &Path,
    plugins: &Path,
    mode: &str,
    keep: u32,
) -> Result<PathBuf> {
    ensure!(
        matches!(mode, "count" | "days") && keep > 0,
        "备份保留策略无效"
    );
    let _lock = BACKUP_LOCK
        .lock()
        .map_err(|_| anyhow::anyhow!("备份锁异常"))?;
    validate_ancestors(config_path)?;
    validate_ancestors(data)?;
    validate_ancestors(plugins)?;
    validate_path(config_path, false)?;
    validate_path(data, true)?;
    let data = data.canonicalize()?;
    ensure!(
        validate_path(&data.join(SECRETS), false)?.len() == 32,
        "无效的 secrets.key"
    );
    let backups = data.join(BACKUPS);
    match private_directory(&backups) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let meta = validate_path(&backups, true)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid takes no arguments.
        ensure!(
            meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o7777 == 0o700,
            "备份目录须由服务账户持有且权限为 0700"
        );
    }
    let _ = meta;
    let stamp = chrono::Utc::now().timestamp_micros();
    let name = format!(
        "{BACKUP_PREFIX}{stamp:020}-{:032x}{BACKUP_SUFFIX}",
        rand::random::<u128>()
    );
    let published = backups.join(&name);
    let temporary = backups.join(format!(".{name}.tmp"));
    private_directory(&temporary)?;
    let staging = Staging(temporary);

    let snapshot = staging.0.join(DATABASE);
    snapshot_database(&data.join(DATABASE), &snapshot)?;
    let temporary_archive = staging.0.join("archive");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&temporary_archive)?;
    let mut archive = Builder::new(GzEncoder::new(file, Compression::best()));
    append_file(&mut archive, config_path, Path::new("config.toml"))?;
    append_tree(
        &mut archive,
        &data,
        Path::new("data"),
        &data,
        &snapshot,
        &backups,
    )?;
    match fs::symlink_metadata(plugins) {
        Ok(meta) => {
            ensure!(meta.is_dir(), "插件目录不安全：{}", plugins.display());
            let plugins = plugins.canonicalize()?;
            ensure!(!plugins.starts_with(&backups), "插件目录不得位于备份目录内");
            append_tree(
                &mut archive,
                &plugins,
                Path::new("plugins"),
                &data,
                &snapshot,
                &backups,
            )?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let db = Connection::open_with_flags(
                &snapshot,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )?;
            let has_tasks: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_type = 'js')",
                [],
                |row| row.get(0),
            )?;
            ensure!(!has_tasks, "存在脚本任务，但插件目录缺失");
            append_directory(&mut archive, Path::new("plugins"))?;
        }
        Err(error) => bail!("无法读取插件目录：{error}"),
    }
    archive.into_inner()?.finish()?.sync_all()?;
    fs::rename(&temporary_archive, &published)?;
    #[cfg(unix)]
    File::open(&backups)?.sync_all()?;
    prune(&backups, &published, mode, keep)?;
    Ok(published)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;

    struct Fixture {
        _db: Connection,
        root: Staging,
        config: PathBuf,
        data: PathBuf,
        plugins: PathBuf,
    }

    impl Fixture {
        fn new() -> Result<Self> {
            let root = Staging(std::env::temp_dir().canonicalize()?.join(format!(
                "checkin-backup-test-{:032x}",
                rand::random::<u128>()
            )));
            private_directory(&root.0)?;
            let config = root.0.join("config.toml");
            let data = root.0.join("data");
            let plugins = root.0.join("plugins");
            fs::create_dir(&data)?;
            fs::create_dir_all(plugins.join("scripts"))?;
            fs::write(&config, b"[global]\n")?;
            fs::write(data.join("vault.key"), b"key")?;
            fs::write(data.join(SECRETS), [42; 32])?;
            fs::write(plugins.join("scripts/task.js"), b"export const task = 1;")?;
            let db = Connection::open(data.join(DATABASE))?;
            db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE sample(id INTEGER); INSERT INTO sample VALUES (42);")?;
            ensure!(
                data.join("checkin.db-wal").is_file(),
                "expected a WAL fixture"
            );
            Ok(Self {
                root,
                config,
                data,
                plugins,
                _db: db,
            })
        }

        fn create(&self, mode: &str, keep: u32) -> Result<PathBuf> {
            create(&self.config, &self.data, &self.plugins, mode, keep)
        }
    }

    #[test]
    fn backs_up_live_wal_database_and_prunes_only_archives() -> Result<()> {
        let fixture = Fixture::new()?;
        let first = fixture.create("count", 2)?;
        let unrelated = fixture.data.join(BACKUPS).join("manual.tar.gz");
        fs::write(&unrelated, b"manual")?;
        let latest = fixture.create("count", 1)?;
        assert!(!first.exists());
        assert!(unrelated.exists());
        let extracted = fixture.root.0.join("extracted");
        tar::Archive::new(GzDecoder::new(File::open(latest)?)).unpack(&extracted)?;
        assert_eq!(fs::read(extracted.join("config.toml"))?, b"[global]\n");
        assert_eq!(fs::read(extracted.join("data/vault.key"))?, b"key");
        assert_eq!(fs::read(extracted.join("data").join(SECRETS))?, [42; 32]);
        assert!(extracted.join("plugins/scripts/task.js").is_file());
        assert!(!extracted.join("data/update-backups").exists());
        assert!(!extracted.join("data/checkin.db-wal").exists());
        let restored = Connection::open(extracted.join("data").join(DATABASE))?;
        assert_eq!(
            restored.query_row("SELECT id FROM sample", [], |row| row.get::<_, i64>(0))?,
            42
        );
        Ok(())
    }

    #[test]
    fn prunes_by_age_and_preserves_new_backup() -> Result<()> {
        let fixture = Fixture::new()?;
        let old = fixture.create("days", 1)?;
        File::options()
            .write(true)
            .open(&old)?
            .set_modified(SystemTime::now() - Duration::from_secs(86401))?;
        let latest = fixture.create("days", 1)?;
        assert!(!old.exists());
        assert!(latest.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_links_and_cleans_failed_staging() -> Result<()> {
        let fixture = Fixture::new()?;
        let source = fixture.plugins.join("link.js");
        std::os::unix::fs::symlink(&fixture.config, &source)?;
        assert!(fixture.create("count", 1).is_err());
        assert_eq!(fs::read_dir(fixture.data.join(BACKUPS))?.count(), 0);
        fs::remove_file(&source)?;
        fs::hard_link(&fixture.config, &source)?;
        assert!(fixture.create("count", 1).is_err());
        assert_eq!(fs::read_dir(fixture.data.join(BACKUPS))?.count(), 0);
        Ok(())
    }
}

/// Scheduled archives and updater archives have independent retention domains.
pub(crate) fn private_path(base: &Path, relative: &str) -> Result<PathBuf> {
    validate_ancestors(base)?;
    validate_path(base, true)?;
    let mut dir = base.to_owned();
    for part in std::iter::once("task-backups").chain(relative.split('/').filter(|s| !s.is_empty()))
    {
        ensure!(
            matches!(
                Path::new(part).components().next(),
                Some(std::path::Component::Normal(_))
            ) && !part.contains(['\\', ':']),
            "非法目录"
        );
        dir.push(part);
        match private_directory(&dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        let _meta = validate_path(&dir, true)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                _meta.mode() & 0o077 == 0 && _meta.uid() == unsafe { libc::geteuid() },
                "备份目录权限须为 0700"
            );
        }
    }
    Ok(dir)
}

pub(crate) fn scheduled(
    config: &Path,
    data: &Path,
    plugins: &Path,
    dir: &Path,
    modules: &[String],
    level: u32,
    zstd: bool,
) -> Result<()> {
    let _guard = BACKUP_LOCK
        .lock()
        .map_err(|_| anyhow::anyhow!("备份锁异常"))?;
    let file = File::create(dir.join("snapshot"))?;
    if zstd {
        let mut encoder = zstd::Encoder::new(file, level as i32)?;
        encoder.window_log(20)?;
        encoder.include_checksum(true)?;
        scheduled_tar(config, data, plugins, dir, modules, &mut encoder)?;
        encoder.finish()?.sync_all()?;
    } else {
        let mut encoder = GzEncoder::new(file, Compression::new(level));
        scheduled_tar(config, data, plugins, dir, modules, &mut encoder)?;
        encoder.finish()?.sync_all()?;
    }
    Ok(())
}

fn scheduled_tar(
    config: &Path,
    data: &Path,
    plugins: &Path,
    dir: &Path,
    modules: &[String],
    writer: &mut dyn io::Write,
) -> Result<()> {
    let has = |k: &str| modules.iter().any(|s| s == k);
    let mut archive = Builder::new(writer);
    let manifest = serde_json::to_vec(
        &serde_json::json!({"version":env!("CARGO_PKG_VERSION"),"modules":modules,"created":chrono::Utc::now().to_rfc3339()}),
    )?;
    let mut h = Header::new_gnu();
    h.set_size(manifest.len() as u64);
    h.set_mode(0o600);
    archive.append_data(&mut h, "manifest.json", &manifest[..])?;
    if has("config") {
        validate_ancestors(config)?;
        append_file(&mut archive, config, Path::new("config.toml"))?;
    }
    if modules
        .iter()
        .any(|s| !matches!(s.as_str(), "config" | "plugins"))
    {
        let snapshot = dir.join(DATABASE);
        snapshot_database(&data.join(DATABASE), &snapshot)?;
        {
            let db = Connection::open(&snapshot)?;
            db.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON; PRAGMA cache_size=-256; BEGIN;")?;
            for (table, key) in [
                ("tasks", "tasks"),
                ("env_vars", "env"),
                ("plugin_kv", "cache"),
                ("subscriptions", "subscriptions"),
                ("subscription_script_grants", "subscriptions"),
                ("subscription_script_history", "subscriptions"),
                ("subscription_legacy_grants", "subscriptions"),
                ("subscription_pending_review", "subscriptions"),
                ("login_logs", "login_logs"),
                ("run_logs", "logs"),
            ] {
                if !has(key)
                    && db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                        [table],
                        |row| row.get::<_, bool>(0),
                    )?
                {
                    db.execute(&format!("DELETE FROM {table}"), [])?;
                }
            }
            db.execute("DELETE FROM settings WHERE NOT ((?1 AND key IN ('auth_username','auth_password_hash','auth_login_alerts')) OR (?2 AND key='notify') OR (?3 AND key IN ('github_proxy','update_policy')))",rusqlite::params![has("admin"),has("notify"),has("config")])?;
            db.execute_batch("COMMIT; VACUUM;")?;
            ensure!(
                db.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))? == "ok",
                "数据库快照验证失败"
            );
        }
        ensure!(
            validate_path(&data.join(SECRETS), false)?.len() == 32,
            "缺少恢复密钥"
        );
        append_directory(&mut archive, Path::new("data"))?;
        append_file(&mut archive, &snapshot, Path::new("data/checkin.db"))?;
        append_file(
            &mut archive,
            &data.join(SECRETS),
            Path::new("data/secrets.key"),
        )?;
        fs::remove_file(snapshot)?;
    }
    if has("plugins") {
        validate_ancestors(plugins)?;
        validate_path(plugins, true)?;
        let plugins = plugins.canonicalize()?;
        let data = data.canonicalize()?;
        ensure!(
            !data.starts_with(&plugins)
                && !plugins.starts_with(data.join("task-backups"))
                && !plugins.starts_with(data.join(BACKUPS)),
            "插件目录与备份目录重叠"
        );
        append_tree(
            &mut archive,
            &plugins,
            Path::new("plugins"),
            &data,
            dir,
            &data.join(BACKUPS),
        )?;
    }
    archive.finish()?;
    Ok(())
}
