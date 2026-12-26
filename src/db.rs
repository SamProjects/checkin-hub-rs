use crate::config::{AppConfig, NotifyConfig, TaskConfig, TaskType};
use anyhow::{Context, Result};
use chrono::{Duration, Utc, TimeZone};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbTask {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub task_type: String,
    pub plugin: Option<String>,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub cron: String,
    pub jitter_secs: i64,
    pub jitter_unit: String,
    pub timeout_secs: i64,
    pub labels: String,
    pub subscription_name: Option<String>,
    pub retry_cron: String,
    pub max_retries: i64,
    pub retry_count: i64,
    pub retry_at: Option<String>,
    pub retry_until: Option<String>,
    #[serde(skip)]
    pub retry_revision: i64,
    pub notify_success: bool,
    pub notify_failure: bool,
    pub last_run_at: Option<String>,
    #[serde(default)]
    pub next_run_at: Option<String>,
    #[serde(default)]
    pub active: bool,
    pub last_status: Option<String>,
    pub last_duration_ms: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbEnvVar {
    pub id: i64,
    pub name: String,
    #[serde(skip_serializing)]
    pub value: String,
    pub remark: String,
    pub enabled: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbSubscription {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub auto_add_cron: bool,
    #[serde(default)]
    pub auto_sync: bool,
    pub batch_size: i64,
    pub stagger_mins: i64,
    pub selected_plugins: Vec<String>,
    pub last_sync_at: Option<String>,
    pub last_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbLoginLog {
    pub id: i64,
    pub username: String,
    pub ip: String,
    pub ok: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbRunLog {
    pub id: i64,
    pub task_id: Option<i64>,
    pub task_name: String,
    pub ok: bool,
    pub duration_ms: i64,
    pub summary: String,
    pub output: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DashboardStats {
    pub total_tasks: i64,
    pub enabled_tasks: i64,
    pub disabled_tasks: i64,
    pub today_runs: i64,
    pub today_success: i64,
    pub today_failed: i64,
    pub success_rate: f64,
    pub avg_duration_ms: f64,
    pub trend_7d: Vec<DailyTrend>,
    pub top_duration: Vec<TopDurationItem>,
    pub top_runs: Vec<TopRunsItem>,
    pub label_stats: Vec<LabelStat>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DailyTrend {
    pub date: String,
    pub total: i64,
    pub success: i64,
    pub failed: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TopDurationItem {
    pub task_name: String,
    pub avg_ms: f64,
    pub max_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TopRunsItem {
    pub task_name: String,
    pub count: i64,
    pub avg_ms: f64,
    pub success_rate: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LabelStat {
    pub label: String,
    pub task_count: i64,
    pub today_runs: i64,
    pub success_rate: f64,
    pub avg_ms: f64,
}

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

impl Database {
    pub fn open(data_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(data_dir)
            .with_context(|| format!("failed to create data dir: {}", data_dir.display()))?;
        let db_path = data_dir.join("checkin.db");
        let mut conn = Connection::open(&db_path)
            .with_context(|| format!("failed to open sqlite db: {}", db_path.display()))?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA cache_size = -256;
            PRAGMA wal_autocheckpoint = 128;

            CREATE TABLE IF NOT EXISTS tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                enabled INTEGER NOT NULL DEFAULT 1,
                task_type TEXT NOT NULL DEFAULT 'js',
                plugin TEXT,
                command TEXT,
                args_json TEXT NOT NULL DEFAULT '[]',
                cron TEXT NOT NULL,
                jitter_secs INTEGER NOT NULL DEFAULT 0,
                timeout_secs INTEGER NOT NULL DEFAULT 60,
                labels TEXT NOT NULL DEFAULT '未分类',
                last_run_at TEXT,
                last_status TEXT,
                last_duration_ms INTEGER,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS env_vars (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                value TEXT NOT NULL,
                remark TEXT NOT NULL DEFAULT '',
                enabled INTEGER NOT NULL DEFAULT 1,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS subscriptions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                url TEXT NOT NULL UNIQUE,
                enabled INTEGER NOT NULL DEFAULT 1,
                last_sync_at TEXT,
                last_status TEXT
            );

            CREATE TABLE IF NOT EXISTS run_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id INTEGER,
                task_name TEXT NOT NULL,
                ok INTEGER NOT NULL,
                duration_ms INTEGER NOT NULL,
                summary TEXT NOT NULL,
                output TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_run_logs_created ON run_logs(created_at);
            CREATE INDEX IF NOT EXISTS idx_run_logs_task ON run_logs(task_name);

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS login_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                username TEXT NOT NULL,
                ip TEXT NOT NULL,
                ok INTEGER NOT NULL,
                created_at TEXT NOT NULL
            );
            ",
        )?;

        // Safe idempotent migrations for existing databases
        let _ = conn.execute("ALTER TABLE tasks ADD COLUMN jitter_unit TEXT NOT NULL DEFAULT 's'", []);
        let _ = conn.execute("ALTER TABLE tasks ADD COLUMN subscription_name TEXT", []);

        for (column, definition) in [
            ("retry_cron", "TEXT NOT NULL DEFAULT ''"),
            ("max_retries", "INTEGER NOT NULL DEFAULT 0"),
            ("retry_count", "INTEGER NOT NULL DEFAULT 0"),
            ("retry_at", "TEXT"),
            ("retry_until", "TEXT"),
            ("retry_revision", "INTEGER NOT NULL DEFAULT 0"),
            ("notify_success", "INTEGER NOT NULL DEFAULT 1"),
            ("notify_failure", "INTEGER NOT NULL DEFAULT 1"),
        ] {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name=?1)",
                [column],
                |row| row.get(0),
            )?;
            if !exists {
                conn.execute(&format!("ALTER TABLE tasks ADD COLUMN {column} {definition}"), [])?;
            }
        }
        let _ = conn.execute("ALTER TABLE subscriptions ADD COLUMN auto_sync INTEGER NOT NULL DEFAULT 0", []);
        let _ = conn.execute("ALTER TABLE subscriptions ADD COLUMN auto_add_cron INTEGER NOT NULL DEFAULT 1", []);
        let _ = conn.execute("ALTER TABLE subscriptions ADD COLUMN batch_size INTEGER NOT NULL DEFAULT 2", []);
        let _ = conn.execute("ALTER TABLE subscriptions ADD COLUMN stagger_mins INTEGER NOT NULL DEFAULT 15", []);
        let _ = conn.execute("ALTER TABLE subscriptions ADD COLUMN selected_plugins_json TEXT NOT NULL DEFAULT '[]'", []);

        migrate_subscription_script_grants(&mut conn)?;
        crate::vault::attach(&mut conn, data_dir, false)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Seed database from config.toml if tasks table is empty.
    pub fn seed_from_config(&self, cfg: &AppConfig) -> Result<()> {
        let count: i64 = {
            let conn = self.conn.lock().unwrap();
            conn.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))?
        };
        if count == 0 {
            for t in &cfg.tasks {
                self.upsert_task(
                    None,
                    &t.name,
                    t.enabled,
                    match t.task_type {
                        TaskType::Js => "js",
                        TaskType::Exec => "exec",
                    },
                    t.plugin.as_deref(),
                    t.command.as_deref(),
                    &t.args,
                    &t.cron,
                    t.jitter_secs.unwrap_or(cfg.global.default_jitter_secs) as i64,
                    "s",
                    t.timeout_secs.unwrap_or(cfg.global.timeout_secs) as i64,
                    "未分类",
                    None,
                    "",
                    0,
                    true,
                    true,
                )?;
            }
        }
        if self.get_setting("notify")?.is_none() {
            let json = serde_json::to_string(&cfg.notify)?;
            self.set_setting("notify", &json)?;
        }
        Ok(())
    }

    pub fn list_tasks(&self) -> Result<Vec<DbTask>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, enabled, task_type, plugin, command, args_json, cron, jitter_secs, jitter_unit, timeout_secs, labels, subscription_name, last_run_at, last_status, last_duration_ms, created_at, retry_cron, max_retries, retry_count, retry_at, retry_until, retry_revision, notify_success, notify_failure
             FROM tasks ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], Self::map_task)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn map_task(r: &rusqlite::Row<'_>) -> rusqlite::Result<DbTask> {
        let task_type: String = r.get(3)?;
        let args_json: String = r.get(6)?;
        let args = match serde_json::from_str(&args_json) {
            Ok(args) => args,
            Err(error) if task_type == "backup" => {
                return Err(rusqlite::Error::FromSqlConversionFailure(
                    6, rusqlite::types::Type::Text, Box::new(error),
                ));
            }
            Err(_) => Vec::new(),
        };
        Ok(DbTask {
            id: r.get(0)?,
            name: r.get(1)?,
            enabled: r.get::<_, i64>(2)? != 0,
            task_type,
            plugin: r.get(4)?,
            command: r.get(5)?,
            args,
            cron: r.get(7)?,
            jitter_secs: r.get(8)?,
            jitter_unit: r.get(9)?,
            timeout_secs: r.get(10)?,
            labels: r.get(11)?,
            subscription_name: r.get(12)?,
            last_run_at: r.get(13)?,
            next_run_at: None,
            active: false,
            last_status: r.get(14)?,
            last_duration_ms: r.get(15)?,
            created_at: r.get(16)?,
            retry_cron: r.get(17)?,
            max_retries: r.get(18)?,
            retry_count: r.get(19)?,
            retry_at: r.get(20)?,
            retry_until: r.get(21)?,
            retry_revision: r.get(22)?,
            notify_success: r.get(23)?,
            notify_failure: r.get(24)?,
        })
    }

    pub fn get_task(&self, id: i64) -> Result<Option<DbTask>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT id, name, enabled, task_type, plugin, command, args_json, cron, jitter_secs, jitter_unit, timeout_secs, labels, subscription_name, last_run_at, last_status, last_duration_ms, created_at, retry_cron, max_retries, retry_count, retry_at, retry_until, retry_revision, notify_success, notify_failure
             FROM tasks WHERE id = ?1", [id], Self::map_task
        ).optional()?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_task(
        &self,
        id: Option<i64>,
        name: &str,
        enabled: bool,
        task_type: &str,
        plugin: Option<&str>,
        command: Option<&str>,
        args: &[String],
        cron: &str,
        jitter_secs: i64,
        jitter_unit: &str,
        timeout_secs: i64,
        labels: &str,
        subscription_name: Option<&str>,
        retry_cron: &str,
        max_retries: i64,
        notify_success: bool,
        notify_failure: bool,
    ) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        let args_json = serde_json::to_string(args)?;
        crate::scheduler::CHANGED.notify_one();
        let labels = if labels.trim().is_empty() {
            "未分类"
        } else {
            labels.trim()
        };
        let unit = match jitter_unit {
            "m" | "h" => jitter_unit,
            _ => "s",
        };
        if let Some(id) = id {
            conn.execute(
                "UPDATE tasks SET name=?1, enabled=?2, task_type=?3, plugin=?4, command=?5, args_json=?6, cron=?7, jitter_secs=?8, jitter_unit=?9, timeout_secs=?10, labels=?11, subscription_name=?12, retry_cron=?13, max_retries=?14, notify_success=?15, notify_failure=?16, retry_count=0, retry_at=NULL, retry_until=NULL, retry_revision=retry_revision+1 WHERE id=?17",
                params![name, enabled as i64, task_type, plugin, command, args_json, cron, jitter_secs, unit, timeout_secs, labels, subscription_name, retry_cron, max_retries, notify_success, notify_failure, id],
            )?;
            Ok(id)
        } else {
            let conflict: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE name=?1 AND (task_type='backup' OR ?2='backup'))",
                params![name, task_type], |r| r.get(0),
            )?;
            anyhow::ensure!(!conflict, "备份任务名称不能与现有任务重复");
            let now = Utc::now().to_rfc3339();
            conn.execute(
                "INSERT INTO tasks (name, enabled, task_type, plugin, command, args_json, cron, jitter_secs, jitter_unit, timeout_secs, labels, subscription_name, created_at, retry_cron, max_retries, notify_success, notify_failure)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
                 ON CONFLICT(name) DO UPDATE SET plugin=excluded.plugin, cron=excluded.cron, jitter_secs=excluded.jitter_secs, jitter_unit=excluded.jitter_unit, subscription_name=excluded.subscription_name, retry_revision=retry_revision+1, retry_count=0, retry_at=NULL, retry_until=NULL",
                params![name, enabled as i64, task_type, plugin, command, args_json, cron, jitter_secs, unit, timeout_secs, labels, subscription_name, now, retry_cron, max_retries, notify_success, notify_failure],
            )?;
            Ok(conn.last_insert_rowid())
        }
    }

    pub fn insert_subscription_task(
        &self,
        name: &str,
        enabled: bool,
        task_type: &str,
        plugin: Option<&str>,
        command: Option<&str>,
        args: &[String],
        cron: &str,
        jitter_secs: i64,
        jitter_unit: &str,
        timeout_secs: i64,
        labels: &str,
        subscription_name: Option<&str>,
    ) -> Result<i64> {
        anyhow::ensure!(task_type != "backup", "订阅不能创建内置备份任务");
        let plugin = plugin.context("订阅任务必须指定插件")?;
        let subscription = subscription_name.context("订阅任务必须指定来源")?;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = tx
            .query_row(
                "SELECT id FROM tasks WHERE subscription_name = ?1 AND plugin = ?2 ORDER BY id LIMIT 1",
                params![subscription, plugin],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            tx.commit()?;
            return Ok(id);
        }

        let args_json = serde_json::to_string(args)?;
        let labels = labels.trim();
        let labels = if labels.is_empty() { "未分类" } else { labels };
        let unit = match jitter_unit {
            "m" | "h" => jitter_unit,
            _ => "s",
        };
        let now = Utc::now().to_rfc3339();
        let inserted = tx.execute(
            "INSERT INTO tasks (name, enabled, task_type, plugin, command, args_json, cron, jitter_secs, jitter_unit, timeout_secs, labels, subscription_name, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(name) DO NOTHING",
            params![name, enabled as i64, task_type, plugin, command, args_json, cron, jitter_secs, unit, timeout_secs, labels, subscription, now],
        )?;
        anyhow::ensure!(inserted == 1, "已有同名任务：{name}");
        let id = tx.last_insert_rowid();
        tx.commit()?;
        crate::scheduler::CHANGED.notify_one();
        Ok(id)
    }

    pub fn start_retry_cycle(
        &self,
        id: i64,
        revision: i64,
        until: Option<&str>,
    ) -> Result<Option<i64>> {
        let conn = self.conn.lock().unwrap();
        let updated = conn.execute(
            "UPDATE tasks SET retry_count=0, retry_at=NULL, retry_until=?3,
                 retry_revision=retry_revision+1
             WHERE id=?1 AND enabled=1 AND retry_revision=?2",
            params![id, revision, until],
        )?;
        Ok((updated == 1).then(|| revision + 1))
    }

    pub fn set_retry_at(&self, id: i64, revision: i64, at: Option<&str>) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let updated = conn.execute(
            "UPDATE tasks SET retry_at=?3, retry_revision=retry_revision+1
             WHERE id=?1 AND enabled=1 AND retry_revision=?2
             AND (?3 IS NULL OR (retry_count < max_retries
                  AND julianday(?3) < julianday(retry_until)))",
            params![id, revision, at],
        )?;
        Ok(updated == 1)
    }

    pub fn claim_retry(
        &self,
        id: i64,
        revision: i64,
        expected_at: &str,
        now: &str,
        next_at: Option<&str>,
    ) -> Result<Option<i64>> {
        let conn = self.conn.lock().unwrap();
        let updated = conn.execute(
            "UPDATE tasks SET retry_count=retry_count+1, retry_revision=retry_revision+1,
                 retry_at=CASE WHEN retry_count+1 < max_retries
                     AND julianday(?5) > julianday(?4)
                     AND julianday(?5) < julianday(retry_until)
                     THEN ?5 END
             WHERE id=?1 AND enabled=1 AND retry_revision=?2 AND retry_at=?3
               AND retry_count < max_retries
               AND julianday(?3) <= julianday(?4)
               AND julianday(?4) < julianday(retry_until)",
            params![id, revision, expected_at, now, next_at],
        )?;
        Ok((updated == 1).then(|| revision + 1))
    }

    pub fn set_task_enabled(&self, id: i64, enabled: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE tasks SET enabled = ?1, retry_count=0, retry_at=NULL, retry_until=NULL, retry_revision=retry_revision+1 WHERE id = ?2",
            params![enabled as i64, id],
        )?;
        crate::scheduler::CHANGED.notify_one();
        Ok(())
    }

    pub fn delete_task(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
        crate::scheduler::CHANGED.notify_one();
        Ok(())
    }

    pub fn prune_logs(&self, limit: usize) -> Result<()> {
        if limit == 0 { return Ok(()); }
        let limit = i64::try_from(limit)?;
        let conn = self.conn.lock().unwrap();
        for table in ["run_logs", "login_logs"] {
            conn.execute(&format!("DELETE FROM {table} WHERE id <=
                (SELECT id FROM {table} ORDER BY id DESC LIMIT 1 OFFSET ?1)"), [limit])?;
        }
        Ok(())
    }

    pub fn record_run(
        &self,
        task_id: Option<i64>,
        task_name: &str,
        ok: bool,
        duration_ms: i64,
        summary: &str,
        output: &str,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO run_logs (task_id, task_name, ok, duration_ms, summary, output, created_at)
             VALUES (?1, ?2, ?3, ?4, seal('summary:'||?7,?5), seal('output:'||?7,?6), ?7)",
            params![task_id, task_name, ok as i64, duration_ms, summary, output, now],
        )?;
        let status = if ok { "ok" } else { "fail" };
        if let Some(tid) = task_id {
            conn.execute(
                "UPDATE tasks SET last_run_at=?1, last_status=?2, last_duration_ms=?3, retry_count=CASE WHEN ?5 THEN 0 ELSE retry_count END, retry_at=CASE WHEN ?5 THEN NULL ELSE retry_at END, retry_until=CASE WHEN ?5 THEN NULL ELSE retry_until END, retry_revision=retry_revision+?5 WHERE id=?4",
                params![now, status, duration_ms, tid, ok as i64],
            )?;
        } else {
            conn.execute(
                "UPDATE tasks SET last_run_at=?1, last_status=?2, last_duration_ms=?3, retry_count=CASE WHEN ?5 THEN 0 ELSE retry_count END, retry_at=CASE WHEN ?5 THEN NULL ELSE retry_at END, retry_until=CASE WHEN ?5 THEN NULL ELSE retry_until END, retry_revision=retry_revision+?5 WHERE name=?4",
                params![now, status, duration_ms, task_name, ok as i64],
            )?;
        }
        if ok {
            crate::scheduler::CHANGED.notify_one();
        }
        Ok(())
    }

    pub fn list_logs(&self, task_name: Option<&str>, limit: i64) -> Result<Vec<DbRunLog>> {
        let conn = self.conn.lock().unwrap();
        let mut logs = Vec::new();
        if let Some(name) = task_name {
            let mut stmt = conn.prepare(
                "SELECT id, task_id, task_name, ok, duration_ms, unseal('summary:'||created_at,summary),
                 unseal('output:'||created_at,output), created_at
                 FROM run_logs WHERE task_name = ?1 ORDER BY id DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![name, limit], map_log)?;
            logs.extend(rows.collect::<rusqlite::Result<Vec<_>>>()?);
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, task_id, task_name, ok, duration_ms, unseal('summary:'||created_at,summary),
                 unseal('output:'||created_at,output), created_at
                 FROM run_logs ORDER BY id DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit], map_log)?;
            logs.extend(rows.collect::<rusqlite::Result<Vec<_>>>()?);
        }
        Ok(logs)
    }

    pub fn list_envs(&self) -> Result<Vec<DbEnvVar>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, unseal('env:'||name,value), remark, enabled, updated_at FROM env_vars ORDER BY name ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(DbEnvVar {
                id: r.get(0)?,
                name: r.get(1)?,
                value: r.get(2)?,
                remark: r.get(3)?,
                enabled: r.get::<_, i64>(4)? != 0,
                updated_at: r.get(5)?,
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    /// Return enabled environment variables as a map (multiple entries with the same name are joined with `&`, matching Qinglong convention).
    pub fn enabled_env_map(&self) -> Result<HashMap<String, String>> {
        let envs = self.list_envs()?;
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        for e in envs.into_iter().filter(|e| e.enabled) {
            map.entry(e.name).or_default().push(e.value);
        }
        Ok(map
            .into_iter()
            .map(|(k, v)| (k, v.join("&")))
            .collect())
    }

    pub fn upsert_env(
        &self,
        id: Option<i64>,
        name: &str,
        value: Option<&str>,
        remark: &str,
        enabled: bool,
    ) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        if let Some(id) = id {
            let changed = conn.execute(
                "UPDATE env_vars SET name=?1, value=COALESCE(seal('env:'||?1,?2),value), remark=?3, enabled=?4, updated_at=?5
                 WHERE id=?6 AND (name=?1 OR ?2 IS NOT NULL)",
                params![name, value, remark, enabled as i64, now, id],
            )?;
            anyhow::ensure!(changed == 1, "变量不存在或重命名时未重新提供凭证");
            Ok(id)
        } else {
            let value = value.context("请输入变量值")?;
            conn.execute(
                "INSERT INTO env_vars (name, value, remark, enabled, updated_at) VALUES (?1, seal('env:'||?1,?2), ?3, ?4, ?5)",
                params![name, value, remark, enabled as i64, now],
            )?;
            Ok(conn.last_insert_rowid())
        }
    }

    pub fn delete_env(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM env_vars WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn list_subscriptions(&self) -> Result<Vec<DbSubscription>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, url, enabled, auto_add_cron, batch_size, stagger_mins, selected_plugins_json, last_sync_at, last_status, auto_sync FROM subscriptions ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let sel_json: String = r.get(7)?;
            let selected_plugins: Vec<String> = serde_json::from_str(&sel_json).unwrap_or_default();
            Ok(DbSubscription {
                id: r.get(0)?,
                name: r.get(1)?,
                url: r.get(2)?,
                enabled: r.get::<_, i64>(3)? != 0,
                auto_add_cron: r.get::<_, i64>(4)? != 0,
                batch_size: r.get(5)?,
                stagger_mins: r.get(6)?,
                selected_plugins,
                last_sync_at: r.get(8)?,
                last_status: r.get(9)?,
                auto_sync: r.get::<_, i64>(10)? != 0,
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_subscription(
        &self,
        id: Option<i64>,
        name: &str,
        url: &str,
        enabled: bool,
        auto_add_cron: bool,
        batch_size: i64,
        stagger_mins: i64,
        selected_plugins: &[String],
        auto_sync: Option<bool>,
    ) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        let batch_size = batch_size.max(1);
        let stagger_mins = stagger_mins.max(0);
        let sel_json = serde_json::to_string(selected_plugins)?;
        if let Some(id) = id {
            conn.execute(
                "UPDATE subscriptions SET name=?1, url=?2, enabled=?3, auto_add_cron=?4, batch_size=?5, stagger_mins=?6, selected_plugins_json=?7, auto_sync=COALESCE(?8, auto_sync) WHERE id=?9",
                params![name, url, enabled as i64, auto_add_cron as i64, batch_size, stagger_mins, sel_json, auto_sync.map(i64::from), id],
            )?;
            Ok(id)
        } else {
            conn.execute(
                "INSERT INTO subscriptions (name, url, enabled, auto_add_cron, batch_size, stagger_mins, selected_plugins_json, auto_sync) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![name, url, enabled as i64, auto_add_cron as i64, batch_size, stagger_mins, sel_json, i64::from(auto_sync.unwrap_or_default())],
            )?;
            Ok(conn.last_insert_rowid())
        }
    }

    pub fn record_login(&self, username: &str, ip: &str, ok: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO login_logs (username, ip, ok, created_at)
             VALUES (seal('login:'||?4,?1), seal('ip:'||?4,?2), ?3, ?4)",
            params![username, ip, ok as i64, now],
        )?;
        Ok(())
    }

    pub fn list_login_logs(&self, limit: i64) -> Result<Vec<DbLoginLog>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, unseal('login:'||created_at,username), unseal('ip:'||created_at,ip), ok, created_at FROM login_logs ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], |r| {
            Ok(DbLoginLog {
                id: r.get(0)?,
                username: r.get(1)?,
                ip: r.get(2)?,
                ok: r.get::<_, i64>(3)? != 0,
                created_at: r.get(4)?,
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn load_subscription_script_grants(
        &self,
        id: i64,
        url: &str,
    ) -> Result<Vec<(String, String, Vec<String>)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT g.path, g.script_url, g.domains_json
             FROM subscription_script_grants g JOIN subscriptions s ON s.id = g.subscription_id
             WHERE s.id = ?1 AND s.url = ?2 AND g.subscription_url = s.url",
        )?;
        let rows = stmt.query_map(params![id, url], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        rows.map(|row| {
            let (path, script_url, domains) = row?;
            Ok((path, script_url, serde_json::from_str(&domains)?))
        })
        .collect()
    }

    pub fn save_subscription_script_grants(
        &self,
        id: i64,
        url: &str,
        grants: &[(String, String, Vec<String>)],
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM subscriptions WHERE id = ?1 AND url = ?2)",
            params![id, url],
            |row| row.get(0),
        )?;
        anyhow::ensure!(current, "订阅来源已变更");
        for (path, script_url, domains) in grants {
            let mut domains = domains.clone();
            domains.sort_unstable();
            domains.dedup();
            tx.execute(
                "INSERT OR IGNORE INTO subscription_script_history (path) VALUES (?1)",
                [path],
            )?;
            tx.execute(
                "INSERT INTO subscription_script_grants
                     (path, subscription_id, subscription_url, script_url, domains_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(path) DO UPDATE SET subscription_id = excluded.subscription_id,
                     subscription_url = excluded.subscription_url, script_url = excluded.script_url,
                     domains_json = excluded.domains_json",
                params![path, id, url, script_url, serde_json::to_string(&domains)?],
            )?;
        }
        tx.execute("DELETE FROM subscription_legacy_grants WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn may_use_legacy_subscription_scripts(&self, id: i64, url: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM subscription_legacy_grants g
             JOIN subscriptions s ON g.id = s.id AND g.url = s.url
             WHERE g.id = ?1 AND g.url = ?2)",
            params![id, url],
            |row| row.get(0),
        )?)
    }

    /// Whether a path has been bound or explicitly changed since migration.
    pub fn subscription_script_has_grant(&self, path: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM subscription_script_history WHERE path = ?1)",
            [path],
            |row| row.get(0),
        )?)
    }

    pub fn clear_subscription_script_grant(&self, path: &str) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO subscription_script_history (path) VALUES (?1)",
            [path],
        )?;
        tx.execute(
            "DELETE FROM subscription_script_grants WHERE path = ?1",
            [path],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_subscription_pending(
        &self,
        id: i64,
        fingerprint: &str,
        status: &str,
    ) -> Result<bool> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "INSERT INTO subscription_pending_review (id, fingerprint)
             SELECT id, ?2 FROM subscriptions WHERE id = ?1
             ON CONFLICT(id) DO UPDATE SET fingerprint = excluded.fingerprint
             WHERE fingerprint <> excluded.fingerprint",
            params![id, fingerprint],
        )?;
        tx.execute(
            "UPDATE subscriptions SET last_status = ?1, last_sync_at = ?2 WHERE id = ?3",
            params![status, Utc::now().to_rfc3339(), id],
        )?;
        tx.commit()?;
        Ok(changed != 0)
    }

    pub fn clear_subscription_pending(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM subscription_pending_review WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }

    pub fn update_subscription_sync(&self, id: i64, status: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE subscriptions SET last_sync_at=?1, last_status=?2 WHERE id=?3",
            params![now, status, id],
        )?;
        Ok(())
    }

    pub fn delete_subscription(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM subscriptions WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT unseal('setting:'||key,value) FROM settings WHERE key = ?1")?;
        let mut rows = stmt.query(params![key])?;
        if let Some(row) = rows.next()? {
            Ok(Some(row.get(0)?))
        } else {
            Ok(None)
        }
    }

    pub fn save_admin(&self, user: &str, hash: &str, secret: &str, initial: bool) -> Result<()> {
        let mut db = self.conn.lock().unwrap();
        let tx = db.transaction()?;
        if initial {
            tx.execute("INSERT INTO settings (key,value) VALUES ('auth_password_hash',seal('setting:auth_password_hash',?1))", [hash])?;
        }
        for (key, value) in [("auth_username", user), ("auth_password_hash", hash), ("auth_secret", secret)] {
            tx.execute("INSERT OR REPLACE INTO settings (key,value) VALUES (?1,seal('setting:'||?1,?2))", [key,value])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, seal('setting:'||?1,?2))
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_notify_config(&self, fallback: &NotifyConfig) -> NotifyConfig {
        self.get_setting("notify")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| fallback.clone())
    }

    pub fn dashboard_stats(&self, tz: chrono_tz::Tz) -> Result<DashboardStats> {
        let tasks = self.list_tasks()?;
        let total_tasks = tasks.len() as i64;
        let enabled_tasks = tasks.iter().filter(|t| t.enabled).count() as i64;
        let disabled_tasks = total_tasks - enabled_tasks;

        let conn = self.conn.lock().unwrap();
        let today = Utc::now().with_timezone(&tz).date_naive();
        let boundary = |date: chrono::NaiveDate| -> Result<String> {
            let midnight = date.and_time(chrono::NaiveTime::MIN);
            let start = (0..=1440).find_map(|minute| {
                tz.from_local_datetime(&(midnight + Duration::minutes(minute))).earliest()
            }).context("invalid day boundary")?;
            Ok(start.with_timezone(&Utc).format("%Y-%m-%dT%H:%M:%S").to_string())
        };
        let start = boundary(today)?;
        let end = boundary(today + Duration::days(1))?;

        let (today_runs, today_success, avg_duration_ms): (i64, i64, f64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(ok), 0), COALESCE(AVG(duration_ms), 0.0)
             FROM run_logs WHERE created_at >= ?1 AND created_at < ?2",
            params![start, end],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let today_failed = today_runs - today_success;
        let success_rate = if today_runs > 0 {
            (today_success as f64 / today_runs as f64) * 100.0
        } else {
            100.0
        };

        // 7-day trend
        let mut trend_7d = Vec::with_capacity(7);
        for days_ago in (0..7).rev() {
            let day = today - Duration::days(days_ago);
            let short = day.format("%m-%d").to_string();
            let (total, success): (i64, i64) = conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(ok), 0) FROM run_logs WHERE created_at >= ?1 AND created_at < ?2",
                params![boundary(day)?, boundary(day + Duration::days(1))?],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            trend_7d.push(DailyTrend {
                date: short,
                total,
                success,
                failed: total - success,
            });
        }

        // Top 5 duration today
        let mut stmt = conn.prepare(
            "SELECT task_name, AVG(duration_ms) as avg_ms, MAX(duration_ms) as max_ms
             FROM run_logs WHERE created_at >= ?1 AND created_at < ?2
             GROUP BY task_name ORDER BY avg_ms DESC LIMIT 5",
        )?;
        let top_duration: Vec<TopDurationItem> = stmt
            .query_map(params![start, end], |r| {
                Ok(TopDurationItem {
                    task_name: r.get(0)?,
                    avg_ms: r.get(1)?,
                    max_ms: r.get(2)?,
                })
            })?
            .filter_map(|r| r.ok())
            .collect();

        // Top 5 runs today
        let mut stmt = conn.prepare(
            "SELECT task_name, COUNT(*) as cnt, AVG(duration_ms) as avg_ms, (CAST(SUM(ok) AS REAL) / COUNT(*)) * 100.0
             FROM run_logs WHERE created_at >= ?1 AND created_at < ?2
             GROUP BY task_name ORDER BY cnt DESC LIMIT 5",
        )?;
        let top_runs: Vec<TopRunsItem> = stmt
            .query_map(params![start, end], |r| {
                Ok(TopRunsItem {
                    task_name: r.get(0)?,
                    count: r.get(1)?,
                    avg_ms: r.get(2)?,
                    success_rate: r.get(3)?,
                })
            })?
            .filter_map(|r| r.ok())
            .collect();

        // Label stats
        let mut label_map: HashMap<String, Vec<String>> = HashMap::new();
        for t in &tasks {
            let lbl = if t.labels.trim().is_empty() {
                "未分类".to_string()
            } else {
                t.labels.clone()
            };
            label_map.entry(lbl).or_default().push(t.name.clone());
        }
        let mut label_stats = Vec::new();
        for (label, names) in label_map {
            let task_count = names.len() as i64;
            let mut runs_sum = 0i64;
            let mut ok_sum = 0i64;
            let mut dur_sum = 0.0f64;
            for name in &names {
                if let Ok((c, o, d)) = conn.query_row(
                    "SELECT COUNT(*), COALESCE(SUM(ok), 0), COALESCE(SUM(duration_ms), 0.0)
                     FROM run_logs WHERE task_name = ?1 AND created_at >= ?2 AND created_at < ?3",
                    params![name, start, end],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, f64>(2)?)),
                ) {
                    runs_sum += c;
                    ok_sum += o;
                    dur_sum += d;
                }
            }
            label_stats.push(LabelStat {
                label,
                task_count,
                today_runs: runs_sum,
                success_rate: if runs_sum > 0 {
                    (ok_sum as f64 / runs_sum as f64) * 100.0
                } else {
                    100.0
                },
                avg_ms: if runs_sum > 0 {
                    dur_sum / runs_sum as f64
                } else {
                    0.0
                },
            });
        }
        label_stats.sort_by(|a, b| b.task_count.cmp(&a.task_count));

        Ok(DashboardStats {
            total_tasks,
            enabled_tasks,
            disabled_tasks,
            today_runs,
            today_success,
            today_failed,
            success_rate,
            avg_duration_ms,
            trend_7d,
            top_duration,
            top_runs,
            label_stats,
        })
    }
}

