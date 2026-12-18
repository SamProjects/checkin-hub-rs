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
    Schedule::from_str(&normalized).map_err(|e| anyhow!("invalid cron expression '{expr}': {e}"))
}

// Reserve before spawning, including time spent waiting for jitter.
static ACTIVE: std::sync::Mutex<std::collections::BTreeSet<i64>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());
pub static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub struct Reservation(i64);

impl Drop for Reservation {
    fn drop(&mut self) {
        ACTIVE.lock().unwrap().remove(&self.0);
    }
}

pub fn active(id: i64) -> bool {
    ACTIVE.lock().unwrap().contains(&id)
}

pub fn reserve(id: i64) -> Option<Reservation> {
    let mut active = ACTIVE.lock().unwrap();
    if active.len() >= 128 || !active.insert(id) {
        return None;
    }
    Some(Reservation(id))
}

pub static CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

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

    // Keep a single next occurrence per task. A wake-up can coalesce missed
    // ticks, but a refresh must not replay a tick already dispatched.
    let sched_handle = tokio::spawn(async move {
        let mut prune_at = Instant::now();
        let mut plans = Vec::new();
        let mut refresh = true;
        let mut refreshed = Instant::now();
        loop {
            let now = Utc::now().with_timezone(&tz);
            if Instant::now() >= prune_at {
                if let Err(err) = db.prune_logs(config.global.max_log_entries) {
                    warn!(%err, "log cleanup failed");
                }
                prune_at = Instant::now() + Duration::from_secs(3600);
            }
            if refresh || refreshed.elapsed() >= Duration::from_secs(60) {
                match db.list_tasks() {
                    Ok(tasks) => {
                        let mut old: std::collections::HashMap<_, _> = plans
                            .drain(..)
                            .map(|(id, expr, schedule, next)| ((id, expr), (schedule, next)))
                            .collect();
                        for task in tasks.into_iter().filter(|t| t.enabled) {
                            let key = (task.id, task.cron);
                            let (schedule, next) = if let Some(plan) = old.remove(&key) {
                                plan
                            } else {
                                let schedule = match parse_cron(&key.1) {
                                    Ok(s) => s,
                                    Err(err) => {
                                        warn!(%err);
                                        continue;
                                    }
                                };
                                let next = schedule.after(&now).next();
                                (schedule, next)
                            };
                            plans.push((key.0, key.1, schedule, next));
                        }
                        refreshed = Instant::now();
                    }
                    Err(err) => warn!(%err, "cannot refresh schedule"),
                }
            }
            let mut wait = Duration::from_secs(60);
            for (id, _, schedule, next) in &mut plans {
                let Some(due) = *next else { continue };
                if due > now {
                    wait = wait.min((due - now).to_std().unwrap_or_default());
                    continue;
                }
                *next = schedule.after(&now).next();
                if let Some(t) = *next {
                    wait = wait.min((t - now).to_std().unwrap_or_default());
                }
                let Ok(Some(db_task)) = db.get_task(*id) else {
                    continue;
                };
                if !db_task.enabled {
                    continue;
                }
                let Some(reservation) = reserve(*id) else {
                    warn!(task_id = *id, "task already active or queue full");
                    continue;
                };
                let db_c = db.clone();
                let store_c = store.clone();
                let cfg_c = Arc::clone(&config);
                tokio::spawn(async move {
                    let _reservation = reservation;
                    if db_task.jitter_secs > 0 {
                        let jitter = rand::thread_rng().gen_range(0..=db_task.jitter_secs as u64);
                        if jitter > 0 {
                            info!(task = %db_task.name, jitter_secs = jitter, "applying random jitter");
                            sleep(Duration::from_secs(jitter)).await;
                        }
                    }
                    let Ok(_permit) = WORKERS.acquire().await else { return };
                    let Ok(Some(current)) = db_c.get_task(db_task.id) else { return };
                    if !current.enabled || current.cron != db_task.cron { return; }
                    let db_task = current;
                    let task_cfg = db_task.to_task_config(&cfg_c);
                    let env_map = db_c.enabled_env_map().unwrap_or_default();
                    let started = Instant::now();
                    match execute_task(&task_cfg, &cfg_c.global, &store_c, &env_map).await {
                        Ok(results) => {
                            let dur_ms = started.elapsed().as_millis() as i64;
                            let all_ok = results.iter().all(|r| r.ok);
                            let (title, body) = format_notification(&db_task.name, &results);
                            let _ = db_c.record_run(
                                Some(db_task.id),
                                &db_task.name,
                                all_ok,
                                dur_ms,
                                &title,
                                &body,
                            );
                            let notify_cfg = db_c.get_notify_config(&cfg_c.notify);
                            Notifier::new(notify_cfg).send(&title, &body).await;
                        }
                        Err(err) => {
                            let dur_ms = started.elapsed().as_millis() as i64;
                            let msg = err.to_string();
                            warn!(task = %db_task.name, error = %msg, "scheduled task failed");
                            let _ = db_c.record_run(
                                Some(db_task.id),
                                &db_task.name,
                                false,
                                dur_ms,
                                "执行异常",
                                &msg,
                            );
                        }
                    }
                });
            }
            refresh = tokio::select! {
                _ = CHANGED.notified() => true,
                _ = sleep(wait.saturating_sub((Utc::now() - now.with_timezone(&Utc)).to_std().unwrap_or_default())) => false,
            };
        }
    });

    tokio::signal::ctrl_c().await?;
    info!("received shutdown signal, exiting");
    web_handle.abort();
    sched_handle.abort();
    Ok(())
}
