use crate::config::AppConfig;
use crate::db::{Database, DbTask};
use crate::notify::Notifier;
use crate::runner::{execute_task, format_notification, has_security_alert, CheckinResult};
use crate::store::KvStore;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use cron::Schedule;
use rand::Rng;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;
use tokio::time::{sleep, Duration};
use tracing::{info, warn};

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

pub(crate) fn subscription_sync_due(last_sync_at: Option<&str>) -> bool {
    last_sync_at
        .and_then(|last_sync| chrono::DateTime::parse_from_rfc3339(last_sync).ok())
        .is_none_or(|last_sync| {
            Utc::now().signed_duration_since(last_sync) >= chrono::Duration::hours(24)
        })
}

async fn sync_subscriptions(st: crate::web::WebState) {
    loop {
        match st.db.list_subscriptions() {
            Ok(subscriptions) => {
                for sub in subscriptions {
                    if sub.enabled
                        && sub.auto_sync
                        && subscription_sync_due(sub.last_sync_at.as_deref())
                    {
                        crate::web::auto_sync_subscription(st.clone(), sub.id).await;
                    }
                }
            }
            Err(err) => warn!(%err, "cannot list subscriptions for automatic sync"),
        }
        sleep(Duration::from_secs(60)).await;
    }
}

enum ScheduledRun {
    Regular { next: Option<DateTime<Tz>> },
    Retry { at: String },
}

fn retry_time(value: Option<&str>, tz: Tz) -> Option<DateTime<Tz>> {
    value
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&tz))
}

fn next_retry(
    retry_cron: &str,
    max_retries: i64,
    count: i64,
    after: DateTime<Tz>,
    until: Option<DateTime<Tz>>,
) -> Option<String> {
    if count >= max_retries {
        return None;
    }
    let until = until?;
    let schedule = parse_cron(retry_cron).ok()?;
    schedule
        .after(&after)
        .next()
        .filter(|next| *next < until)
        .map(|next| next.to_rfc3339())
}

pub(crate) async fn execute_saved_task(
    task: &DbTask,
    config: &AppConfig,
    config_path: &Path,
    db: &Database,
    store: &KvStore,
    attempt: Option<i64>,
) -> Result<Vec<CheckinResult>> {
    if task.task_type != "backup" {
        let env_map = db.enabled_env_map().unwrap_or_default();
        return execute_task(
            &task.to_task_config(config),
            &config.global,
            store,
            &env_map,
        )
        .await;
    }

    let result = async {
        anyhow::ensure!(
            task.plugin.is_none() && task.command.is_none() && task.subscription_name.is_none(),
            "备份任务配置无效"
        );
        crate::cloud_backup::run(task, config_path, config, db, attempt).await
    }
    .await;
    Ok(vec![CheckinResult::backup(result)])
}