impl DbTask {
    pub fn to_task_config(&self, cfg: &AppConfig) -> TaskConfig {
        // Keep credentials out of the database and the task list API.
        let source = cfg.tasks.iter().find(|t| t.name == self.name
            && t.plugin == self.plugin && t.command == self.command
            && matches!((&t.task_type, self.task_type.as_str()),
                        (TaskType::Js, "js") | (TaskType::Exec, "exec")));
        TaskConfig {
            name: self.name.clone(),
            enabled: self.enabled,
            task_type: if self.task_type == "exec" {
                TaskType::Exec
            } else {
                TaskType::Js
            },
            plugin: self.plugin.clone(),
            command: if self.task_type == "exec"
                && cfg.permits_exec(&self.name, self.command.as_deref(), &self.args) {
                self.command.clone()
            } else {
                None
            },
            args: self.args.clone(),
            workdir: source.and_then(|t| t.workdir.clone()),
            cron: self.cron.clone(),
            jitter_secs: Some(self.jitter_secs.max(0) as u64),
            timeout_secs: Some(self.timeout_secs.max(1) as u64),
            accounts: source.map(|t| t.accounts.clone()).unwrap_or_default(),
            env: source.map(|t| t.env.clone()).unwrap_or_default(),
        }
    }
}

fn map_log(r: &rusqlite::Row<'_>) -> rusqlite::Result<DbRunLog> {
    Ok(DbRunLog {
        id: r.get(0)?,
        task_id: r.get(1)?,
        task_name: r.get(2)?,
        ok: r.get::<_, i64>(3)? != 0,
        duration_ms: r.get(4)?,
        summary: r.get(5)?,
        output: r.get(6)?,
        created_at: r.get(7)?,
    })
}


