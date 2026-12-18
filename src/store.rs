use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct KvStore(Arc<Mutex<Connection>>);

impl KvStore {
    pub fn open(data_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(data_dir)?;
        let mut db = Connection::open(data_dir.join("checkin.db"))?;
        db.execute_batch(
            "PRAGMA cache_size=-96; PRAGMA synchronous=NORMAL;
            CREATE TABLE IF NOT EXISTS plugin_kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS store_migrations (name TEXT PRIMARY KEY);",
        )?;
        crate::vault::attach(&mut db, data_dir, true)?;
        let tx = db.transaction()?;
        if tx.execute(
            "INSERT OR IGNORE INTO store_migrations VALUES ('json-v1')",
            [],
        )? == 1
        {
            let path = data_dir.join("store.json");
            if path.try_exists()? {
                let values: HashMap<String, String> =
                    serde_json::from_reader(std::fs::File::open(path)?)
                        .context("无法导入 store.json，请检查备份")?;
                for (key, value) in values {
                    tx.execute(
                        "INSERT OR IGNORE INTO plugin_kv VALUES (?1, seal('kv:'||?1,?2))",
                        params![key, value],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(Self(Arc::new(Mutex::new(db))))
    }

    pub fn get(&self, namespace: &str, key: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .query_row(
                "SELECT unseal('kv:'||key,value) FROM plugin_kv WHERE key=?1",
                [format!("{namespace}:{key}")],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn set(&self, namespace: &str, key: &str, value: String) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO plugin_kv VALUES (?1, seal('kv:'||?1,?2))
            ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE unseal('kv:'||key,value)<>?2",
            params![format!("{namespace}:{key}"), value],
        )?;
        Ok(())
    }

    pub fn delete(&self, namespace: &str, key: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "DELETE FROM plugin_kv WHERE key=?1",
            [format!("{namespace}:{key}")],
        )?;
        Ok(())
    }
}

#[test]
fn legacy_store_import_is_once_only() {
    let dir = std::env::temp_dir().join(format!("checkin-kv-{}", rand::random::<u64>()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("store.json"), r#"{"demo:key":"old"}"#).unwrap();
    let store = KvStore::open(&dir).unwrap();
    assert_eq!(store.get("demo", "key").unwrap().as_deref(), Some("old"));
    store.delete("demo", "key").unwrap();
    drop(store);
    let store = KvStore::open(&dir).unwrap();
    assert!(store.get("demo", "key").unwrap().is_none());
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}
