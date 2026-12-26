//! Protect sensitive SQLite columns when a database copy leaves the device.
//! The service needs its key while running. This is not host-level isolation.
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use rand::{rngs::OsRng, RngCore};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use rusqlite::{functions::FunctionFlags, Connection, OptionalExtension, TransactionBehavior};
use std::{io::Write, path::Path, sync::Arc};

fn load_key(path: &Path, initialized: bool) -> Result<LessSafeKey> {
    if !initialized && !path.try_exists()? {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        let mut bytes = [0u8; 32];
        OsRng.try_fill_bytes(&mut bytes)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    let meta =
        std::fs::symlink_metadata(path).context("缺少 secrets.key，请恢复原密钥与配套数据库")?;
    ensure!(meta.is_file() && meta.len() == 32, "无效的 secrets.key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "请将 secrets.key 权限设为 0600"
        );
    }
    let bytes = std::fs::read(path)?;
    let key = UnboundKey::new(&AES_256_GCM, &bytes).map_err(|_| anyhow::anyhow!("密钥格式错误"))?;
    Ok(LessSafeKey::new(key))
}

fn invalid() -> rusqlite::Error {
    rusqlite::Error::UserFunctionError("凭证加解密失败，检查数据目录和密钥".into())
}

fn register(db: &Connection, key: Arc<LessSafeKey>) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DIRECTONLY;
    let encrypt = key.clone();
    db.create_scalar_function("seal", 2, flags, move |ctx| {
        let label = ctx.get::<String>(0)?;
        let Some(text) = ctx.get::<Option<String>>(1)? else {
            return Ok(None);
        };
        let mut bytes = text.into_bytes();
        let mut nonce = [0; 12];
        OsRng.try_fill_bytes(&mut nonce).map_err(|_| invalid())?;
        encrypt
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(label.as_bytes()),
                &mut bytes,
            )
            .map_err(|_| invalid())?;
        bytes.extend_from_slice(&nonce);
        Ok(Some(STANDARD.encode(bytes)))
    })?;
    db.create_scalar_function("unseal", 2, flags, move |ctx| {
        let label = ctx.get::<String>(0)?;
        let encoded = ctx.get::<String>(1)?;
        let mut bytes = STANDARD.decode(encoded).map_err(|_| invalid())?;
        let n = bytes.len().checked_sub(12).ok_or_else(invalid)?;
        let nonce = Nonce::try_assume_unique_for_key(&bytes[n..]).map_err(|_| invalid())?;
        let plain = key
            .open_in_place(nonce, Aad::from(label.as_bytes()), &mut bytes[..n])
            .map_err(|_| invalid())?;
        Ok(std::str::from_utf8(plain)
            .map_err(|_| invalid())?
            .to_owned())
    })?;
    Ok(())
}

pub fn read_update_retention(dir: &Path) -> Result<(String, u32)> {
    let db = Connection::open_with_flags(
        dir.join("checkin.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")?;
    let key = load_key(&dir.join("secrets.key"), true)?;
    register(&db, Arc::new(key))?;
    let value: Option<String> = db.query_row(
        "SELECT unseal('setting:update_policy', value) FROM settings WHERE key='update_policy'",
        [],
        |row| row.get(0),
    ).optional()?;
    #[derive(serde::Deserialize)]
    struct Retention {
        mode: String,
        keep: u32,
    }
    let Some(value) = value else { return Ok(("count".into(), 3)); };
    let policy: Retention = serde_json::from_str(&value)?;
    ensure!(
        matches!((policy.mode.as_str(), policy.keep), ("count", 1..=30) | ("days", 1..=365)),
        "备份保留策略无效"
    );
    Ok((policy.mode, policy.keep))
}

pub fn attach(db: &mut Connection, dir: &Path, kv: bool) -> Result<()> {
    db.execute_batch("PRAGMA secure_delete=ON; PRAGMA trusted_schema=OFF;")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS vault_version(
        scope TEXT PRIMARY KEY, proof TEXT NOT NULL)",
    )?;
    let initialized: bool =
        tx.query_row("SELECT EXISTS(SELECT 1 FROM vault_version)", [], |r| {
            r.get(0)
        })?;
    let key = load_key(&dir.join("secrets.key"), initialized)?;
    register(&tx, Arc::new(key))?;
    if initialized {
        let proof: String = tx
            .query_row(
                "SELECT unseal(scope,proof) FROM vault_version LIMIT 1",
                [],
                |r| r.get(0),
            )
            .context("密钥与数据库不匹配，已停止启动")?;
        ensure!(proof == "checkin-v1", "密钥校验失败");
    }
    let scope = if kv { "kv-v1" } else { "main-v1" };
    let existing = tx
        .query_row(
            "SELECT proof FROM vault_version WHERE scope=?1",
            [scope],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if existing.is_none() {
        if kv {
            tx.execute_batch("UPDATE plugin_kv SET value=seal('kv:'||key,value);")?;
        } else {
            tx.execute_batch(
                "UPDATE env_vars SET value=seal('env:'||name,value);
                UPDATE settings SET value=seal('setting:'||key,value);
                UPDATE run_logs SET summary=seal('summary:'||created_at,summary),
                                    output=seal('output:'||created_at,output);
                UPDATE login_logs SET username=seal('login:'||created_at,username),
                                      ip=seal('ip:'||created_at,ip);",
            )?;
        }
        tx.execute(
            "INSERT INTO vault_version VALUES(?1,seal(?1,'checkin-v1'))",
            [scope],
        )?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn credentials_require_the_original_key() {
        let dir = std::env::temp_dir().join(format!("hub-secrets-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let db = crate::db::Database::open(&dir).unwrap();
        let id = db
            .upsert_env(None, "TEST_KEY", Some("fixture-test-value"), "test", true)
            .unwrap();
        db.upsert_env(Some(id), "TEST_KEY", None, "changed", true)
            .unwrap();
        let rows = db.list_envs().unwrap();
        assert_eq!(rows[0].value, "fixture-test-value");
        assert!(!serde_json::to_string(&rows)
            .unwrap()
            .contains("fixture-test-value"));
        db.set_setting("notify", "fixture-config").unwrap();
        let kv = crate::store::KvStore::open(&dir).unwrap();
        kv.set("demo", "key", "fixture-cache".into()).unwrap();
        drop(kv);
        drop(db);
        let bytes = std::fs::read(dir.join("checkin.db")).unwrap();
        assert!(!bytes.windows(8).any(|s| s == b"fixture-"));
        let path = dir.join("secrets.key");
        let saved = std::fs::read(&path).unwrap();
        std::fs::write(&path, [0u8; 32]).unwrap();
        assert!(crate::db::Database::open(&dir).is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(crate::db::Database::open(&dir).is_err());
        assert!(!path.exists());
        std::fs::write(&path, saved).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let db = crate::db::Database::open(&dir).unwrap();
        assert_eq!(
            db.get_setting("notify").unwrap().as_deref(),
            Some("fixture-config")
        );
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

pub fn verify_backup(db: &Connection, dir: &Path) -> Result<()> {
    register(db, Arc::new(load_key(&dir.join("secrets.key"), true)?))?;
    let proof: String = db.query_row(
        "SELECT unseal(scope,proof) FROM vault_version LIMIT 1", [], |row| row.get(0),
    )?;
    ensure!(proof == "checkin-v1", "密钥与数据库不匹配");
    Ok(())
}
