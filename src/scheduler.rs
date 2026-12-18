use crate::config::AppConfig;
use crate::db::Database;
use crate::notify::Notifier;
use crate::runner::{execute_task, format_notification};
use crate::store::KvStore;
use anyhow::{anyhow, Result};
use chrono::Utc;
use chrono_tz::Tz;
use cron::Schedule;
use rand::Rng;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;
use tokio::time::{sleep, Duration};
use tracing::{error, info, warn};

/// Normalize 5-field standard cron (min hour dom mon dow) into 6-field cron (sec min hour dom mon dow).
pub fn parse_cron(expr: &str) -> Result<Schedule> {
    let trimmed = expr.trim();
    let fields: Vec<&str> = trimmed.split_whitespace().collect();
    let normalized = match fields.len() {
        5 => format!("0 {trimmed}"),
        6 | 7 => trimmed.to_string(),
        _ => {
            return Err(anyhow!(
                "invalid cron expression '{expr}': expected 5, 6, or 7 fields"
            ))
        }
    };
    Schedule::from_str(&normalized)
        .map_err(|e| anyhow!("invalid cron expression '{expr}': {e}"))
}

pub async fn run_daemon(
    config: Arc<AppConfig>,
    db: Database,
    store: KvStore,
    host: String,
    port: u16,
) -> Result<()> {
    let tz: Tz = config
        .global
        .timezone
        .parse()
        .map_err(|_| anyhow!("invalid timezone: {}", config.global.timezone))?;

    // Start Web UI server in background
    let web_state = crate::web::WebState {
        db: db.clone(),
        store: store.clone(),
        config: Arc::clone(&config),
    };
    let web_handle = tokio::spawn(async move {
        if let Err(err) = crate::web::serve(web_state, &host, port).await {
            error!(error = %err, "Web UI server exited with error");
        }
    });

    // Dynamic minute-tick scheduler reading enabled tasks from SQLite so UI changes take effect immediately
    let sched_handle = tokio::spawn(async move {
        let mut last_minute = String::new();
        loop {
            let now = Utc::now().with_timezone(&tz);
            let cur_minute = now.format("%Y-%m-%d %H:%M").to_string();
            if cur_minute != last_minute {
                last_minute = cur_minute;
                if let Ok(tasks) = db.list_tasks() {
                    let window_start = now - chrono::Duration::seconds(59);
                    for db_task in tasks.into_iter().filter(|t| t.enabled) {
                        if let Ok(schedule) = parse_cron(&db_task.cron) {
                            if let Some(next) = schedule.after(&window_start).next() {
                                if next <= now {
                                    let db_c = db.clone();
                                    let store_c = store.clone();
                                    let cfg_c = Arc::clone(&config);
                                    tokio::spawn(async move {
                                        if db_task.jitter_secs > 0 {
                                            let jitter = rand::thread_rng()
                                                .gen_range(0..=db_task.jitter_secs as u64);
                                            if jitter > 0 {
                                                info!(task = %db_task.name, jitter_secs = jitter, "applying random jitter");
                                                sleep(Duration::from_secs(jitter)).await;
                                            }
                                        }
                                        let task_cfg = db_task.to_task_config(&cfg_c);
                                        let env_map = db_c.enabled_env_map().unwrap_or_default();
                                        let started = Instant::now();
                                        match execute_task(&task_cfg, &cfg_c.global, &store_c, &env_map).await {
                                            Ok(results) => {
                                                let dur_ms = started.elapsed().as_millis() as i64;
                                                let all_ok = results.iter().all(|r| r.ok);
                                                let (title, body) = format_notification(&db_task.name, &results);
                                                let _ = db_c.record_run(Some(db_task.id), &db_task.name, all_ok, dur_ms, &title, &body);
                                                let notify_cfg = db_c.get_notify_config(&cfg_c.notify);
                                                Notifier::new(notify_cfg).send(&title, &body).await;
                                            }
                                            Err(err) => {
                                                let dur_ms = started.elapsed().as_millis() as i64;
                                                let msg = err.to_string();
                                                warn!(task = %db_task.name, error = %msg, "scheduled task failed");
                                                let _ = db_c.record_run(Some(db_task.id), &db_task.name, false, dur_ms, "执行异常", &msg);
                                            }
                                        }
                                    });
                                }
                            }
                        }
                    }
                }
            }
            sleep(Duration::from_secs(5)).await;
        }
    });

    tokio::signal::ctrl_c().await?;
    info!("received shutdown signal, exiting");
    web_handle.abort();
    sched_handle.abort();
    Ok(())
}
