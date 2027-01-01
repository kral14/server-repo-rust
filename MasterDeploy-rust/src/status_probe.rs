use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, watch, Mutex, OwnedSemaphorePermit, Semaphore};

use crate::executor::CommandExecutor;
use crate::models::{Application, Server};

#[derive(Debug, Clone)]
pub struct StatusProbeConfig {
    pub fresh_ttl_secs: u64,
    pub probe_timeout: Duration,
    pub queue_wait_timeout: Duration,
    pub refresh_wait_timeout: Duration,
    pub max_concurrent_probes: usize,
    pub max_probes_per_server: usize,
    pub max_queued_probes: usize,
    pub backoff_base_ms: u64,
    pub backoff_cap_ms: u64,
    pub max_tracked_apps: usize,
    pub max_tracked_servers: usize,
    pub entry_ttl: Duration,
}

impl StatusProbeConfig {
    pub fn from_env() -> Self {
        let env_u64 = |k: &str, def: u64, min: u64, max: u64| -> u64 {
            std::env::var(k)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(def)
                .clamp(min, max)
        };
        let env_usize = |k: &str, def: usize, min: usize, max: usize| -> usize {
            std::env::var(k)
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(def)
                .clamp(min, max)
        };

        let probe_timeout_ms = env_u64("MASTERDEPLOY_STATUS_PROBE_TIMEOUT_MS", 5_000, 100, 30_000);
        let queue_wait_ms = env_u64(
            "MASTERDEPLOY_PROBE_QUEUE_WAIT_MS",
            probe_timeout_ms.min(3_000),
            50,
            30_000,
        );
        let refresh_wait_ms = env_u64(
            "MASTERDEPLOY_REFRESH_WAIT_TIMEOUT_MS",
            probe_timeout_ms + queue_wait_ms + 1_000,
            50,
            60_000,
        );

        let backoff_base_ms = env_u64("MASTERDEPLOY_PROBE_BACKOFF_BASE_MS", 5_000, 50, 60_000);
        let backoff_cap_ms = env_u64(
            "MASTERDEPLOY_PROBE_BACKOFF_CAP_MS",
            120_000,
            backoff_base_ms,
            600_000,
        );

        Self {
            fresh_ttl_secs: env_u64("MASTERDEPLOY_STATUS_FRESH_TTL_SECS", 30, 1, 3600),
            probe_timeout: Duration::from_millis(probe_timeout_ms),
            queue_wait_timeout: Duration::from_millis(queue_wait_ms),
            refresh_wait_timeout: Duration::from_millis(refresh_wait_ms),
            max_concurrent_probes: env_usize("MASTERDEPLOY_MAX_STATUS_PROBES", 8, 1, 64),
            max_probes_per_server: env_usize("MASTERDEPLOY_MAX_PROBES_PER_SERVER", 2, 1, 32),
            max_queued_probes: env_usize("MASTERDEPLOY_MAX_QUEUED_PROBES", 32, 0, 512),
            backoff_base_ms,
            backoff_cap_ms,
            max_tracked_apps: env_usize("MASTERDEPLOY_MAX_TRACKED_APPS", 512, 2, 10_000),
            max_tracked_servers: env_usize("MASTERDEPLOY_MAX_TRACKED_SERVERS", 256, 2, 5_000),
            entry_ttl: Duration::from_secs(env_u64("MASTERDEPLOY_PROBE_ENTRY_TTL_SECS", 600, 1, 86_400)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeFinishOutcome {
    Completed,
    QueueTimeout,
    Cancelled,
}

#[derive(Debug, Clone)]
struct AppProbeRecord {
    consecutive_failures: u32,
    backoff_until: Option<Instant>,
    backoff_until_utc: Option<String>,
    last_touched: Instant,
}

#[derive(Debug, Clone)]
struct ServerProbeRecord {
    semaphore: Arc<Semaphore>,
    consecutive_failures: u32,
    backoff_until: Option<Instant>,
    backoff_until_utc: Option<String>,
    last_touched: Instant,
}

#[derive(Clone)]
struct InFlightEntry {
    task_id: u64,
    server_id: String,
    cancel_tx: watch::Sender<bool>,
    done_tx: Arc<broadcast::Sender<ProbeFinishOutcome>>,
}

pub struct StatusProbeManager {
    config: StatusProbeConfig,
    global_sem: Arc<Semaphore>,
    queue_sem: Arc<Semaphore>,
    in_flight: Arc<Mutex<HashMap<String, InFlightEntry>>>,
    app_records: Arc<Mutex<HashMap<String, AppProbeRecord>>>,
    server_records: Arc<Mutex<HashMap<String, ServerProbeRecord>>>,
    next_task_id: AtomicU64,
    active_ssh_probes: Arc<AtomicUsize>,
    peak_ssh_probes: Arc<AtomicUsize>,
    queued_probes: Arc<AtomicUsize>,
    peak_queued_probes: Arc<AtomicUsize>,
    spawned_tasks_count: Arc<AtomicUsize>,
    rejected_busy_count: Arc<AtomicUsize>,
}

struct InFlightGuard {
    app_id: String,
    task_id: u64,
    in_flight: Arc<Mutex<HashMap<String, InFlightEntry>>>,
    done_tx: Arc<broadcast::Sender<ProbeFinishOutcome>>,
    outcome: Option<ProbeFinishOutcome>,
}

impl InFlightGuard {
    fn finish(&mut self, outcome: ProbeFinishOutcome) {
        self.outcome = Some(outcome);
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let outcome = self.outcome.unwrap_or(ProbeFinishOutcome::Cancelled);
        let app_id = self.app_id.clone();
        let task_id = self.task_id;
        let done_tx = self.done_tx.clone();
        if let Ok(mut guard) = self.in_flight.try_lock() {
            // Köhnə task yalnız öz `task_id`-sinə aid qeydi silə bilər
            if guard.get(&app_id).map(|cur| cur.task_id == task_id).unwrap_or(false) {
                guard.remove(&app_id);
            }
            let _ = done_tx.send(outcome);
            return;
        }
        let map = self.in_flight.clone();
        tokio::spawn(async move {
            let mut guard = map.lock().await;
            if guard.get(&app_id).map(|cur| cur.task_id == task_id).unwrap_or(false) {
                guard.remove(&app_id);
            }
            let _ = done_tx.send(outcome);
        });
    }
}

struct CounterGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for CounterGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

fn record_peak(counter: &AtomicUsize, cur: usize) {
    let mut prev = counter.load(Ordering::SeqCst);
    while cur > prev {
        match counter.compare_exchange_weak(prev, cur, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(actual) => prev = actual,
        }
    }
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn unix_to_rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, m, d, hour, minute, second
    )
}

pub fn parse_utc_timestamp_secs(s: &str) -> Option<u64> {
    let clean = s.trim().trim_end_matches('Z');
    let clean = clean.split('.').next().unwrap_or(clean);
    let (date_part, time_part) = if let Some(p) = clean.split_once('T') {
        p
    } else if let Some(p) = clean.split_once(' ') {
        p
    } else {
        return None;
    };

    let mut dp = date_part.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: u64 = dp.next()?.parse().ok()?;
    let day: u64 = dp.next()?.parse().ok()?;

    let mut tp = time_part.split(':');
    let hour: u64 = tp.next()?.parse().ok()?;
    let minute: u64 = tp.next()?.parse().ok()?;
    let second: u64 = tp.next()?.parse().ok()?;

    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m_adj = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * m_adj + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3600 + minute * 60 + second)
}

fn evict_bounded_if<V, F>(
    map: &mut HashMap<String, V>,
    max_entries: usize,
    entry_ttl: Duration,
    now: Instant,
    get_touched: fn(&V) -> Instant,
    can_evict: F,
) where
    F: Fn(&str, &V) -> bool,
{
    map.retain(|k, v| !can_evict(k, v) || now.saturating_duration_since(get_touched(v)) <= entry_ttl);
    let mut evictable_count = map.iter().filter(|(k, v)| can_evict(k, v)).count();
    while map.len() > max_entries && evictable_count > 0 {
        if let Some(oldest_key) = map
            .iter()
            .filter(|(k, v)| can_evict(k, v))
            .min_by_key(|(_, v)| get_touched(v))
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
            evictable_count -= 1;
        } else {
            break;
        }
    }
}

enum StartResult {
    Joined(broadcast::Receiver<ProbeFinishOutcome>),
    Started(broadcast::Receiver<ProbeFinishOutcome>),
    BusyDeferred(&'static str),
}

enum InitialAcquire {
    Immediate(OwnedSemaphorePermit, OwnedSemaphorePermit),
    Queued(OwnedSemaphorePermit),
}

impl Default for StatusProbeManager {
    fn default() -> Self {
        Self::new()
    }
}

impl StatusProbeManager {
    pub fn new() -> Self {
        Self::with_config(StatusProbeConfig::from_env())
    }

