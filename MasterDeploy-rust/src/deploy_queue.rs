use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Mutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

#[derive(Debug, Clone)]
pub struct DeployQueueConfig {
    pub max_concurrent_deploys: usize,
    pub max_deploys_per_server: usize,
    pub max_queued_deploys: usize,
    pub queue_wait_timeout: Option<Duration>,
    pub max_tracked_servers: usize,
    pub entry_ttl: Duration,
}

impl DeployQueueConfig {
    pub fn from_env() -> Self {
        let env_usize = |k: &str, def: usize, min: usize, max: usize| -> usize {
            std::env::var(k)
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(def)
                .clamp(min, max)
        };
        let queue_wait_timeout = std::env::var("MASTERDEPLOY_DEPLOY_QUEUE_WAIT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&ms| ms > 0)
            .map(Duration::from_millis);

        Self {
            max_concurrent_deploys: env_usize("MASTERDEPLOY_MAX_CONCURRENT_DEPLOYS", 4, 1, 64),
            max_deploys_per_server: env_usize("MASTERDEPLOY_MAX_DEPLOYS_PER_SERVER", 2, 1, 32),
            max_queued_deploys: env_usize("MASTERDEPLOY_MAX_QUEUED_DEPLOYS", 16, 0, 512),
            queue_wait_timeout,
            max_tracked_servers: env_usize("MASTERDEPLOY_DEPLOY_MAX_SERVERS", 256, 2, 5_000),
            entry_ttl: Duration::from_secs(600),
        }
    }
}

#[derive(Debug, Clone)]
struct ServerQueueRecord {
    semaphore: Arc<Semaphore>,
    last_touched: Instant,
}

pub struct QueueSlotInner {
    permit: Option<OwnedSemaphorePermit>,
    counted: bool,
}

pub type QueueSlotHandle = Arc<StdMutex<QueueSlotInner>>;

#[derive(Clone)]
struct TrackedDeployEntry {
    app_id: String,
    server_id: String,
    task_id: u64,
    cancel_tx: watch::Sender<bool>,
    queue_slot: Option<QueueSlotHandle>,
    handoff_gate: Option<Arc<Mutex<()>>>,
    server_sem: Option<Arc<Semaphore>>,
}

pub struct DeployQueueManager {
    config: DeployQueueConfig,
    global_sem: Arc<Semaphore>,
    queue_sem: Arc<Semaphore>,
    server_records: Arc<Mutex<HashMap<String, ServerQueueRecord>>>,
    app_trigger_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    tracked: Arc<Mutex<HashMap<String, TrackedDeployEntry>>>,
    next_task_id: AtomicU64,
    active_count: Arc<AtomicUsize>,
    peak_active: Arc<AtomicUsize>,
    queued_count: Arc<AtomicUsize>,
    peak_queued: Arc<AtomicUsize>,
    rejected_count: Arc<AtomicUsize>,
}

pub enum ReservedDeploySlot {
    Immediate {
        srv_permit: OwnedSemaphorePermit,
        glob_permit: OwnedSemaphorePermit,
    },
    Queued {
        server_sem: Arc<Semaphore>,
        queue_permit: OwnedSemaphorePermit,
    },
}

#[derive(Debug, Clone)]
pub struct QueueFullError {
    pub active: usize,
    pub queued: usize,
    pub max_concurrent: usize,
    pub max_queued: usize,
}

impl QueueFullError {
    pub fn message(&self) -> String {
        format!(
            "Deploy növbəsi doludur (aktiv: {}/{}, növbədə: {}/{}). Zəhmət olmasa mövcud işlərin bitməsini gözləyin və ya ləğv edin.",
            self.active, self.max_concurrent, self.queued, self.max_queued
        )
    }
}

pub struct ActiveDeployPermit {
    _srv_permit: OwnedSemaphorePermit,
    _glob_permit: OwnedSemaphorePermit,
    active_counter: Arc<AtomicUsize>,
}

impl Drop for ActiveDeployPermit {
    fn drop(&mut self) {
        self.active_counter.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct QueuedDeployGuard {
    slot: QueueSlotHandle,
    handoff_gate: Arc<Mutex<()>>,
    queued_counter: Arc<AtomicUsize>,
}

impl QueuedDeployGuard {
    fn new(
        queue_permit: OwnedSemaphorePermit,
        queued_counter: Arc<AtomicUsize>,
        peak_queued: &AtomicUsize,
    ) -> Self {
        let cur = queued_counter.fetch_add(1, Ordering::SeqCst) + 1;
        record_peak(peak_queued, cur);
        let slot = Arc::new(StdMutex::new(QueueSlotInner {
            permit: Some(queue_permit),
            counted: true,
        }));
        Self {
            slot,
            handoff_gate: Arc::new(Mutex::new(())),
            queued_counter,
        }
    }

    /// Creates an initially empty guard used by a replacement deploy until DB commit succeeds
    /// and the permit is finalized after commit.
    pub fn new_deferred(queued_counter: Arc<AtomicUsize>) -> Self {
        Self {
            slot: Arc::new(StdMutex::new(QueueSlotInner {
                permit: None,
                counted: false,
            })),
            handoff_gate: Arc::new(Mutex::new(())),
            queued_counter,
        }
    }

    pub fn slot_handle(&self) -> QueueSlotHandle {
        self.slot.clone()
    }

    pub fn handoff_gate(&self) -> Arc<Mutex<()>> {
        self.handoff_gate.clone()
    }

    /// Attempts to claim and release the held queue permit on promotion to active.
    /// Returns `false` if the slot was already transferred atomically to a replacement deploy.
    fn release_if_untransferred(self) -> bool {
        let mut inner = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let had_permit = inner.permit.take().is_some();
        if inner.counted {
            inner.counted = false;
            self.queued_counter.fetch_sub(1, Ordering::SeqCst);
        }
        had_permit
    }
}

impl Drop for QueuedDeployGuard {
    fn drop(&mut self) {
        let mut inner = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let _ = inner.permit.take();
        if inner.counted {
            inner.counted = false;
            self.queued_counter.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Atomically holds an extracted queue permit + the old job's `handoff_gate` across the replacement `ImmediateTx`.
/// - If dropped BEFORE `complete_after_commit` (e.g. SQL/commit failure), restores the permit back into the old
///   job WITHOUT cancelling it and releases `handoff_gate` so a concurrently-waking old worker proceeds cleanly.
/// - Only `complete_after_commit` (called strictly AFTER `tx.commit()` succeeds) transfers the permit into
///   the new job's `QueuedDeployGuard` and signals `old_cancel_tx`.
pub struct TakenQueuedSlot {
    pub old_deploy_id: String,
    old_slot_handle: QueueSlotHandle,
    _handoff_guard: OwnedMutexGuard<()>,
    old_cancel_tx: watch::Sender<bool>,
    server_sem: Arc<Semaphore>,
    permit: Option<OwnedSemaphorePermit>,
    queued_counter: Arc<AtomicUsize>,
    peak_queued: Arc<AtomicUsize>,
    committed: bool,
}

impl TakenQueuedSlot {
    pub fn server_sem(&self) -> Arc<Semaphore> {
        self.server_sem.clone()
    }

    /// Transfers the held queue permit into `target_guard` AFTER DB commit succeeded,
    /// signals cancellation to the superseded queued worker, and drops `handoff_gate`.
    pub fn complete_after_commit(mut self, target_guard: &QueuedDeployGuard) -> String {
        let permit = self.permit.take().expect("TakenQueuedSlot already consumed");
        self.committed = true;
        {
            let mut inner = target_guard.slot.lock().unwrap_or_else(|e| e.into_inner());
            inner.permit = Some(permit);
            if !inner.counted {
                inner.counted = true;
                let cur = self.queued_counter.fetch_add(1, Ordering::SeqCst) + 1;
                record_peak(&self.peak_queued, cur);
            }
        }
        let _ = self.old_cancel_tx.send(true);
        self.old_deploy_id.clone()
    }
}

impl Drop for TakenQueuedSlot {
    fn drop(&mut self) {
        if !self.committed {
            if let Some(permit) = self.permit.take() {
                let mut inner = self.old_slot_handle.lock().unwrap_or_else(|e| e.into_inner());
                inner.permit = Some(permit);
                if !inner.counted {
                    inner.counted = true;
                    self.queued_counter.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }
}

pub struct DeployTaskRegistrationGuard {
    deploy_id: String,
    task_id: u64,
    tracked: Arc<Mutex<HashMap<String, TrackedDeployEntry>>>,
}

impl Drop for DeployTaskRegistrationGuard {
    fn drop(&mut self) {
        let deploy_id = self.deploy_id.clone();
        let task_id = self.task_id;
        if let Ok(mut guard) = self.tracked.try_lock() {
            if guard.get(&deploy_id).map(|e| e.task_id == task_id).unwrap_or(false) {
                guard.remove(&deploy_id);
            }
            return;
        }
        let tracked = self.tracked.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut guard = tracked.lock().await;
                if guard.get(&deploy_id).map(|e| e.task_id == task_id).unwrap_or(false) {
                    guard.remove(&deploy_id);
                }
            });
        }
    }
}

pub enum WaitForSlotResult {
    Acquired(ActiveDeployPermit),
    Cancelled,
    QueueTimeout,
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

static GLOBAL_DEFAULT_QUEUE: OnceLock<Arc<DeployQueueManager>> = OnceLock::new();

impl Default for DeployQueueManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DeployQueueManager {
    pub fn new() -> Self {
        Self::with_config(DeployQueueConfig::from_env())
    }

    pub fn with_config(config: DeployQueueConfig) -> Self {
        Self {
            global_sem: Arc::new(Semaphore::new(config.max_concurrent_deploys)),
            queue_sem: Arc::new(Semaphore::new(config.max_queued_deploys)),
            config,
            server_records: Arc::new(Mutex::new(HashMap::new())),
            app_trigger_locks: Arc::new(Mutex::new(HashMap::new())),
            tracked: Arc::new(Mutex::new(HashMap::new())),
            next_task_id: AtomicU64::new(1),
            active_count: Arc::new(AtomicUsize::new(0)),
            peak_active: Arc::new(AtomicUsize::new(0)),
            queued_count: Arc::new(AtomicUsize::new(0)),
            peak_queued: Arc::new(AtomicUsize::new(0)),
            rejected_count: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn global_default() -> Arc<Self> {
        GLOBAL_DEFAULT_QUEUE
            .get_or_init(|| Arc::new(Self::new()))
            .clone()
    }

    pub fn config(&self) -> &DeployQueueConfig {
        &self.config
    }

    pub fn queued_counter_arc(&self) -> Arc<AtomicUsize> {
        self.queued_count.clone()
    }

    pub fn active_count(&self) -> usize {
        self.active_count.load(Ordering::SeqCst)
    }

    pub fn queued_count(&self) -> usize {
        self.queued_count.load(Ordering::SeqCst)
    }

    pub fn peak_active_count(&self) -> usize {
        self.peak_active.load(Ordering::SeqCst)
    }

    pub fn peak_queued_count(&self) -> usize {
        self.peak_queued.load(Ordering::SeqCst)
    }

    pub fn rejected_count(&self) -> usize {
        self.rejected_count.load(Ordering::SeqCst)
    }

    pub async fn tracked_count(&self) -> usize {
        self.tracked.lock().await.len()
    }

    pub async fn tracked_server_count(&self) -> usize {
        self.server_records.lock().await.len()
    }

    pub async fn lock_app(&self, app_id: &str) -> OwnedMutexGuard<()> {
        let mutex = {
            let mut map = self.app_trigger_locks.lock().await;
            let entry = map
                .entry(app_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone();
            if map.len() > self.config.max_tracked_servers.saturating_mul(4) {
                map.retain(|k, v| k == app_id || Arc::strong_count(v) > 1);
            }
            entry
        };
        mutex.lock_owned().await
    }

    pub async fn get_server_semaphore(&self, server_id: &str) -> Arc<Semaphore> {
        let now = Instant::now();
        let max_per_srv = self.config.max_deploys_per_server;
        let max_servers = self.config.max_tracked_servers;
        let entry_ttl = self.config.entry_ttl;
        let mut srvs = self.server_records.lock().await;
        let sem = {
            let rec = srvs.entry(server_id.to_string()).or_insert_with(|| ServerQueueRecord {
                semaphore: Arc::new(Semaphore::new(max_per_srv)),
                last_touched: now,
            });
            rec.last_touched = now;
            rec.semaphore.clone()
        };

        let can_evict = |r: &ServerQueueRecord| -> bool {
            Arc::strong_count(&r.semaphore) == 1 && r.semaphore.available_permits() == max_per_srv
        };
        srvs.retain(|_, v| !can_evict(v) || now.saturating_duration_since(v.last_touched) <= entry_ttl);
        let mut evictable = srvs.values().filter(|v| can_evict(v)).count();
        while srvs.len() > max_servers && evictable > 0 {
            if let Some(oldest) = srvs
                .iter()
                .filter(|(_, v)| can_evict(v))
                .min_by_key(|(_, v)| v.last_touched)
                .map(|(k, _)| k.clone())
            {
                srvs.remove(&oldest);
                evictable -= 1;
            } else {
                break;
            }
        }
        sem
    }

    pub async fn try_reserve_slot(&self, server_id: &str) -> Result<ReservedDeploySlot, QueueFullError> {
        let server_sem = self.get_server_semaphore(server_id).await;
        if let (Ok(srv_permit), Ok(glob_permit)) = (
            server_sem.clone().try_acquire_owned(),
            self.global_sem.clone().try_acquire_owned(),
        ) {
            return Ok(ReservedDeploySlot::Immediate {
                srv_permit,
                glob_permit,
            });
        }

        match self.queue_sem.clone().try_acquire_owned() {
            Ok(queue_permit) => Ok(ReservedDeploySlot::Queued {
                server_sem,
                queue_permit,
            }),
            Err(_) => {
                self.rejected_count.fetch_add(1, Ordering::SeqCst);
                Err(QueueFullError {
                    active: self.active_count(),
                    queued: self.queued_count(),
                    max_concurrent: self.config.max_concurrent_deploys,
                    max_queued: self.config.max_queued_deploys,
                })
            }
        }
    }

    pub async fn peek_has_queued_app(&self, app_id: &str) -> bool {
        let guard = self.tracked.lock().await;
        guard.values().any(|entry| {
            if entry.app_id != app_id {
                return false;
            }
            if let Some(ref handle) = entry.queue_slot {
                handle
                    .lock()
                    .map(|inner| inner.permit.is_some())
                    .unwrap_or(false)
            } else {
                false
            }
        })
    }

    /// Acquires `handoff_gate` on `old_deploy_id` and temporarily holds its `queue_permit` without
    /// releasing it to `queue_sem` and without sending cancellation until `tx.commit()` succeeds.
    pub async fn try_handoff_queued_slot(&self, old_deploy_id: &str) -> Option<TakenQueuedSlot> {
        let (handle, gate, server_sem, cancel_tx) = {
            let guard = self.tracked.lock().await;
            let entry = guard.get(old_deploy_id)?;
            (
                entry.queue_slot.as_ref()?.clone(),
                entry.handoff_gate.as_ref()?.clone(),
                entry.server_sem.as_ref()?.clone(),
                entry.cancel_tx.clone(),
            )
        };

        let handoff_guard = gate.lock_owned().await;
        let permit = {
            let mut inner = handle.lock().unwrap_or_else(|e| e.into_inner());
            let p = inner.permit.take()?;
            if inner.counted {
                inner.counted = false;
                self.queued_count.fetch_sub(1, Ordering::SeqCst);
            }
            p
        };

        Some(TakenQueuedSlot {
            old_deploy_id: old_deploy_id.to_string(),
            old_slot_handle: handle,
            _handoff_guard: handoff_guard,
            old_cancel_tx: cancel_tx,
            server_sem,
            permit: Some(permit),
            queued_counter: self.queued_count.clone(),
            peak_queued: self.peak_queued.clone(),
            committed: false,
        })
    }

    pub async fn register_task(
        &self,
        deploy_id: &str,
        app_id: &str,
        server_id: &str,
        queue_info: Option<(QueueSlotHandle, Arc<Mutex<()>>, Arc<Semaphore>)>,
    ) -> (DeployTaskRegistrationGuard, watch::Receiver<bool>) {
        let task_id = self.next_task_id.fetch_add(1, Ordering::SeqCst);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (queue_slot, handoff_gate, server_sem) = match queue_info {
            Some((q, g, s)) => (Some(q), Some(g), Some(s)),
            None => (None, None, None),
        };
        let entry = TrackedDeployEntry {
            app_id: app_id.to_string(),
            server_id: server_id.to_string(),
            task_id,
            cancel_tx,
            queue_slot,
            handoff_gate,
            server_sem,
        };
        self.tracked.lock().await.insert(deploy_id.to_string(), entry);
        let guard = DeployTaskRegistrationGuard {
            deploy_id: deploy_id.to_string(),
            task_id,
            tracked: self.tracked.clone(),
        };
        (guard, cancel_rx)
    }

    pub fn make_active_permit(
        &self,
        srv_permit: OwnedSemaphorePermit,
        glob_permit: OwnedSemaphorePermit,
    ) -> ActiveDeployPermit {
        let cur = self.active_count.fetch_add(1, Ordering::SeqCst) + 1;
        record_peak(&self.peak_active, cur);
        ActiveDeployPermit {
            _srv_permit: srv_permit,
            _glob_permit: glob_permit,
            active_counter: self.active_count.clone(),
        }
    }

    pub fn make_queued_guard(&self, queue_permit: OwnedSemaphorePermit) -> QueuedDeployGuard {
        QueuedDeployGuard::new(queue_permit, self.queued_count.clone(), &self.peak_queued)
    }

    pub async fn wait_for_active_slot(
        &self,
        server_sem: Arc<Semaphore>,
        queued_guard: QueuedDeployGuard,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> WaitForSlotResult {
        if *cancel_rx.borrow() {
            return WaitForSlotResult::Cancelled;
        }

        let acquire_fut = async {
            let s = server_sem.acquire_owned().await.ok()?;
            let g = self.global_sem.clone().acquire_owned().await.ok()?;
            Some((s, g))
        };

        let timeout_fut = async {
            if let Some(dur) = self.config.queue_wait_timeout {
                tokio::time::sleep(dur).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        let cancel_fut = async {
            while !*cancel_rx.borrow() {
                if cancel_rx.changed().await.is_err() {
                    break;
                }
            }
        };

        tokio::select! {
            biased;
            _ = cancel_fut => {
                WaitForSlotResult::Cancelled
            }
            _ = timeout_fut => {
                WaitForSlotResult::QueueTimeout
            }
            res = acquire_fut => {
                match res {
                    Some((srv_p, glob_p)) => {
                        // Serialize with any in-progress replacement transaction BEFORE inspecting slot ownership:
                        // if replacement fails & rolls back, permit is restored and this worker still promotes cleanly!
                        let _handoff_gate = queued_guard.handoff_gate.clone().lock_owned().await;
                        let still_owned = queued_guard.release_if_untransferred();
                        if !still_owned || *cancel_rx.borrow() {
                            drop((srv_p, glob_p));
                            return WaitForSlotResult::Cancelled;
                        }
                        WaitForSlotResult::Acquired(self.make_active_permit(srv_p, glob_p))
                    }
                    None => WaitForSlotResult::Cancelled,
                }
            }
        }
    }

    pub async fn cancel_deployment(&self, deploy_id: &str) -> bool {
        let mut guard = self.tracked.lock().await;
        if let Some(entry) = guard.remove(deploy_id) {
            let _ = entry.cancel_tx.send(true);
            return true;
        }
        false
    }

    pub async fn cancel_app(&self, app_id: &str) -> Vec<String> {
        let mut guard = self.tracked.lock().await;
        let ids: Vec<String> = guard
            .iter()
            .filter(|(_, e)| e.app_id == app_id)
            .map(|(k, _)| k.clone())
            .collect();
        for id in &ids {
            if let Some(entry) = guard.remove(id) {
                let _ = entry.cancel_tx.send(true);
            }
        }
        ids
    }

    pub async fn cancel_server(&self, server_id: &str) -> Vec<String> {
        let ids = {
            let mut guard = self.tracked.lock().await;
            let keys: Vec<String> = guard
                .iter()
                .filter(|(_, e)| e.server_id == server_id)
                .map(|(k, _)| k.clone())
                .collect();
            for k in &keys {
                if let Some(entry) = guard.remove(k) {
                    let _ = entry.cancel_tx.send(true);
                }
            }
            keys
        };
        self.server_records.lock().await.remove(server_id);
        ids
    }
}