async fn run_scheduled(
    config: Arc<AppConfig>,
    db: Database,
    store: KvStore,
    tz: Tz,
    task: DbTask,
    slot: ScheduledRun,
    _reservation: Reservation,
    config_path: Arc<PathBuf>,
) -> Result<()> {
    if matches!(slot, ScheduledRun::Regular { .. }) && task.jitter_secs > 0 {
        let jitter = rand::thread_rng().gen_range(0..=task.jitter_secs as u64);
        if jitter > 0 {
            info!(task = %task.name, jitter_secs = jitter, "applying random jitter");
            sleep(Duration::from_secs(jitter)).await;
        }
    }

    let Ok(_permit) = WORKERS.acquire().await else {
        return Ok(());
    };
    let Some(task_now) = db.get_task(task.id)? else {
        return Ok(());
    };
    if !task_now.enabled || task_now.retry_revision != task.retry_revision {
        return Ok(());
    }
    let task = task_now;
    let now = Utc::now().with_timezone(&tz);
    let (revision, count, until) = match slot {
        ScheduledRun::Regular { next } => {
            let until = next.map(|time| time.to_rfc3339());
            let revision = if task.max_retries > 0 {
                db.start_retry_cycle(task.id, task.retry_revision, until.as_deref())?
            } else {
                Some(task.retry_revision)
            };
            (revision, 0, next)
        }
        ScheduledRun::Retry { at } => {
            let until = retry_time(task.retry_until.as_deref(), tz);
            if until.is_some_and(|until| now >= until) {
                return Ok(());
            }
            let count = task.retry_count.saturating_add(1);
            // Store the next slot when claiming, so a daemon restart does not
            // replay the claimed attempt or discard its remaining retry budget.
            let next = next_retry(&task.retry_cron, task.max_retries, count, now, until);
            (
                db.claim_retry(
                    task.id,
                    task.retry_revision,
                    &at,
                    &now.to_rfc3339(),
                    next.as_deref(),
                )?,
                count,
                until,
            )
        }
    };
    let Some(revision) = revision else {
        return Ok(());
    };

    let started = Instant::now();
    let (ok, security_alert, title, body, output) =
        match execute_saved_task(&task, &config, &config_path, &db, &store, Some(count)).await {
            Ok(results) => {
                let ok = results.iter().all(|result| result.ok);
                let (title, body) = format_notification(&task.name, &results);
                let output = crate::runner::format_run_log(&body, &results);
                (ok, has_security_alert(&results), title, body, output)
            }
            Err(err) => {
                warn!(task_id = task.id, %err, "scheduled task failed");
                (
                    false,
                    false,
                    format!("{} 执行异常", task.name),
                    err.to_string(),
                    err.to_string(),
                )
            }
        };
    let duration_ms = started.elapsed().as_millis() as i64;
    db.record_run(Some(task.id), &task.name, ok, duration_ms, &title, &output)?;

    let waiting_for_retry = if ok || task.max_retries == 0 {
        false
    } else {
        let next = if security_alert {
            None
        } else {
            next_retry(
                &task.retry_cron,
                task.max_retries,
                count,
                Utc::now().with_timezone(&tz),
                until,
            )
        };
        db.set_retry_at(task.id, revision, next.as_deref())? && next.is_some()
    };
    if task.max_retries > 0 {
        CHANGED.notify_one();
    }
    if security_alert
        || (ok && task.notify_success)
        || (!ok && !waiting_for_retry && task.notify_failure)
    {
        let notify_cfg = db.get_notify_config(&config.notify);
        Notifier::new(notify_cfg).send(&title, &body).await;
    }
    Ok(())
}