    pub fn with_config(config: StatusProbeConfig) -> Self {
        Self {
            global_sem: Arc::new(Semaphore::new(config.max_concurrent_probes)),
            queue_sem: Arc::new(Semaphore::new(config.max_queued_probes)),
            config,
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            app_records: Arc::new(Mutex::new(HashMap::new())),
            server_records: Arc::new(Mutex::new(HashMap::new())),
            next_task_id: AtomicU64::new(1),
            active_ssh_probes: Arc::new(AtomicUsize::new(0)),
            peak_ssh_probes: Arc::new(AtomicUsize::new(0)),
            queued_probes: Arc::new(AtomicUsize::new(0)),
            peak_queued_probes: Arc::new(AtomicUsize::new(0)),
            spawned_tasks_count: Arc::new(AtomicUsize::new(0)),
            rejected_busy_count: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub async fn tracked_app_count(&self) -> usize {
        self.app_records.lock().await.len()
    }

    pub async fn tracked_server_count(&self) -> usize {
        self.server_records.lock().await.len()
    }

    pub async fn in_flight_count(&self) -> usize {
        self.in_flight.lock().await.len()
    }

    pub fn active_probes_count(&self) -> usize {
        self.active_ssh_probes.load(Ordering::SeqCst)
    }

    pub fn queued_probes_count(&self) -> usize {
        self.queued_probes.load(Ordering::SeqCst)
    }

    pub fn peak_concurrent_probes(&self) -> usize {
        self.peak_ssh_probes.load(Ordering::SeqCst)
    }

    pub fn peak_queued_probes(&self) -> usize {
        self.peak_queued_probes.load(Ordering::SeqCst)
    }

    pub fn spawned_tasks_count(&self) -> usize {
        self.spawned_tasks_count.load(Ordering::SeqCst)
    }

    pub fn rejected_busy_count(&self) -> usize {
        self.rejected_busy_count.load(Ordering::SeqCst)
    }

    /// Tətbiq silinəndə gözləyən və ya işləyən probe taskını dərhal ləğv edir və qeydləri təmizləyir.
    pub async fn remove_app(&self, app_id: &str) {
        self.app_records.lock().await.remove(app_id);
        let removed = self.in_flight.lock().await.remove(app_id);
        if let Some(entry) = removed {
            let _ = entry.cancel_tx.send(true);
            let _ = entry.done_tx.send(ProbeFinishOutcome::Cancelled);
        }
    }

    /// Server silinəndə bu serverə bağlı BÜTÜN gözləyən və işləyən probe tasklarını dərhal ləğv edir.
    pub async fn remove_server(&self, server_id: &str) {
        let cancelled_entries: Vec<(String, InFlightEntry)> = {
            let mut guard = self.in_flight.lock().await;
            let keys: Vec<String> = guard
                .iter()
                .filter(|(_, e)| e.server_id == server_id)
                .map(|(k, _)| k.clone())
                .collect();
            let mut out = Vec::with_capacity(keys.len());
            for k in keys {
                if let Some(e) = guard.remove(&k) {
                    out.push((k, e));
                }
            }
            out
        };

        if !cancelled_entries.is_empty() {
            let mut apps = self.app_records.lock().await;
            for (app_id, entry) in &cancelled_entries {
                apps.remove(app_id);
                let _ = entry.cancel_tx.send(true);
                let _ = entry.done_tx.send(ProbeFinishOutcome::Cancelled);
            }
        }

        self.server_records.lock().await.remove(server_id);
    }

    async fn read_backoff_state(
        &self,
        app_id: &str,
        server_id: &str,
    ) -> (bool, Option<String>, i64) {
        let now = Instant::now();
        let mut active = false;
        let mut until_utc: Option<String> = None;
        let mut max_until_inst: Option<Instant> = None;
        let mut failures: i64 = 0;

        {
            let apps = self.app_records.lock().await;
            if let Some(rec) = apps.get(app_id) {
                failures = failures.max(rec.consecutive_failures as i64);
                if let Some(bu) = rec.backoff_until {
                    if bu > now {
                        active = true;
                        max_until_inst = Some(bu);
                        until_utc = rec.backoff_until_utc.clone();
                    }
                }
            }
        }
        {
            let srvs = self.server_records.lock().await;
            if let Some(rec) = srvs.get(server_id) {
                failures = failures.max(rec.consecutive_failures as i64);
                if let Some(bu) = rec.backoff_until {
                    if bu > now {
                        active = true;
                        if max_until_inst.map(|prev| bu > prev).unwrap_or(true) {
                            until_utc = rec.backoff_until_utc.clone();
                        }
                    }
                }
            }
        }

        (active, if active { until_utc } else { None }, failures)
    }

    pub async fn populate_freshness_fields(&self, app: &mut Application) {
        let in_flight_now = self.in_flight.lock().await.contains_key(&app.id);
        let (backoff_active, backoff_until_utc, failures) =
            self.read_backoff_state(&app.id, &app.server_id).await;

        app.consecutive_probe_failures = Some(failures);
        app.probe_backoff_until = backoff_until_utc;
        app.probe_deferred = Some(false);
        app.probe_defer_reason = None;

        if app.status == "deploying" || app.status == "building" || app.status == "queued" {
            app.status_checking = Some(true);
            app.runtime_freshness = Some("checking".to_string());
            return;
        }

        if in_flight_now {
            app.status_checking = Some(true);
            app.runtime_freshness = Some("checking".to_string());
            return;
        }

        app.status_checking = Some(false);

        if app.runtime_status.as_deref() == Some("unreachable") {
            app.runtime_freshness = Some("unreachable".to_string());
            return;
        }

        if let Some(ref checked_at) = app.runtime_checked_at {
            if let Some(ts) = parse_utc_timestamp_secs(checked_at) {
                let age = now_unix_secs().saturating_sub(ts);
                if age <= self.config.fresh_ttl_secs {
                    app.runtime_freshness = Some("fresh".to_string());
                } else {
                    app.runtime_freshness = Some("stale".to_string());
                }
                return;
            }
        }

        app.runtime_freshness = Some(if backoff_active {
            "unreachable".to_string()
        } else {
            "unknown".to_string()
        });
    }

    pub async fn evaluate_and_maybe_trigger(
        self: &Arc<Self>,
        db: &SqlitePool,
        executor: &Arc<dyn CommandExecutor>,
        app: &mut Application,
    ) {
        self.populate_freshness_fields(app).await;

        if app.status == "deploying"
            || app.status == "building"
            || app.status == "queued"
            || app.status == "deleting"
            || app.status == "delete_failed"
            || app.status_checking == Some(true)
            || crate::utils::validate_docker_name(app.effective_container_name()).is_err()
        {
            return;
        }

        if app.runtime_freshness.as_deref() == Some("fresh") {
            return;
        }

        let (backoff_active, _, _) = self.read_backoff_state(&app.id, &app.server_id).await;
        if backoff_active {
            return;
        }

        match self
            .start_or_join_probe(db.clone(), executor.clone(), app.id.clone(), app.server_id.clone())
            .await
        {
            StartResult::Joined(_) | StartResult::Started(_) => {
                app.status_checking = Some(true);
                app.runtime_freshness = Some("checking".to_string());
                app.probe_deferred = Some(false);
                app.probe_defer_reason = None;
            }
            StartResult::BusyDeferred(reason) => {
                app.status_checking = Some(false);
                app.runtime_freshness = Some("busy".to_string());
                app.probe_deferred = Some(true);
                app.probe_defer_reason = Some(reason.to_string());
            }
        }
    }

    pub async fn refresh_status_now(
        self: &Arc<Self>,
        db: &SqlitePool,
        executor: &Arc<dyn CommandExecutor>,
        app_id: &str,
    ) -> Result<Application, (axum::http::StatusCode, String)> {
        let mut app = crate::applications::fetch_application_by_id(db, app_id)
            .await
            .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or((axum::http::StatusCode::NOT_FOUND, "Application not found".to_string()))?;

        if app.status == "deploying"
            || app.status == "building"
            || app.status == "queued"
            || crate::utils::validate_docker_name(app.effective_container_name()).is_err()
        {
            self.populate_freshness_fields(&mut app).await;
            return Ok(app);
        }

        self.clear_backoff(&app.id, &app.server_id).await;

        let mut rx = match self
            .start_or_join_probe(db.clone(), executor.clone(), app.id.clone(), app.server_id.clone())
            .await
        {
            StartResult::Joined(rx) | StartResult::Started(rx) => rx,
            StartResult::BusyDeferred(reason) => {
                self.populate_freshness_fields(&mut app).await;
                app.status_checking = Some(false);
                app.runtime_freshness = Some("busy".to_string());
                app.probe_deferred = Some(true);
                app.probe_defer_reason = Some(reason.to_string());
                return Ok(app);
            }
        };

        let wait_res = tokio::time::timeout(self.config.refresh_wait_timeout, rx.recv()).await;

        let mut updated = crate::applications::fetch_application_by_id(db, app_id)
            .await
            .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or((axum::http::StatusCode::NOT_FOUND, "Application not found".to_string()))?;
        if updated.status == "deleting" {
            return Err((axum::http::StatusCode::NOT_FOUND, "Application is being deleted".to_string()));
        }

        self.populate_freshness_fields(&mut updated).await;

        match wait_res {
            Ok(Ok(ProbeFinishOutcome::Completed)) => {}
            Ok(Ok(ProbeFinishOutcome::QueueTimeout)) => {
                updated.status_checking = Some(false);
                updated.runtime_freshness = Some("busy".to_string());
                updated.probe_deferred = Some(true);
                updated.probe_defer_reason = Some("queue_timeout".to_string());
            }
            Ok(Ok(ProbeFinishOutcome::Cancelled)) => {
                updated.probe_deferred = Some(true);
                updated.probe_defer_reason = Some("cancelled".to_string());
            }
            Ok(Err(_)) | Err(_) => {
                // Vaxt bitdikdə yoxlama hələ də aktiv/növbədədirsə dürüst checking/busy qaytarır
                let still_running = self.in_flight.lock().await.contains_key(app_id);
                if still_running {
                    updated.status_checking = Some(true);
                    updated.runtime_freshness = Some("checking".to_string());
                    updated.probe_deferred = Some(true);
                    updated.probe_defer_reason = Some("checking_timeout".to_string());
                } else {
                    updated.status_checking = Some(false);
                    if updated.runtime_freshness.as_deref() != Some("fresh")
                        && updated.runtime_freshness.as_deref() != Some("unreachable")
                    {
                        updated.runtime_freshness = Some("busy".to_string());
                    }
                    updated.probe_deferred = Some(true);
                    updated.probe_defer_reason = Some("busy".to_string());
                }
            }
        }

        Ok(updated)
    }

    async fn clear_backoff(&self, app_id: &str, server_id: &str) {
        if let Some(rec) = self.app_records.lock().await.get_mut(app_id) {
            rec.backoff_until = None;
            rec.backoff_until_utc = None;
        }
        if let Some(rec) = self.server_records.lock().await.get_mut(server_id) {
            rec.backoff_until = None;
            rec.backoff_until_utc = None;
        }
    }

    async fn get_server_semaphore(&self, server_id: &str) -> Arc<Semaphore> {
        let now = Instant::now();
        let max_per_srv = self.config.max_probes_per_server;
        let mut srvs = self.server_records.lock().await;
        let sem = {
            let rec = srvs.entry(server_id.to_string()).or_insert_with(|| ServerProbeRecord {
                semaphore: Arc::new(Semaphore::new(max_per_srv)),
                consecutive_failures: 0,
                backoff_until: None,
                backoff_until_utc: None,
                last_touched: now,
            });
            rec.last_touched = now;
            rec.semaphore.clone()
        };
        // Aktiv istifadədə olan server semaphore-u HEÇ VAXT evict edilmir!
        evict_bounded_if(
            &mut srvs,
            self.config.max_tracked_servers,
            self.config.entry_ttl,
            now,
            |r| r.last_touched,
            |_, r| Arc::strong_count(&r.semaphore) == 1 && r.semaphore.available_permits() == max_per_srv,
        );
        sem
    }

    async fn record_success(&self, app_id: &str, server_id: &str) {
        let now = Instant::now();
        let max_per_srv = self.config.max_probes_per_server;
        {
            let mut apps = self.app_records.lock().await;
            apps.insert(
                app_id.to_string(),
                AppProbeRecord {
                    consecutive_failures: 0,
                    backoff_until: None,
                    backoff_until_utc: None,
                    last_touched: now,
                },
            );
            evict_bounded_if(
                &mut apps,
                self.config.max_tracked_apps,
                self.config.entry_ttl,
                now,
                |r| r.last_touched,
                |_, _| true,
            );
        }
        {
            let mut srvs = self.server_records.lock().await;
            let rec = srvs.entry(server_id.to_string()).or_insert_with(|| ServerProbeRecord {
                semaphore: Arc::new(Semaphore::new(max_per_srv)),
                consecutive_failures: 0,
                backoff_until: None,
                backoff_until_utc: None,
                last_touched: now,
            });
            rec.consecutive_failures = 0;
            rec.backoff_until = None;
            rec.backoff_until_utc = None;
            rec.last_touched = now;
            evict_bounded_if(
                &mut srvs,
                self.config.max_tracked_servers,
                self.config.entry_ttl,
                now,
                |r| r.last_touched,
                |_, r| Arc::strong_count(&r.semaphore) == 1 && r.semaphore.available_permits() == max_per_srv,
            );
        }
    }

    async fn record_failure(&self, app_id: &str, server_id: &str) {
        let now = Instant::now();
        let now_secs = now_unix_secs();
        let max_per_srv = self.config.max_probes_per_server;

        {
            let mut apps = self.app_records.lock().await;
            let rec = apps.entry(app_id.to_string()).or_insert_with(|| AppProbeRecord {
                consecutive_failures: 0,
                backoff_until: None,
                backoff_until_utc: None,
                last_touched: now,
            });
            rec.consecutive_failures = rec.consecutive_failures.saturating_add(1);
            let shift = rec.consecutive_failures.saturating_sub(1).min(10);
            let delay_ms = self
                .config
                .backoff_base_ms
                .saturating_mul(1u64 << shift)
                .min(self.config.backoff_cap_ms);
            rec.backoff_until = Some(now + Duration::from_millis(delay_ms));
            rec.backoff_until_utc = Some(unix_to_rfc3339(now_secs + (delay_ms + 999) / 1000));
            rec.last_touched = now;
            evict_bounded_if(
                &mut apps,
                self.config.max_tracked_apps,
                self.config.entry_ttl,
                now,
                |r| r.last_touched,
                |_, _| true,
            );
        }

        {
            let mut srvs = self.server_records.lock().await;
            let rec = srvs.entry(server_id.to_string()).or_insert_with(|| ServerProbeRecord {
                semaphore: Arc::new(Semaphore::new(max_per_srv)),
                consecutive_failures: 0,
                backoff_until: None,
                backoff_until_utc: None,
                last_touched: now,
            });
            rec.consecutive_failures = rec.consecutive_failures.saturating_add(1);
            let shift = rec.consecutive_failures.saturating_sub(1).min(10);
            let delay_ms = self
                .config
                .backoff_base_ms
                .saturating_mul(1u64 << shift)
                .min(self.config.backoff_cap_ms);
            rec.backoff_until = Some(now + Duration::from_millis(delay_ms));
            rec.backoff_until_utc = Some(unix_to_rfc3339(now_secs + (delay_ms + 999) / 1000));
            rec.last_touched = now;
            evict_bounded_if(
                &mut srvs,
                self.config.max_tracked_servers,
                self.config.entry_ttl,
                now,
                |r| r.last_touched,
                |_, r| Arc::strong_count(&r.semaphore) == 1 && r.semaphore.available_permits() == max_per_srv,
            );
        }
    }

    async fn start_or_join_probe(
        self: &Arc<Self>,
        db: SqlitePool,
        executor: Arc<dyn CommandExecutor>,
        app_id: String,
        server_id: String,
    ) -> StartResult {
        // 1. Eyni app üçün aktiv yoxlama varsa DƏRHAL birləş (əlavə spawn və ya növbə slotu yoxdur)
        {
            let guard = self.in_flight.lock().await;
            if let Some(existing) = guard.get(&app_id) {
                return StartResult::Joined(existing.done_tx.subscribe());
            }
        }

        // 2. Əvvəlcə aktiv semaphore-ları try_acquire et; doludursa növbə (queue_sem) slotu almağa çalış.
        //    Növbə də doludursa HEÇ BİR `tokio::spawn` YARADILMIR!
        let server_sem = self.get_server_semaphore(&server_id).await;
        let initial_acquire = match (
            server_sem.clone().try_acquire_owned(),
            self.global_sem.clone().try_acquire_owned(),
        ) {
            (Ok(srv_p), Ok(glob_p)) => InitialAcquire::Immediate(srv_p, glob_p),
            _ => match self.queue_sem.clone().try_acquire_owned() {
                Ok(qp) => InitialAcquire::Queued(qp),
                Err(_) => {
                    self.rejected_busy_count.fetch_add(1, Ordering::SeqCst);
                    return StartResult::BusyDeferred("queue_full");
                }
            },
        };

        let task_id = self.next_task_id.fetch_add(1, Ordering::SeqCst);
        let (done_tx, _) = broadcast::channel(4);
        let done_tx_arc = Arc::new(done_tx);
        let (cancel_tx, cancel_rx) = watch::channel(false);

        {
            let mut guard = self.in_flight.lock().await;
            if let Some(existing) = guard.get(&app_id) {
                // Parallel race: biz slot alana kimi başqası artıq in_flight-a yazıb -> coalesced join
                return StartResult::Joined(existing.done_tx.subscribe());
            }
            guard.insert(
                app_id.clone(),
                InFlightEntry {
                    task_id,
                    server_id: server_id.clone(),
                    cancel_tx,
                    done_tx: done_tx_arc.clone(),
                },
            );
        }

        let rx = done_tx_arc.subscribe();
        self.spawned_tasks_count.fetch_add(1, Ordering::SeqCst);
        let mgr = self.clone();
        tokio::spawn(async move {
            let mut guard = InFlightGuard {
                app_id: app_id.clone(),
                task_id,
                in_flight: mgr.in_flight.clone(),
                done_tx: done_tx_arc,
                outcome: None,
            };
            let outcome = mgr
                .execute_probe_task(&db, &executor, &app_id, server_sem, initial_acquire, cancel_rx)
                .await;
            guard.finish(outcome);
        });

        StartResult::Started(rx)
    }

    async fn execute_probe_task(
        self: &Arc<Self>,
        db: &SqlitePool,
        executor: &Arc<dyn CommandExecutor>,
        app_id: &str,
        initial_server_sem: Arc<Semaphore>,
        initial_acquire: InitialAcquire,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> ProbeFinishOutcome {
        if *cancel_rx.borrow() {
            return ProbeFinishOutcome::Cancelled;
        }

        // Permitlərin alınması (Immediate -> hazırdır; Queued -> məhdud növbə gözləməsi + cancel)
        let (_srv_permit, _global_permit) = match initial_acquire {
            InitialAcquire::Immediate(s, g) => (s, g),
            InitialAcquire::Queued(queue_permit) => {
                let q_cur = self.queued_probes.fetch_add(1, Ordering::SeqCst) + 1;
                let _q_guard = CounterGuard {
                    counter: self.queued_probes.clone(),
                };
                record_peak(&self.peak_queued_probes, q_cur);

                let acquire_fut = async {
                    let s = initial_server_sem.acquire_owned().await.ok()?;
                    let g = self.global_sem.clone().acquire_owned().await.ok()?;
                    Some((s, g))
                };

                let wait_sleep = tokio::time::sleep(self.config.queue_wait_timeout);
                tokio::pin!(wait_sleep);

                let acquired = tokio::select! {
                    biased;
                    _ = async {
                        while !*cancel_rx.borrow() {
                            if cancel_rx.changed().await.is_err() {
                                break;
                            }
                        }
                    } => {
                        return ProbeFinishOutcome::Cancelled;
                    }
                    _ = &mut wait_sleep => {
                        return ProbeFinishOutcome::QueueTimeout;
                    }
                    res = acquire_fut => {
                        match res {
                            Some(permits) => permits,
                            None => return ProbeFinishOutcome::Cancelled,
                        }
                    }
                };
                drop(queue_permit);
                drop(_q_guard);
                acquired
            }
        };

        if *cancel_rx.borrow() {
            return ProbeFinishOutcome::Cancelled;
        }

        let app = match crate::applications::fetch_application_by_id(db, app_id).await {
            Ok(Some(a)) => a,
            _ => return ProbeFinishOutcome::Cancelled,
        };

        let target_container = app.effective_container_name();
        if app.status == "deploying"
            || app.status == "building"
            || app.status == "queued"
            || app.status == "deleting"
            || app.status == "delete_failed"
            || crate::utils::validate_docker_name(target_container).is_err()
        {
            return ProbeFinishOutcome::Completed;
        }

        let captured_gen = app.deploy_generation.unwrap_or(0);

        let server = match sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
            .bind(&app.server_id)
            .fetch_optional(db)
            .await
        {
            Ok(Some(s)) => s,
            Ok(None) => {
                if *cancel_rx.borrow() {
                    return ProbeFinishOutcome::Cancelled;
                }
                let checked_at = unix_to_rfc3339(now_unix_secs());
                let res = sqlx::query(
                    "UPDATE applications \
                     SET runtime_status = 'unreachable', runtime_checked_at = ?, runtime_error = ?, runtime_latency_ms = 0 \
                     WHERE id = ? AND COALESCE(deploy_generation, 0) = ? AND status NOT IN ('building', 'deploying', 'queued')"
                )
                .bind(&checked_at)
                .bind("Server qeydi tapılmadı")
                .bind(app_id)
                .bind(captured_gen)
                .execute(db)
                .await;
                if !*cancel_rx.borrow() && res.map(|r| r.rows_affected() > 0).unwrap_or(false) {
                    self.record_failure(app_id, &app.server_id).await;
                }
                return ProbeFinishOutcome::Completed;
            }
            Err(_) => return ProbeFinishOutcome::Completed,
        };

        let cur = self.active_ssh_probes.fetch_add(1, Ordering::SeqCst) + 1;
        let _active_guard = CounterGuard {
            counter: self.active_ssh_probes.clone(),
        };
        record_peak(&self.peak_ssh_probes, cur);

        let cmd = format!(
            "sudo docker inspect -f '{{{{if .State.Restarting}}}}restarting{{{{else if .State.Running}}}}{{{{if .State.Health}}}}{{{{.State.Health.Status}}}}{{{{else}}}}running{{{{end}}}}{{{{else}}}}false{{{{end}}}}' {} 2>/dev/null || echo 'false'",
            crate::utils::shell_escape(target_container)
        );

        let started = Instant::now();
        let probe_res = tokio::select! {
            biased;
            _ = async {
                while !*cancel_rx.borrow() {
                    if cancel_rx.changed().await.is_err() {
                        break;
                    }
                }
            } => {
                // Silinmə/ləğv zamanı SSH icra future-u drop olunur (child proses kill olunur)
                return ProbeFinishOutcome::Cancelled;
            }
            res = crate::ssh::execute_server_command(
                db,
                executor,
                &server,
                &cmd,
                self.config.probe_timeout,
            ) => res,
        };
        let latency_ms = started.elapsed().as_millis() as i64;
        let checked_at = unix_to_rfc3339(now_unix_secs());

        if *cancel_rx.borrow() {
            return ProbeFinishOutcome::Cancelled;
        }

        match probe_res {
            Ok((0, stdout, stderr)) => {
                let trimmed = stdout.trim();
                // Docker keeps Running=true during restart backoff or unhealthy HEALTHCHECK.
                let state = match trimmed {
                    "true" | "running" | "healthy" => Some("running"),
                    "starting" => Some("starting"),
                    "unhealthy" => Some("unhealthy"),
                    "false" => Some("stopped"),
                    "restarting" => Some("restarting"),
                    _ => None,
                };
                if let Some(next_status) = state {
                    // Preserve previous runtime_error when only bare container liveness is checked (don't hide HTTP errors)
                    let clear_err_clause = if trimmed == "healthy" {
                        ", runtime_error = NULL"
                    } else {
                        ""
                    };
                    let sql = format!(
                        "UPDATE applications \
                         SET status = ?, runtime_status = ?, runtime_checked_at = ?{}, runtime_latency_ms = ? \
                         WHERE id = ? AND COALESCE(deploy_generation, 0) = ? AND status NOT IN ('building', 'deploying', 'queued')",
                        clear_err_clause
                    );
                    let upd = sqlx::query(&sql)
                    .bind(next_status)
                    .bind(next_status)
                    .bind(&checked_at)
                    .bind(latency_ms)
                    .bind(app_id)
                    .bind(captured_gen)
                    .execute(db)
                    .await;
                    if !*cancel_rx.borrow() && upd.map(|r| r.rows_affected() > 0).unwrap_or(false) {
                        self.record_success(app_id, &server.id).await;
                    }
                } else {
                    let err_msg = if !stderr.trim().is_empty() {
                        stderr.trim().to_string()
                    } else if !trimmed.is_empty() {
                        format!("Gözlənilməz Docker inspect çıxışı: {}", trimmed)
                    } else {
                        "Docker inspect boş çıxış qaytardı".to_string()
                    };
                    let safe_err = crate::utils::mask_git_credentials(&err_msg);
                    let upd = sqlx::query(
                        "UPDATE applications \
                         SET runtime_status = 'unreachable', runtime_checked_at = ?, runtime_error = ?, runtime_latency_ms = ? \
                         WHERE id = ? AND COALESCE(deploy_generation, 0) = ? AND status NOT IN ('building', 'deploying', 'queued')"
                    )
                    .bind(&checked_at)
                    .bind(&safe_err)
                    .bind(latency_ms)
                    .bind(app_id)
                    .bind(captured_gen)
                    .execute(db)
                    .await;
                    if !*cancel_rx.borrow() && upd.map(|r| r.rows_affected() > 0).unwrap_or(false) {
                        self.record_failure(app_id, &server.id).await;
                    }
                }
            }
            Ok((code, _stdout, stderr)) => {
                let err_msg = if stderr.trim().is_empty() {
                    format!("Uzaq yoxlama xətası (exit code: {})", code)
                } else {
                    stderr.trim().to_string()
                };
                let safe_err = crate::utils::mask_git_credentials(&err_msg);
                let upd = sqlx::query(
                    "UPDATE applications \
                     SET runtime_status = 'unreachable', runtime_checked_at = ?, runtime_error = ?, runtime_latency_ms = ? \
                     WHERE id = ? AND COALESCE(deploy_generation, 0) = ? AND status NOT IN ('building', 'deploying', 'queued')"
                )
                .bind(&checked_at)
                .bind(&safe_err)
                .bind(latency_ms)
                .bind(app_id)
                .bind(captured_gen)
                .execute(db)
                .await;
                if !*cancel_rx.borrow() && upd.map(|r| r.rows_affected() > 0).unwrap_or(false) {
                    self.record_failure(app_id, &server.id).await;
                }
            }
            Err(err_msg) => {
                let safe_err = crate::utils::mask_git_credentials(&err_msg);
                let upd = sqlx::query(
                    "UPDATE applications \
                     SET runtime_status = 'unreachable', runtime_checked_at = ?, runtime_error = ?, runtime_latency_ms = ? \
                     WHERE id = ? AND COALESCE(deploy_generation, 0) = ? AND status NOT IN ('building', 'deploying', 'queued')"
                )
                .bind(&checked_at)
                .bind(&safe_err)
                .bind(latency_ms)
                .bind(app_id)
                .bind(captured_gen)
                .execute(db)
                .await;
                if !*cancel_rx.borrow() && upd.map(|r| r.rows_affected() > 0).unwrap_or(false) {
                    self.record_failure(app_id, &server.id).await;
                }
            }
        }

        ProbeFinishOutcome::Completed
    }
}