fn migrate_subscription_script_grants(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let has_snapshot: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'subscription_legacy_grants')",
        [], |row| row.get(0),
    )?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS subscription_script_grants (
             path TEXT PRIMARY KEY,
             subscription_id INTEGER NOT NULL,
             subscription_url TEXT NOT NULL,
             script_url TEXT NOT NULL,
             domains_json TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS subscription_script_grants_id
             ON subscription_script_grants (subscription_id);
         CREATE TABLE IF NOT EXISTS subscription_script_history (
             path TEXT PRIMARY KEY
         );
         CREATE TABLE IF NOT EXISTS subscription_legacy_grants (
             id INTEGER PRIMARY KEY,
             url TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS subscription_pending_review (
             id INTEGER PRIMARY KEY,
             fingerprint TEXT NOT NULL
         );
         CREATE TRIGGER IF NOT EXISTS revoke_subscription_source_on_edit
             AFTER UPDATE OF url ON subscriptions WHEN OLD.url <> NEW.url
         BEGIN
             DELETE FROM subscription_script_grants WHERE subscription_id = OLD.id;
             DELETE FROM subscription_legacy_grants WHERE id = OLD.id;
             DELETE FROM subscription_pending_review WHERE id = OLD.id;
             UPDATE subscriptions SET last_sync_at = NULL, last_status = NULL WHERE id = NEW.id;
         END;
         CREATE TRIGGER IF NOT EXISTS revoke_subscription_source_on_delete
             AFTER DELETE ON subscriptions
         BEGIN
             DELETE FROM subscription_script_grants WHERE subscription_id = OLD.id;
             DELETE FROM subscription_legacy_grants WHERE id = OLD.id;
             DELETE FROM subscription_pending_review WHERE id = OLD.id;
         END;",
    )?;
    if !has_snapshot {
        tx.execute(
            "INSERT INTO subscription_legacy_grants (id, url)
             SELECT id, url FROM subscriptions WHERE last_sync_at IS NOT NULL AND (
                 last_status LIKE '同步成功 %' OR last_status LIKE '同步成功:%'
                 OR last_status LIKE '仓库同步成功:%' OR last_status LIKE '仓库同步成功 [%'
                 OR last_status LIKE '多任务同步成功 (%'
             )",
            [],
        )?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_grants_are_bound_to_path_and_source() -> Result<()> {
        let mut conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "CREATE TABLE subscriptions (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, url TEXT, last_sync_at TEXT, last_status TEXT
             );
             INSERT INTO subscriptions (url,last_sync_at,last_status)
             VALUES ('one', 'now', '同步成功 [abc]: 1/1 个脚本'),
                    ('two', 'now', '同步失败: 请求失败'),
                    ('legacy', 'now', '仓库同步成功 [abc]: 1/1 个脚本');",
        )?;
        migrate_subscription_script_grants(&mut conn)?;
        let db = Database {
            conn: Arc::new(Mutex::new(conn)),
        };
        assert!(db.may_use_legacy_subscription_scripts(1, "one")?);
        assert!(!db.may_use_legacy_subscription_scripts(2, "two")?);
        assert!(db.may_use_legacy_subscription_scripts(3, "legacy")?);
        db.conn.lock().unwrap().execute_batch(
            "UPDATE subscriptions SET url = 'edited' WHERE id = 3;
             UPDATE subscriptions SET url = 'legacy' WHERE id = 3;",
        )?;
        assert!(!db.may_use_legacy_subscription_scripts(3, "legacy")?);
        assert!(db.record_subscription_pending(1, "first", "pending")?);
        assert!(!db.record_subscription_pending(1, "first", "pending again")?);
        assert!(db.record_subscription_pending(1, "second", "new pending")?);
        db.clear_subscription_pending(1)?;
        assert!(db.record_subscription_pending(1, "second", "new pending")?);

        let grant = (
            "test.js".to_owned(),
            "child".to_owned(),
            vec!["example.com".to_owned()],
        );
        db.save_subscription_script_grants(1, "one", &[grant.clone()])?;
        assert!(!db.may_use_legacy_subscription_scripts(1, "one")?);
        assert_eq!(
            db.load_subscription_script_grants(1, "one")?,
            [grant.clone()]
        );
        assert!(db.load_subscription_script_grants(1, "two")?.is_empty());
        db.save_subscription_script_grants(2, "two", &[grant.clone()])?;
        assert!(db.load_subscription_script_grants(1, "one")?.is_empty());
        assert_eq!(
            db.load_subscription_script_grants(2, "two")?,
            [grant.clone()]
        );
        {
            let mut conn = db.conn.lock().unwrap();
            conn.execute_batch(
                "UPDATE subscriptions SET url = 'changed' WHERE id = 2;
                UPDATE subscriptions SET url = 'two' WHERE id = 2;
                INSERT INTO subscriptions (url,last_sync_at,last_status)
                VALUES ('three', 'now', '同步成功: 1/1 scripts');",
            )?;
            migrate_subscription_script_grants(&mut conn)?;
        }
        assert!(db.load_subscription_script_grants(2, "two")?.is_empty());
        assert!(!db.may_use_legacy_subscription_scripts(4, "three")?);
        assert!(db.subscription_script_has_grant("test.js")?);
        assert!(db
            .save_subscription_script_grants(2, "changed", &[grant.clone()])
            .is_err());
        db.save_subscription_script_grants(2, "two", &[grant.clone()])?;
        db.clear_subscription_script_grant("test.js")?;
        assert!(db.load_subscription_script_grants(2, "two")?.is_empty());
        assert!(db.subscription_script_has_grant("test.js")?);
        db.save_subscription_script_grants(2, "two", &[grant])?;
        db.delete_subscription(2)?;
        assert!(db.load_subscription_script_grants(2, "two")?.is_empty());
        Ok(())
    }

    #[test]
    fn subscription_sync_preserves_edits_and_rejects_other_sources() -> Result<()> {
        let path = std::env::temp_dir().join(format!("checkin-sub-tasks-{}", rand::random::<u64>()));
        std::fs::create_dir(&path)?;
        let result = (|| {
            let db = Database::open(&path)?;
            let sync = |name, plugin, source| {
                db.insert_subscription_task(
                    name, true, "js", Some(plugin), None, &[], "0 8 * * *", 180, "s", 60,
                    source, Some(source),
                )
            };
            let task = sync("original", "demo", "first")?;
            db.upsert_task(
                Some(task), "renamed", false, "js", Some("demo"), None, &[],
                "5 9 * * *", 12, "m", 90, "custom", Some("first"), "*/5 * * * *", 2, false, true,
            )?;
            let before = serde_json::to_value(db.get_task(task)?)?;
            assert_eq!(sync("original", "demo", "first")?, task);
            assert_eq!(serde_json::to_value(db.get_task(task)?)?, before);
            assert!(sync("renamed", "demo", "second").is_err());
            assert!(sync("renamed", "another", "first").is_err());
            assert_eq!(serde_json::to_value(db.get_task(task)?)?, before);
            let conn = db.conn.lock().unwrap();
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get::<_, i64>(0))?, 1);
            Ok(())
        })();
        std::fs::remove_dir_all(path)?;
        result
    }

    #[test]
    fn retry_state_claims_only_current_due_attempts() -> Result<()> {
        let path = std::env::temp_dir().join(format!("checkin-retry-tasks-{}", rand::random::<u64>()));
        std::fs::create_dir(&path)?;
        let result = (|| {
            let db = Database::open(&path)?;
            let id = db.upsert_task(
                None, "task", true, "js", Some("demo"), None, &[], "0 8 * * *", 0, "s",
                60, "", None, "*/5 * * * *", 2, false, true,
            )?;
            let task = db.get_task(id)?.unwrap();
            assert!(!task.notify_success && task.notify_failure);
            let first = "2026-01-01T01:05:00+00:00";
            let second = "2026-01-01T01:10:00+00:00";
            let deadline = "2026-01-01T02:00:00+00:00";
            let revision = db.start_retry_cycle(id, task.retry_revision, Some(deadline))?.unwrap();
            assert!(!db.set_retry_at(id, revision, Some(deadline))?);
            assert!(db.set_retry_at(id, revision, Some(first))?);
            let revision = revision + 1;
            assert_eq!(db.claim_retry(id, revision, first, "2026-01-01T01:04:00Z", Some(second))?, None);
            let claimed = db.claim_retry(id, revision, first, first, Some(second))?.unwrap();
            assert_eq!(db.claim_retry(id, revision, first, first, None)?, None);
            let task = db.get_task(id)?.unwrap();
            assert_eq!(task.retry_count, 1);
            assert_eq!(task.retry_at.as_deref(), Some(second));
            db.record_run(Some(id), "task", true, 0, "", "")?;
            let cleared = db.get_task(id)?.unwrap();
            assert_eq!(cleared.retry_count, 0);
            assert!(cleared.retry_at.is_none() && cleared.retry_until.is_none());
            assert!(!db.set_retry_at(id, claimed, Some(second))?);
            db.set_task_enabled(id, false)?;
            assert_eq!(db.start_retry_cycle(id, cleared.retry_revision + 1, Some(deadline))?, None);
            Ok(())
        })();
        std::fs::remove_dir_all(path)?;
        result
    }

}