pub async fn run_daemon(
    config: Arc<AppConfig>,
    db: Database,
    store: KvStore,
    host: String,
    port: u16,
    config_path: std::path::PathBuf,
) -> Result<()> {
    let tz: Tz = config
        .global
        .timezone
        .parse()
        .map_err(|_| anyhow!("invalid timezone: {}", config.global.timezone))?;

    // Start Web UI server in background
    let web_state = crate::web::WebState {
        config_path: config_path.clone(),
        db: db.clone(),
        store: store.clone(),
        config: Arc::clone(&config),
    };
    let subscriptions_handle = tokio::spawn(sync_subscriptions(web_state.clone()));
    let update_handle = tokio::spawn(crate::web::check_automatic_updates(web_state.clone()));
    let server = crate::web::serve(web_state, &host, port);

    let config_path = Arc::new(config_path);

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
                            .map(|(id, expr, schedule, next, _)| ((id, expr), (schedule, next)))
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
                            let retry = retry_time(task.retry_at.as_deref(), tz);
                            plans.push((key.0, key.1, schedule, next, retry));
                        }
                        refreshed = Instant::now();
                    }
                    Err(err) => warn!(%err, "cannot refresh schedule"),
                }
            }
            let mut wait = Duration::from_secs(60);
            for (id, cron, schedule, next, retry) in &mut plans {
                let regular_due = next.is_some_and(|due| due <= now);
                if regular_due {
                    *next = schedule.after(&now).next();
                }
                if let Some(due) = *next {
                    wait = wait.min((due - now).to_std().unwrap_or_default());
                }
                if !regular_due {
                    let Some(retry_due) = *retry else { continue };
                    if retry_due > now {
                        wait = wait.min((retry_due - now).to_std().unwrap_or_default());
                        continue;
                    }
                    if active(*id) {
                        wait = wait.min(Duration::from_secs(1));
                        continue;
                    }
                }
                let Ok(Some(task)) = db.get_task(*id) else {
                    continue;
                };
                *retry = retry_time(task.retry_at.as_deref(), tz);
                if !task.enabled || task.cron != *cron {
                    continue;
                }
                let slot = if regular_due {
                    ScheduledRun::Regular { next: *next }
                } else if let Some(at) = task.retry_at.as_deref() {
                    let due = retry_time(Some(at), tz);
                    let until = retry_time(task.retry_until.as_deref(), tz);
                    if due.is_none()
                        || until.is_some_and(|until| now >= until || due >= Some(until))
                        || task.retry_count >= task.max_retries
                    {
                        // Do not invalidate an in-flight worker's revision.
                        if !active(*id) {
                            let _ = db.set_retry_at(*id, task.retry_revision, None);
                            *retry = None;
                        }
                        continue;
                    }
                    let due = due.unwrap();
                    if due > now {
                        wait = wait.min((due - now).to_std().unwrap_or_default());
                        continue;
                    }
                    ScheduledRun::Retry { at: at.to_owned() }
                } else {
                    continue;
                };
                let Some(reservation) = reserve(*id) else {
                    if regular_due {
                        warn!(task_id = *id, "task already active or queue full");
                    }
                    if retry.is_some() {
                        wait = wait.min(Duration::from_secs(1));
                    }
                    continue;
                };
                if retry.is_some() {
                    wait = wait.min(Duration::from_secs(1));
                }
                let db = db.clone();
                let store = store.clone();
                let config = Arc::clone(&config);
                let config_path = Arc::clone(&config_path);
                let id = *id;
                tokio::spawn(async move {
                    if let Err(err) =
                        run_scheduled(config, db, store, tz, task, slot, reservation, config_path).await
                    {
                        warn!(task_id = id, %err, "scheduled task state update failed");
                    }
                });
            }
            refresh = tokio::select! {
                _ = CHANGED.notified() => true,
                _ = sleep(wait.saturating_sub((Utc::now() - now.with_timezone(&Utc)).to_std().unwrap_or_default())) => false,
            };
        }
    });

    let result = tokio::select! {
        result = server => result,
        signal = tokio::signal::ctrl_c() => signal.map_err(Into::into),
    };
    sched_handle.abort();
    subscriptions_handle.abort();
    update_handle.abort();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_fields_start_on_the_minute() {
        let start = "2026-02-01T10:10:42Z"
            .parse::<chrono::DateTime<Utc>>()
            .unwrap();
        let next = parse_cron("* * * * *")
            .unwrap()
            .after(&start)
            .next()
            .unwrap();
        assert_eq!(next - start, chrono::Duration::seconds(18));
        assert!(parse_cron("61 * * * *").is_err());
    }

    #[test]
    fn consecutive_second_ticks() {
        let start = Utc::now();
        let ticks: Vec<_> = parse_cron("* * * * * *")
            .unwrap()
            .after(&start)
            .take(4)
            .collect();
        assert_eq!(ticks[3] - ticks[0], chrono::Duration::seconds(3));
    }

    #[test]
    fn retries_are_bounded_by_count_and_the_next_regular_run() {
        let tz = chrono_tz::Asia::Shanghai;
        let failed = retry_time(Some("2026-02-01T10:10:42+08:00"), tz).unwrap();
        let next = retry_time(Some("2026-02-01T10:11:00+08:00"), tz).unwrap();
        let later = retry_time(Some("2026-02-01T10:12:00+08:00"), tz).unwrap();
        assert_eq!(
            next_retry("* * * * *", 2, 1, failed, Some(later)).as_deref(),
            Some("2026-02-01T10:11:00+08:00")
        );
        assert!(next_retry("* * * * *", 2, 2, failed, Some(later)).is_none());
        assert!(next_retry("* * * * *", 2, 1, failed, Some(next)).is_none());
        assert!(next_retry("* * * * *", 2, 1, failed, None).is_none());
    }

    #[test]
    fn duplicate_reservation_is_released_on_drop() {
        let reservation = reserve(93).unwrap();
        assert!(reserve(93).is_none());
        drop(reservation);
        assert!(reserve(93).is_some());
    }
}
