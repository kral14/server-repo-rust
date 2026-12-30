use axum::{
    extract::{Path as AxumPath, Query, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use uuid::Uuid;
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use crate::models::{Application, Deployment, Server};
use crate::utils::add_activity_log_pro;
use crate::AppState;

static APP_CONTAINER_LOCKS: OnceLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();

fn get_app_container_lock(app_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let map_mutex = APP_CONTAINER_LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map_mutex.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(app_id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

pub fn deploy_router() -> Router<AppState> {
    Router::new()
        .route("/queue-status", get(get_deploy_queue_status))
        .route("/:app_id", post(trigger_deployment))
        .route("/cancel/:deploy_id", post(cancel_deployment))
}

#[derive(serde::Serialize)]
pub struct DeployQueueStatusResponse {
    pub active: usize,
    pub queued: usize,
    pub max_concurrent: usize,
    pub max_per_server: usize,
    pub max_queued: usize,
    pub rejected_total: usize,
}

pub async fn get_deploy_queue_status(
    State(state): State<AppState>,
) -> Json<DeployQueueStatusResponse> {
    let cfg = state.deploy_queue.config();
    Json(DeployQueueStatusResponse {
        active: state.deploy_queue.active_count(),
        queued: state.deploy_queue.queued_count(),
        max_concurrent: cfg.max_concurrent_deploys,
        max_per_server: cfg.max_deploys_per_server,
        max_queued: cfg.max_queued_deploys,
        rejected_total: state.deploy_queue.rejected_count(),
    })
}

pub fn deployments_router() -> Router<AppState> {
    Router::new()
        .route("/:app_id", get(list_deployments))
        .route("/single/:deploy_id", get(get_deployment))
        .route("/single/:deploy_id/logs", get(get_deployment_logs))
        .route("/cancel/:deploy_id", post(cancel_deployment))
        .route("/:deploy_id/cancel", post(cancel_deployment))
}

#[derive(serde::Deserialize)]
pub struct DeployQuery {
    pub no_cache: Option<bool>,
}

#[derive(serde::Deserialize)]
pub struct ListDeploymentsQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(serde::Deserialize)]
pub struct DeploymentLogsQuery {
    pub offset: Option<i64>,
    pub limit: Option<usize>,
    pub revision: Option<i64>,
}

#[derive(Debug)]
pub enum DeployTriggerError {
    NotFound(String),
    QueueFull(crate::deploy_queue::QueueFullError),
    Internal(String),
}

impl std::fmt::Display for DeployTriggerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeployTriggerError::NotFound(m) | DeployTriggerError::Internal(m) => write!(f, "{}", m),
            DeployTriggerError::QueueFull(q) => write!(f, "{}", q.message()),
        }
    }
}

impl DeployTriggerError {
    pub fn into_http(self) -> (StatusCode, String) {
        match self {
            DeployTriggerError::NotFound(err) => (StatusCode::NOT_FOUND, err),
            DeployTriggerError::QueueFull(q) => (
                StatusCode::TOO_MANY_REQUESTS,
                serde_json::json!({
                    "error": "queue_full",
                    "message": q.message(),
                    "active": q.active,
                    "queued": q.queued,
                    "max_concurrent": q.max_concurrent,
                    "max_queued": q.max_queued,
                })
                .to_string(),
            ),
            DeployTriggerError::Internal(err) => {
                if err.to_lowercase().contains("not found") {
                    (StatusCode::NOT_FOUND, err)
                } else {
                    (StatusCode::INTERNAL_SERVER_ERROR, err)
                }
            }
        }
    }
}

pub async fn trigger_deployment(
    State(state): State<AppState>,
    AxumPath(app_id): AxumPath<String>,
    Query(query): Query<DeployQuery>,
) -> Result<Json<Deployment>, (StatusCode, String)> {
    let no_cache = query.no_cache.unwrap_or(false);
    trigger_deployment_with_queue(state.db, state.executor, state.deploy_queue, app_id, no_cache)
        .await
        .map(Json)
        .map_err(|e| e.into_http())
}

/// Stateless test/compatibility wrapper when no shared `DeployQueueManager` is supplied.
/// Production endpoints (`trigger_deployment`, `git_watcher`, `applications`) always pass `state.deploy_queue`.
pub async fn trigger_deployment_impl(
    db: SqlitePool,
    executor: std::sync::Arc<dyn crate::executor::CommandExecutor>,
    app_id: String,
    no_cache: bool,
) -> Result<Deployment, String> {
    trigger_deployment_with_queue(
        db,
        executor,
        std::sync::Arc::new(crate::deploy_queue::DeployQueueManager::new()),
        app_id,
        no_cache,
    )
    .await
    .map_err(|e| e.to_string())
}

pub async fn trigger_deployment_with_queue(
    db: SqlitePool,
    executor: std::sync::Arc<dyn crate::executor::CommandExecutor>,
    deploy_queue: std::sync::Arc<crate::deploy_queue::DeployQueueManager>,
    app_id: String,
    no_cache: bool,
) -> Result<Deployment, DeployTriggerError> {
    let _app_lock = deploy_queue.lock_app(&app_id).await;
    let id = Uuid::new_v4().to_string();

    let app = match sqlx::query_as::<_, Application>("SELECT * FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_optional(&db)
        .await
    {
        Ok(Some(a)) => a,
        Ok(None) => return Err(DeployTriggerError::NotFound("Application not found".to_string())),
        Err(e) => return Err(DeployTriggerError::Internal(e.to_string())),
    };

    let server = match sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&app.server_id)
        .fetch_optional(&db)
        .await
    {
        Ok(Some(s)) => s,
        Ok(None) => return Err(DeployTriggerError::NotFound("Target server not found".to_string())),
        Err(e) => return Err(DeployTriggerError::Internal(e.to_string())),
    };

    if let Err(err) = crate::utils::validate_application_fields(
        &app.name,
        &app.repo_url,
        &app.branch,
        app.deploy_type.as_deref(),
        app.registry_image.as_deref(),
        app.dockerfile_path.as_deref(),
        app.target.as_deref(),
        app.work_dir.as_deref(),
        app.build_command.as_deref(),
        app.run_command.as_deref(),
        app.entrypoint.as_deref(),
        app.command.as_deref(),
        app.memory_limit.as_deref(),
        app.cpu_limit,
        app.env_vars.as_deref(),
    ) {
        return Err(DeployTriggerError::Internal(format!("Təhlükəli və ya etibarsız tətbiq parametri ilə deploy qadağandır: {}", err)));
    }

    let direct_slot = deploy_queue.try_reserve_slot(&app.server_id).await;
    if let Err(ref q_err) = direct_slot {
        if !deploy_queue.peek_has_queued_app(&app_id).await {
            return Err(DeployTriggerError::QueueFull(q_err.clone()));
        }
    }

    let mut tx = crate::db::ImmediateTx::begin(&db).await.map_err(DeployTriggerError::Internal)?;

    // Silinmə ilə yarış şəraitini bağlamaq üçün əməliyyat daxilində tətbiq və serverin mövcudluğunu təsdiqləyirik
    let app_exists: Option<(String,)> = sqlx::query_as("SELECT id FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|e| DeployTriggerError::Internal(e.to_string()))?;
    if app_exists.is_none() {
        let _ = tx.rollback().await;
        return Err(DeployTriggerError::NotFound("Application not found".to_string()));
    }

    let srv_exists: Option<(String,)> = sqlx::query_as("SELECT id FROM servers WHERE id = ?")
        .bind(&app.server_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|e| DeployTriggerError::Internal(e.to_string()))?;
    if srv_exists.is_none() {
        let _ = tx.rollback().await;
        return Err(DeployTriggerError::NotFound("Target server not found".to_string()));
    }

    let mut taken_handoff: Option<crate::deploy_queue::TakenQueuedSlot> = None;
    let mut direct_reserved: Option<crate::deploy_queue::ReservedDeploySlot> = match direct_slot {
        Ok(s) => Some(s),
        Err(q_err) => {
            // Dolu növbədə eyni tətbiqin köhnə queued işindən icazəni atomik olaraq ələ keçiririk
            // (heç vaxt queue_sem-ə qaytarılmır, rəqib sorğu tuta bilməz).
            let db_queued_ids: Vec<(String,)> = sqlx::query_as(
                "SELECT id FROM deployments WHERE application_id = ? AND status = 'queued'"
            )
            .bind(&app_id)
            .fetch_all(tx.conn())
            .await
            .unwrap_or_default();

            for (qid,) in &db_queued_ids {
                if let Some(taken) = deploy_queue.try_handoff_queued_slot(qid).await {
                    taken_handoff = Some(taken);
                    break;
                }
            }

            if taken_handoff.is_some() {
                None
            } else {
                match deploy_queue.try_reserve_slot(&app.server_id).await {
                    Ok(s) => Some(s),
                    Err(_) => {
                        let _ = tx.rollback().await;
                        return Err(DeployTriggerError::QueueFull(q_err));
                    }
                }
            }
        }
    };

    let is_queued = if let Some(ref s) = direct_reserved {
        matches!(s, crate::deploy_queue::ReservedDeploySlot::Queued { .. })
    } else {
        true // handoff həmişə mövcud növbə icazəsini ötürür
    };
    let initial_dep_status = if is_queued { "queued" } else { "building" };
    let initial_app_status = if is_queued { "queued" } else { "deploying" };
    let initial_logs = if is_queued {
        "Queued: waiting for available deploy slot...\n".to_string()
    } else {
        "Starting deployment...\n".to_string()
    };

    let cancelled_ids: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, status FROM deployments WHERE application_id = ? AND status IN ('queued', 'building', 'deploying')"
    )
    .bind(&app_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|e| DeployTriggerError::Internal(format!("Failed to fetch pending deployments for cancellation: {}", e)))?;

    if let Err(e) = sqlx::query(
        "UPDATE deployments SET status = 'cancelled', finished_at = COALESCE(finished_at, CURRENT_TIMESTAMP) WHERE application_id = ? AND status = 'queued'"
    )
    .bind(&app_id)
    .execute(tx.conn())
    .await
    {
        let _ = tx.rollback().await;
        return Err(DeployTriggerError::Internal(format!("Failed to cancel queued deployments: {}", e)));
    }

    if let Err(e) = sqlx::query("UPDATE deployments SET status = 'cancelled' WHERE application_id = ? AND (status = 'building' OR status = 'deploying')")
        .bind(&app_id)
        .execute(tx.conn())
        .await
    {
        let _ = tx.rollback().await;
        return Err(DeployTriggerError::Internal(format!("Failed to cancel previous deployments: {}", e)));
    }

    let deployment = Deployment {
        id: id.clone(),
        application_id: app_id.clone(),
        status: initial_dep_status.to_string(),
        logs: initial_logs,
        created_at: String::new(),
    };

    let init_bytes = deployment.logs.len() as i64;
    let ins_res = match sqlx::query(
        "INSERT INTO deployments (id, application_id, status, logs, log_bytes, created_at) VALUES (?, ?, ?, ?, ?, CURRENT_TIMESTAMP)"
    )
    .bind(&deployment.id)
    .bind(&deployment.application_id)
    .bind(&deployment.status)
    .bind(&deployment.logs)
    .bind(init_bytes)
    .execute(tx.conn())
    .await
    {
        Ok(r) => Ok(r),
        Err(e) if e.to_string().contains("log_bytes") => {
            sqlx::query(
                "INSERT INTO deployments (id, application_id, status, logs, created_at) VALUES (?, ?, ?, ?, CURRENT_TIMESTAMP)"
            )
            .bind(&deployment.id)
            .bind(&deployment.application_id)
            .bind(&deployment.status)
            .bind(&deployment.logs)
            .execute(tx.conn())
            .await
        }
        Err(e) => Err(e),
    };

    if let Err(e) = ins_res {
        let _ = tx.rollback().await;
        return Err(DeployTriggerError::Internal(format!("Failed to insert deployment: {}", e)));
    }

    let upd_app_res = match sqlx::query(
        "UPDATE applications 
         SET status = ?,
             current_deployment_id = ?,
             deploy_generation = COALESCE(deploy_generation, 0) + 1,
             runtime_error = NULL
         WHERE id = ?"
    )
    .bind(initial_app_status)
    .bind(&deployment.id)
    .bind(&app_id)
    .execute(tx.conn())
    .await
    {
        Ok(r) => Ok(r),
        Err(e) if e.to_string().contains("runtime_error") => {
            sqlx::query(
                "UPDATE applications 
                 SET status = ?,
                     current_deployment_id = ?,
                     deploy_generation = COALESCE(deploy_generation, 0) + 1
                 WHERE id = ?"
            )
            .bind(initial_app_status)
            .bind(&deployment.id)
            .bind(&app_id)
            .execute(tx.conn())
            .await
        }
        Err(e) => Err(e),
    };
    if let Err(e) = upd_app_res {
        let _ = tx.rollback().await;
        return Err(DeployTriggerError::Internal(format!("Failed to update application status: {}", e)));
    }

    // Slot və task qeydiyyatını COMMIT-dən ƏVVƏL hazırlayırıq ki, paralel silmə (delete_application/server)
    // commit-lə qeydiyyat arasına düşüb yeni işi qaça bilməsin.
    // QEYD: Handoff halında köhnə işin ləğv siqnalı (`complete_after_commit`) YALNIZ `tx.commit()` uğurlu
    // olduqdan sonra göndərilir; commit/hook uğursuz olarsa `TakenQueuedSlot::drop` icazəni köhnə işə bərpa edir.
    let (slot_state, queue_info) = if let Some(ref taken) = taken_handoff {
        let qguard = crate::deploy_queue::QueuedDeployGuard::new_deferred(deploy_queue.queued_counter_arc());
        let server_sem = taken.server_sem();
        let qinfo = (qguard.slot_handle(), qguard.handoff_gate(), server_sem.clone());
        (Err((server_sem, qguard)), Some(qinfo))
    } else {
        match direct_reserved.take().expect("reserved slot must exist") {
            crate::deploy_queue::ReservedDeploySlot::Immediate { srv_permit, glob_permit } => {
                (Ok(deploy_queue.make_active_permit(srv_permit, glob_permit)), None)
            }
            crate::deploy_queue::ReservedDeploySlot::Queued { server_sem, queue_permit } => {
                let qguard = deploy_queue.make_queued_guard(queue_permit);
                let qinfo = (qguard.slot_handle(), qguard.handoff_gate(), server_sem.clone());
                (Err((server_sem, qguard)), Some(qinfo))
            }
        }
    };

    let (reg_guard, queue_cancel_rx) = deploy_queue
        .register_task(&id, &app_id, &server.id, queue_info)
        .await;
    let _cancel_rx = executor.register_deployment(&id).await;

    // Deterministik test hook-u: slot götürüldükdən sonra, commit-dən əvvəl SQL/commit xətasını simulyasiya etmək üçün
    if let Err(hook_err) = executor.before_deploy_commit_after_slot_hook(&id).await {
        let _ = tx.rollback().await;
        executor.unregister_deployment(&id).await;
        drop(taken_handoff);
        return Err(DeployTriggerError::Internal(hook_err));
    }

    // 1. Transaction commit olunur (uğursuz olarsa taken_handoff köhnə işi bərpa edir, reg_guard və slot_state təmizlənir)
    if let Err(e) = tx.commit().await {
        executor.unregister_deployment(&id).await;
        drop(taken_handoff);
        return Err(DeployTriggerError::Internal(e));
    }

    // 2. YALNIZ uğurlu COMMIT-dən sonra köhnə queued işin icazəsi tam ötürülür və ləğv siqnalı göndərilir!
    if let Some(taken) = taken_handoff {
        if let Err((_, ref qguard)) = slot_state {
            let _ = taken.complete_after_commit(qguard);
        }
    }

    // 3. Köhnə işçilərə ləğv siqnalları YALNIZ uğurlu COMMIT-dən sonra göndərilir!
    for (cid, _) in &cancelled_ids {
        let _ = executor.signal_cancellation(cid).await;
        let _ = deploy_queue.cancel_deployment(cid).await;
    }

    // Deterministik test baryeri (commit-dən dərhal sonra, worker başlamazdan əvvəl silmə yarışını yoxlamaq üçün)
    executor.after_deploy_commit_before_worker_hook(&id).await;
    if *queue_cancel_rx.borrow() {
        executor.unregister_deployment(&id).await;
        return Ok(deployment);
    }

    add_activity_log_pro(
        &db,
        &if is_queued {
            format!("Deploy növbəyə alındı: '{}' (Server: {})", app.name, server.name)
        } else {
            format!("Deploy başladıldı: '{}' (Server: {})", app.name, server.name)
        },
        "info",
        Some("Deploy"),
        Some("admin"),
        Some(&app_id),
        None,
    )
    .await;

    let db_clone = db.clone();
    let executor_clone = executor.clone();
    let deploy_queue_clone = deploy_queue.clone();
    let deploy_id = id.clone();
    let app_id_clone = app_id.clone();
    
    tokio::spawn(async move {
        let _reg_guard = reg_guard;
        let _active_permit: crate::deploy_queue::ActiveDeployPermit = match slot_state {
            Ok(permit) => {
                if *queue_cancel_rx.borrow() {
                    finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "cancelled").await;
                    return;
                }
                if let Ok(Some((status,))) = sqlx::query_as::<_, (String,)>("SELECT status FROM deployments WHERE id = ?")
                    .bind(&deploy_id)
                    .fetch_optional(&db_clone)
                    .await
                {
                    if status == "cancelled" {
                        finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "cancelled").await;
                        return;
                    }
                } else {
                    executor_clone.unregister_deployment(&deploy_id).await;
                    return;
                }
                permit
            }
            Err((server_sem, queued_guard)) => {
                match deploy_queue_clone.wait_for_active_slot(server_sem, queued_guard, queue_cancel_rx.clone()).await {
                    crate::deploy_queue::WaitForSlotResult::Acquired(permit) => {
                        if *queue_cancel_rx.borrow() {
                            drop(permit);
                            let _ = sqlx::query(
                                "UPDATE deployments SET status = 'cancelled', finished_at = COALESCE(finished_at, CURRENT_TIMESTAMP) WHERE id = ? AND status IN ('queued', 'cancelled')"
                            )
                            .bind(&deploy_id)
                            .execute(&db_clone)
                            .await;
                            let _ = sqlx::query(
                                "UPDATE applications SET status = 'stopped' WHERE id = ? AND current_deployment_id = ? AND status = 'queued'"
                            )
                            .bind(&app_id_clone)
                            .bind(&deploy_id)
                            .execute(&db_clone)
                            .await;
                            executor_clone.unregister_deployment(&deploy_id).await;
                            return;
                        }
                        let promo_rows = sqlx::query(
                            "UPDATE deployments SET status = 'building' WHERE id = ? AND status = 'queued'"
                        )
                        .bind(&deploy_id)
                        .execute(&db_clone)
                        .await
                        .map(|r| r.rows_affected())
                        .unwrap_or(0);

                        if promo_rows == 0 {
                            drop(permit);
                            let _ = sqlx::query(
                                "UPDATE deployments SET finished_at = COALESCE(finished_at, CURRENT_TIMESTAMP) WHERE id = ? AND status = 'cancelled' AND finished_at IS NULL"
                            )
                            .bind(&deploy_id)
                            .execute(&db_clone)
                            .await;
                            executor_clone.unregister_deployment(&deploy_id).await;
                            return;
                        }

                        let _ = sqlx::query(
                            "UPDATE applications SET status = 'deploying' WHERE id = ? AND current_deployment_id = ? AND status = 'queued'"
                        )
                        .bind(&app_id_clone)
                        .bind(&deploy_id)
                        .execute(&db_clone)
                        .await;
                        permit
                    }
                    crate::deploy_queue::WaitForSlotResult::Cancelled => {
                        let _ = sqlx::query(
                            "UPDATE deployments SET status = 'cancelled', finished_at = COALESCE(finished_at, CURRENT_TIMESTAMP) WHERE id = ? AND status IN ('queued', 'cancelled')"
                        )
                        .bind(&deploy_id)
                        .execute(&db_clone)
                        .await;
                        let _ = sqlx::query(
                            "UPDATE applications SET status = 'stopped' WHERE id = ? AND current_deployment_id = ? AND status = 'queued'"
                        )
                        .bind(&app_id_clone)
                        .bind(&deploy_id)
                        .execute(&db_clone)
                        .await;
                        executor_clone.unregister_deployment(&deploy_id).await;
                        return;
                    }
                    crate::deploy_queue::WaitForSlotResult::QueueTimeout => {
                        let msg = "Queued: waiting for available deploy slot...\n[TIMEOUT] Deploy növbəsində gözləmə müddəti bitdi.\n";
                        let _ = update_logs_helper(&db_clone, &deploy_id, msg).await;
                        finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                        return;
                    }
                }
            }
        };

        // SSH/Key-prep başlamazdan əvvəl tətbiq/server/deployment-in hələ silinmədiyini və ləğv olunmadığını yoxlayırıq
        let alive: bool = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM deployments d \
             INNER JOIN applications a ON d.application_id = a.id \
             INNER JOIN servers s ON a.server_id = s.id \
             WHERE d.id = ? AND d.status IN ('building', 'deploying')"
        )
        .bind(&deploy_id)
        .fetch_one(&db_clone)
        .await
        .unwrap_or(0)
            > 0;

        if !alive || *queue_cancel_rx.borrow() {
            executor_clone.unregister_deployment(&deploy_id).await;
            return;
        }

        let logs = std::sync::Arc::new(tokio::sync::Mutex::new(format!("Connecting to server {} ({})...\n", server.name, server.ip)));
        {
            let lock = logs.lock().await;
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
        }

        let _key_guard = if crate::ssh::is_local_server(&server) {
            None
        } else {
            match crate::ssh::resolve_server_ssh_key_guard_async(&db_clone, &server, &deploy_id).await {
                Ok(g) => Some(g),
                Err(e) => {
                    let mut lock = logs.lock().await;
                    lock.push_str(&format!("[FATAL ERROR] SSH açarı hazırlana bilmədi: {}\n", e));
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                    finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                    return;
                }
            }
        };
        let temp_key_path = _key_guard.as_ref().map(|g| g.path().to_string()).unwrap_or_default();

        {
            let mut lock = logs.lock().await;
            lock.push_str(&format!("[0/5] Port toqquşması və Firewall icazəsi yoxlanılır (Port: {})...\n", app.port));
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
        }

        let port_check_cmd = if crate::ssh::is_local_server(&server) {
            format!(
                "other_container=$(docker ps --format '{{{{.Names}}}}\t{{{{.Ports}}}}' | grep -E \":{}\\->\" | awk '{{print $1}}' | grep -v \"^{}$\"); \
                 if [ ! -z \"$other_container\" ]; then \
                     echo \"===PORT_CONFLICT:$other_container===\"; \
                 elif docker port {} {}/tcp 2>/dev/null | grep -qE ':{}$'; then \
                     echo \"===PORT_OK===\"; \
                 elif docker run --rm -p {}:{} alpine:3.18 true 2>&1 | grep -q \"port is already allocated\"; then \
                     echo \"===PORT_CONFLICT:unknown===\"; \
                 else \
                     echo \"===PORT_OK===\"; \
                 fi",
                app.port, app.name, crate::utils::shell_escape(&app.name),
                app.port, app.port, app.port, app.port
            )
        } else {
            format!(
                "conflict_container=$(sudo docker ps --format '{{{{.Names}}}}\t{{{{.Ports}}}}' | grep -E \":{}\\->\" | awk '{{print $1}}' | grep -v \"^{}$\"); \
                 if [ ! -z \"$conflict_container\" ]; then \
                     echo \"===PORT_CONFLICT:$conflict_container===\"; \
                 elif sudo ss -tulpn | grep -E \":{}\\b\" | grep -v \"docker-proxy\" | grep -q \":{}\"; then \
                     echo \"===PORT_CONFLICT_SYSTEM===\"; \
                 elif sudo ufw status 2>/dev/null | grep -q \"Status: active\" && ! sudo ufw status | grep -q \"{}/tcp\"; then \
                     echo \"===FIREWALL_BLOCKED===\"; \
                 else \
                     echo \"===PORT_OK===\"; \
                 fi",
                app.port, app.name, app.port, app.port, app.port
            )
        };

        let mut port_ok = false;
        let mut err_msg = String::new();

        let check_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
        let check_res = run_ssh_cmd_stream_server_helper(
            &executor_clone,
            &server,
            &temp_key_path,
            port_check_cmd,
            db_clone.clone(),
            deploy_id.clone(),
            check_logs.clone(),
        )
        .await;

        let is_cancelled_now = sqlx::query_scalar::<_, String>("SELECT status FROM deployments WHERE id = ?")
            .bind(&deploy_id)
            .fetch_optional(&db_clone)
            .await
            .ok()
            .flatten()
            .map(|s| s == "cancelled")
            .unwrap_or(false);

        if is_cancelled_now {
            let check_output = check_logs.lock().await;
            if !check_output.trim().is_empty() {
                let mut lock = logs.lock().await;
                lock.push_str(&check_output);
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            }
            let _ = std::fs::remove_file(&temp_key_path);
            finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "cancelled").await;
            return;
        }

        let check_output = check_logs.lock().await.clone();
        match check_res {
            Ok(true) => {
                if check_output.contains("===PORT_CONFLICT:") {
                    let conflict_name = check_output
                        .split("===PORT_CONFLICT:")
                        .nth(1)
                        .and_then(|s| s.split("===").next())
                        .unwrap_or("başqa konteyner")
                        .trim();
                    err_msg = format!(
                        "\n============================================================\n\
                         ❌ [PORT TOQQUŞMASI / PORT CONFLICT]\n\
                         Serverdə ({}) {} portu artıq '{}' adlı konteyner tərəfindən istifadə olunur!\n\
                         Eyni serverdə eyni port üzərində iki fərqli layihə işləyə bilməz.\n\
                         💡 Zəhmət olmasa layihə sazlamalarından (Settings) PORT dəyərini boş bir porta dəyişin (Məs: 8083, 8084 və s.)\n\
                         ============================================================\n\n",
                        server.ip, app.port, conflict_name
                    );
                } else if check_output.contains("===PORT_CONFLICT_SYSTEM===") {
                    err_msg = format!(
                        "\n============================================================\n\
                         ❌ [PORT TOQQUŞMASI / PORT CONFLICT]\n\
                         Serverdə ({}) {} portu artıq daxili sistem xidməti tərəfindən dinlənilir!\n\
                         💡 Zəhmət olmasa layihə sazlamalarından (Settings) PORT dəyərini başqa bir porta dəyişin.\n\
                         ============================================================\n\n",
                        server.ip, app.port
                    );
                } else if check_output.contains("===FIREWALL_BLOCKED===") {
                    err_msg = format!("[ERROR] Port {} uzaq server firewall-u (UFW) tərəfindən bloklanıb! Zəhmət olmasa portu açın.\n", app.port);
                } else if check_output.contains("===PORT_OK===") {
                    port_ok = true;
                } else {
                    err_msg = "[ERROR] Port yoxlaması tamamlanmadı: serverdən gözlənilən təsdiq cavabı (PORT_OK) alınmadı.\n".to_string();
                }
            }
            Ok(false) => {
                err_msg = if check_output.trim().is_empty() {
                    "[ERROR] Port yoxlaması uğursuz oldu (SSH əmri qeyri-sıfır statusla bitdi).\n".to_string()
                } else {
                    format!("[ERROR] Port yoxlaması uğursuz oldu:\n{}\n", check_output.trim())
                };
            }
            Err(e) => {
                err_msg = format!("[ERROR] Port yoxlaması icra edilə bilmədi: {}\n", e);
            }
        }

        if !port_ok {
            let mut lock = logs.lock().await;
            lock.push_str(&err_msg);
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            let _ = std::fs::remove_file(&temp_key_path);
            finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
            return;
        }

        {
            let mut lock = logs.lock().await;
            lock.push_str("✅ Port yoxlanışı uğurla keçdi (Port toqquşması və ya bloklanma yoxdur).\n");
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
        }

        {
            let mut lock = logs.lock().await;
            lock.push_str("[1/5] Preparing uzaq server directory & requirements...\n");
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
        }
        
        let prep_cmd = "sudo mkdir -p /data/masterdeploy/apps && sudo chown -R $USER:$USER /data/masterdeploy".to_string();
        match run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, prep_cmd, db_clone.clone(), deploy_id.clone(), logs.clone()).await {
            Ok(true) => {
                let mut lock = logs.lock().await;
                lock.push_str("[SUCCESS] Workspace directory created.\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            }
            _ => {
                let mut lock = logs.lock().await;
                lock.push_str("[ERROR] Directory prep failed.\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                let _ = std::fs::remove_file(&temp_key_path);
                finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                return;
            }
        }

        let deploy_type = app.deploy_type.clone().unwrap_or_else(|| "git".to_string());
        if deploy_type == "image" {
            let reg_img = app.registry_image.clone().unwrap_or_default();
            {
                let mut lock = logs.lock().await;
                lock.push_str(&format!("[2/5] Registry imici uzaq serverə çəkilir (Image: {})...\n", reg_img));
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            }

            let token_row: Option<(String,)> = sqlx::query_as("SELECT value FROM settings WHERE key = 'github_token'")
                .fetch_optional(&db_clone)
                .await
                .unwrap_or_default();
            let github_token = token_row.map(|r| r.0).unwrap_or_default();

            {
                let mut lock = logs.lock().await;
                lock.push_str("[DEBUG] GHCR-a daxil olunur (docker login via stdin)...\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            }

            if !github_token.trim().is_empty() {
                let stdin_token = format!("{}\n", github_token.trim());
                let _ = executor_clone
                    .run_ssh_stream_with_stdin(
                        &server,
                        &temp_key_path,
                        "sudo docker login ghcr.io -u kral14 --password-stdin",
                        Some(&stdin_token),
                        logs.clone(),
                        &deploy_id,
                        Some(db_clone.clone()),
                    )
                    .await;
            } else {
                let mut lock = logs.lock().await;
                lock.push_str("[INFO] GitHub token tapılmadı, anonim pull cəhdi edilir...\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            }

            let pull_cmd = format!("sudo docker pull {}", crate::utils::shell_escape(&reg_img));
            match run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, pull_cmd, db_clone.clone(), deploy_id.clone(), logs.clone()).await {
                Ok(true) => {
                    let mut lock = logs.lock().await;
                    lock.push_str("[SUCCESS] Registry imici uğurla çəkildi.\n");
                    lock.push_str("[3/5] Docker build mərhələsi keçildi (Hazır imic istifadə olunur).\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }
                _ => {
                    let mut lock = logs.lock().await;
                    lock.push_str("[ERROR] Docker pull command failed. Registry imici mövcud deyil və ya giriş icazəsi yoxdur.\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                    let _ = std::fs::remove_file(&temp_key_path);
                    finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                    return;
                }
            }

            if let Err(preflight_err) = perform_preflight_env_and_service_checks(&executor_clone, &app, &server, &temp_key_path, &db_clone, &deploy_id, &logs, false).await {
                let mut lock = logs.lock().await;
                lock.push_str(&format!("\n[XƏTA] Deploy dayandırıldı: {}\n", preflight_err));
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                let _ = std::fs::remove_file(&temp_key_path);
                finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                return;
            }
        } else {
            let branch = if app.branch.trim().is_empty() {
                "main".to_string()
            } else {
                app.branch.trim().to_string()
            };

            let clean_repo_url = app.repo_url.trim();
            if clean_repo_url.is_empty() {
                let mut lock = logs.lock().await;
                lock.push_str("[ERROR] Git Repository URL boşdur! Zəhmət olmasa tətbiq sazlamalarından düzgün Git Repo URL qeyd edin.\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                let _ = std::fs::remove_file(&temp_key_path);
                finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                return;
            }

            {
                let mut lock = logs.lock().await;
                lock.push_str(&format!("[2/5] Git repository klonlanır (Branch: {})...\n", branch));
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            }
            
            let gh_token = crate::github::for_app(&db_clone, &app.id).await;
            let token_str = gh_token.as_deref();
            let repo_clone_url = crate::utils::format_github_repo_url(clean_repo_url, token_str);

            let git_cmd = build_git_clone_or_update_cmd(&app.name, &repo_clone_url, &branch);
            
            match run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, git_cmd, db_clone.clone(), deploy_id.clone(), logs.clone()).await {
                Ok(true) => {
                    let mut lock = logs.lock().await;
                    lock.push_str("[SUCCESS] Repository cloned/updated successfully.\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }
                _ => {
                    let mut lock = logs.lock().await;
                    lock.push_str("[ERROR] Git command execution failed.\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                    let _ = std::fs::remove_file(&temp_key_path);
                    finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                    return;
                }
            }

            if let Err(preflight_err) = perform_preflight_env_and_service_checks(&executor_clone, &app, &server, &temp_key_path, &db_clone, &deploy_id, &logs, true).await {
                let mut lock = logs.lock().await;
                lock.push_str(&format!("\n[XƏTA] Deploy dayandırıldı: {}\n", preflight_err));
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                let _ = std::fs::remove_file(&temp_key_path);
                finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                return;
            }

            {
                let mut lock = logs.lock().await;
                if no_cache {
                    lock.push_str("[3/5] Docker image build prosesi başladılır (Rebuild: Keşsiz / No-Cache tam təmiz yığım)...\n");
                } else {
                    lock.push_str("[3/5] Docker image build prosesi başladılır (Sürətli: Docker keşi istifadə olunur)...\n");
                }
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            }

            let mut docker_env_instructions = String::new();
            if let Some(ref env_vars_str) = app.env_vars {
                for line in env_vars_str.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() || trimmed.starts_with('#') {
                        continue;
                    }
                    if let Some(eq_idx) = trimmed.find('=') {
                        let k = trimmed[..eq_idx].trim();
                        let v = trimmed[eq_idx + 1..].trim();
                        let escaped_v = v
                            .replace('\n', "")
                            .replace('\r', "")
                            .replace('\\', "\\\\")
                            .replace('"', "\\\"");
                        docker_env_instructions.push_str(&format!("ENV {}=\"{}\"\n", k, escaped_v));
                    }
                }
            }

            let build_pack_type = app.build_pack_type.clone().unwrap_or_else(|| "dockerfile".to_string());
            
            let build_cmd = if build_pack_type == "buildpack" {
                {
                    let mut lock = logs.lock().await;
                    lock.push_str("Buildpack seçilib. Layihə tipi təyin olunur...\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }

                let bc = app.build_command.clone().unwrap_or_default();
                let rc = app.run_command.clone().unwrap_or_default();
                build_buildpack_dockerfile_cmd(
                    &app.name,
                    app.port,
                    no_cache,
                    &docker_env_instructions,
                    &bc,
                    &rc,
                )
            } else {
                let df_path = app.dockerfile_path.clone().unwrap_or_default();
                let df_file = if df_path.trim().is_empty() { "Dockerfile".to_string() } else { df_path.trim().to_string() };
                build_dockerfile_mode_cmd(&app.name, &df_file, app.target.as_deref(), no_cache)
            };
            
            match run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, build_cmd, db_clone.clone(), deploy_id.clone(), logs.clone()).await {
                Ok(true) => {
                    let mut lock = logs.lock().await;
                    lock.push_str("[SUCCESS] Docker image yığıldı (built).\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }
                _ => {
                    let mut lock = logs.lock().await;
                    lock.push_str("[ERROR] Docker build failed.\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                    let _ = std::fs::remove_file(&temp_key_path);
                    finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                    return;
                }
            }
        }

        let container_lock = get_app_container_lock(&app_id_clone);
        let _app_container_guard = container_lock.lock().await;
        if !is_deployment_owner(&db_clone, &app_id_clone, &deploy_id).await
            || is_deployment_cancelled(&db_clone, &deploy_id).await
        {
            let _ = std::fs::remove_file(&temp_key_path);
            finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "cancelled").await;
            return;
        }

        {
            let mut lock = logs.lock().await;
            lock.push_str("[4/5] Köhnə konteynerlər təmizlənir...\n");
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
        }
        
        let mut old_image_id = String::new();
        let esc_app_name = crate::utils::shell_escape(&app.name);
        let inspect_old_cmd = format!(
            "sudo docker inspect --type container --format 'SHA: {{{{.Image}}}} | İmic: {{{{.Config.Image}}}} | Yaradılma: {{{{.Created}}}} | Başlama: {{{{.State.StartedAt}}}}' {} 2>/dev/null || echo 'Tapılmadı'",
            esc_app_name
        );
        let old_image_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
        let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, inspect_old_cmd, db_clone.clone(), String::new(), old_image_logs.clone()).await;
        let old_image_info = old_image_logs.lock().await.trim().to_string();
        if !old_image_info.is_empty() && old_image_info != "Tapılmadı" {
            if old_image_info.contains("SHA: ") {
                if let Some(sha_part) = old_image_info.split('|').next() {
                    old_image_id = sha_part.replace("SHA: ", "").trim().to_string();
                }
            }
            let mut lock = logs.lock().await;
            lock.push_str(&format!("[INFO] Köhnə versiya məlumatı:\n  {}\n", old_image_info));
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
        }

        let cleanup_cmd = format!(
            "sudo docker rm -f {} || true",
            esc_app_name
        );
        
        let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, cleanup_cmd, db_clone.clone(), deploy_id.clone(), logs.clone()).await;

        {
            let mut lock = logs.lock().await;
            lock.push_str(&format!("[5/5] Yeni konteyner işə salınır (Port: {})... \n", app.port));
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
        }
        
        let mut env_args = String::new();
        let mut has_port_env = false;
        if let Some(ref env_vars_str) = app.env_vars {
            for line in env_vars_str.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if trimmed.contains('=') {
                    if trimmed.starts_with("PORT=") {
                        has_port_env = true;
                    }
                    let escaped = trimmed.replace("'", "'\\''");
                    env_args.push_str(&format!(" -e '{}'", escaped));
                }
            }
        }
        if !has_port_env {
            env_args.push_str(&format!(" -e PORT={}", app.port));
        }
        
        let deploy_type = app.deploy_type.clone().unwrap_or_else(|| "git".to_string());
        let image_target = if deploy_type == "image" {
            app.registry_image.clone().unwrap_or_else(|| local_image_tag(&app.name))
        } else {
            local_image_tag(&app.name)
        };
        let esc_name = crate::utils::shell_escape(&app.name);
        let esc_image = crate::utils::shell_escape(&image_target);

        let run_cmd = format!(
            "sudo docker rm -f {name} || true && sudo docker run -d --name {name} --restart always -p {port}:{port} {env} {img}",
            name = esc_name,
            port = app.port,
            env = env_args,
            img = esc_image,
        );
        
        match run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, run_cmd, db_clone.clone(), deploy_id.clone(), logs.clone()).await {
            Ok(true) => {
                // ========================================================
                // 🛡️ RENDER-STYLE CRASH GUARD & POST-DEPLOY HEALTHCHECK
                // ========================================================
                {
                    let mut lock = logs.lock().await;
                    lock.push_str("[HEALTHCHECK] ⏳ Konteynerin başlanğıc vəziyyəti və sağlamlığı yoxlanılır (Crash Guard)...\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }
                
                // Konteyner daxilindəki tətbiqin (Node.js/Python/Go) ayağa qalxması üçün 4 saniyə gözləyirik
                tokio::time::sleep(tokio::time::Duration::from_secs(4)).await;

                // 1. Konteynerin işləyib-işləmədiyini (və ya dərhal çöküb-çökmədiyini) yoxlayırıq
                let inspect_state_cmd = format!(
                    "sudo docker inspect --format '{{{{.State.Status}}}}|{{{{.State.Running}}}}|{{{{.State.ExitCode}}}}|{{{{.State.Error}}}}' {} 2>/dev/null || echo 'NOT_FOUND'",
                    app.name
                );
                let state_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, inspect_state_cmd, db_clone.clone(), String::new(), state_logs.clone()).await;
                let state_str = state_logs.lock().await.trim().to_string();

                let mut is_running = false;
                let mut exit_code = "0".to_string();
                let mut status_val = "unknown".to_string();

                if !state_str.is_empty() && state_str != "NOT_FOUND" {
                    let parts: Vec<&str> = state_str.split('|').collect();
                    if parts.len() >= 3 {
                        status_val = parts[0].to_string();
                        is_running = parts[1] == "true";
                        exit_code = parts[2].to_string();
                    }
                }

                if !is_running || exit_code != "0" {
                    // ❌ KONTEYNER ÇÖKÜB / CRASHED!
                    // Konteynerin daxili xəta loqlarını dərhal çəkirik
                    let app_crash_logs_cmd = format!("sudo docker logs --tail 40 {} 2>&1", app.name);
                    let crash_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                    let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, app_crash_logs_cmd, db_clone.clone(), String::new(), crash_logs.clone()).await;
                    let crash_output = crash_logs.lock().await.trim().to_string();

                    {
                        let mut lock = logs.lock().await;
                        lock.push_str("\n============================================================\n");
                        lock.push_str(&format!("❌ [CRASH GUARD] Tətbiq konteyneri işə düşən kimi dayandı! (Status: {}, Exit Code: {})\n", status_val, exit_code));
                        lock.push_str("============================================================\n");
                        lock.push_str("📜 [TƏTBİQİN DAXİLİ XƏTA LOQU]:\n");
                        lock.push_str(&crash_output);
                        lock.push_str("\n------------------------------------------------------------\n");
                        lock.push_str("💡 [TÖVSİYƏ]: Tətbiq mühit dəyişənləri (məs: DATABASE_URL, PORT) çatışmadığı və ya kod xətası səbəbindən işə düşə bilmədi.\n");
                        lock.push_str("Zəhmət olmasa layihə sazlamalarında tələb olunan mühit dəyişənlərini əlavə edin.\n");
                        lock.push_str("============================================================\n\n");
                        let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                    }

                    // Əgər əvvəlki işlək versiya varsa, avtomatik Rollback icra edirik
                    let _ = std::fs::remove_file(&temp_key_path);
                    perform_rollback_and_finalize(
                        &db_clone,
                        &executor_clone,
                        &server,
                        &temp_key_path,
                        &app,
                        &app_id_clone,
                        &deploy_id,
                        &old_image_id,
                        &env_args,
                        logs.clone(),
                        true,
                    )
                    .await;
                    return;
                }

                // A running container and an HTTP-ready application are distinct.
                let http_check_cmd = format!(
                    "for i in 1 2 3 4 5; do CODE=$(curl -s -o /dev/null -w '%{{http_code}}' --max-time 2 http://localhost:{}/ 2>/dev/null) || CODE=000; case \"$CODE\" in [234]??) break;; esac; [ \"$i\" = 5 ] || sleep 1; done; echo \"$CODE\"",
                    app.port
                );
                let http_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                let checked = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, http_check_cmd, db_clone.clone(), String::new(), http_logs.clone()).await;
                let output = http_logs.lock().await;
                let code = probe_http_status(matches!(checked, Ok(true)), &output);
                drop(output);
                {
                    let mut lock = logs.lock().await;
                    match code {
                        Some(status @ 200..=399) => lock.push_str(&format!("✅ [HEALTHCHECK] Port: {}, HTTP Status: {}\n", app.port, status)),
                        Some(status) => lock.push_str(&format!("⚠ [HEALTHCHECK] Port: {}, HTTP Status: {}. Tətbiqin hazır olduğu təsdiqlənmədi.\n", app.port, status)),
                        None => lock.push_str(&format!("⚠ [HEALTHCHECK] Port {} üçün HTTP cavabı təsdiqlənmədi.\n", app.port)),
                    }
                    lock.push_str("[SUCCESS] Konteyner işə salındı.\n");
                    lock.push_str("[CLEANUP] Köhnə Docker image-ları təmizlənir...\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }

                let cleanup = run_ssh_cmd_stream_server_helper(
                    &executor_clone,
                    &server,
                    &temp_key_path,
                    "sudo docker image prune -f".to_string(),
                    db_clone.clone(),
                    deploy_id.clone(),
                    logs.clone(),
                ).await;
                {
                    let mut lock = logs.lock().await;
                    lock.push_str(if matches!(cleanup, Ok(true)) {
                        "[CLEANUP] ✅ Təmizləmə tamamlandı.\n"
                    } else {
                        "[CLEANUP] ⚠ Təmizləmə təsdiqlənmədi.\n"
                    });
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }
                finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "success").await;
            }
            _ => {
                {
                    let mut lock = logs.lock().await;
                    lock.push_str("[ERROR] Docker container run failed.\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }
                perform_rollback_and_finalize(
                    &db_clone,
                    &executor_clone,
                    &server,
                    &temp_key_path,
                    &app,
                    &app_id_clone,
                    &deploy_id,
                    &old_image_id,
                    &env_args,
                    logs.clone(),
                    false,
                )
                .await;
            }
        }

        let _ = std::fs::remove_file(&temp_key_path);
    });

    Ok(deployment)
}

pub async fn cancel_deployment(State(state): State<AppState>, AxumPath(deploy_id): AxumPath<String>) -> Result<Json<bool>, (StatusCode, String)> {
    let deployment = sqlx::query_as::<_, Deployment>("SELECT * FROM deployments WHERE id = ?")
        .bind(&deploy_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Deployment not found".to_string()))?;

    // Artıq tamamlanmış və ya ləğv edilmiş deploy üçün status keçidləri
    if deployment.status == "success" || deployment.status == "failed" || deployment.status == "cancelled" {
        return Err((
            StatusCode::CONFLICT,
            format!("Artıq başa çatmış və ya ləğv edilmiş deploy dayandırıla bilməz (Cari status: {})", deployment.status),
        ));
    }

    let res = if deployment.status == "queued" {
        sqlx::query(
            "UPDATE deployments SET status = 'cancelled', finished_at = COALESCE(finished_at, CURRENT_TIMESTAMP) WHERE id = ? AND status NOT IN ('cancelled', 'success', 'failed')"
        )
        .bind(&deploy_id)
        .execute(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    } else {
        sqlx::query("UPDATE deployments SET status = 'cancelled' WHERE id = ? AND status NOT IN ('cancelled', 'success', 'failed')")
            .bind(&deploy_id)
            .execute(&state.db)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    };

    if res.rows_affected() == 0 {
        return Err((
            StatusCode::CONFLICT,
            "Yarış şəraiti: deployment artıq başa çatıb və ya ləğv edilib".to_string(),
        ));
    }

    // DB-də uğurlu ləğvdən sonra həm executor, həm də növbəyə ləğv siqnalı göndərilir
    let _ = state.executor.signal_cancellation(&deploy_id).await;
    let _ = state.deploy_queue.cancel_deployment(&deploy_id).await;

    // Tətbiqin statusunu da ləğv edildiyi üçün 'stopped'-ə çeviririk (əgər bu deploy cari idisə)
    let _ = sqlx::query(
        "UPDATE applications 
         SET status = 'stopped' 
         WHERE id = ? AND (current_deployment_id = ? OR current_deployment_id IS NULL)"
    )
    .bind(&deployment.application_id)
    .bind(&deploy_id)
    .execute(&state.db)
    .await;

    let app_name = sqlx::query_scalar::<_, String>("SELECT name FROM applications WHERE id = ?")
        .bind(&deployment.application_id)
        .fetch_optional(&state.db)
        .await
        .unwrap_or_default()
        .unwrap_or_else(|| "Naməlum".to_string());
    add_activity_log_pro(&state.db, &format!("Yayım dayandırıldı (ləğv edildi): '{}'", app_name), "warning", Some("Deploy"), Some("admin"), Some(&deployment.application_id), None).await;

    Ok(Json(true))
}

pub async fn list_deployments(
    State(state): State<AppState>,
    AxumPath(app_id): AxumPath<String>,
    Query(query): Query<ListDeploymentsQuery>,
) -> Result<(axum::http::HeaderMap, Json<Vec<crate::models::DeploymentSummary>>), (StatusCode, String)> {
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let offset = query.offset.unwrap_or(0).max(0);

    let total_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM deployments WHERE application_id = ?")
        .bind(&app_id)
        .fetch_one(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let deployments = sqlx::query_as::<_, crate::models::DeploymentSummary>(
        "SELECT id, application_id, status, CAST(created_at AS TEXT) as created_at, CAST(finished_at AS TEXT) as finished_at \
         FROM deployments WHERE application_id = ? ORDER BY created_at DESC, rowid DESC LIMIT ? OFFSET ?"
    )
    .bind(&app_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        println!("DB ERROR in list_deployments: {}", e);
        (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    })?;

    let mut headers = axum::http::HeaderMap::new();
    if let Ok(val) = axum::http::HeaderValue::from_str(&total_count.to_string()) {
        headers.insert("x-total-count", val);
    }
    if let Ok(val) = axum::http::HeaderValue::from_str(&limit.to_string()) {
        headers.insert("x-limit", val);
    }
    if let Ok(val) = axum::http::HeaderValue::from_str(&offset.to_string()) {
        headers.insert("x-offset", val);
    }

    Ok((headers, Json(deployments)))
}

pub async fn get_deployment(State(state): State<AppState>, AxumPath(deploy_id): AxumPath<String>) -> Result<Json<Deployment>, (StatusCode, String)> {
    let deployment = sqlx::query_as::<_, Deployment>(
        "SELECT id, application_id, status, logs, CAST(created_at AS TEXT) as created_at \
         FROM deployments WHERE id = ?"
    )
    .bind(&deploy_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .ok_or((StatusCode::NOT_FOUND, "Deployment not found".to_string()))?;
    Ok(Json(deployment))
}

async fn load_log_mask_secrets_conn(conn: &mut sqlx::SqliteConnection) -> Vec<String> {
    let mut secrets = Vec::new();
    if let Ok(Some((gh_tok,))) = sqlx::query_as::<_, (String,)>("SELECT value FROM settings WHERE key = 'github_token'")
        .fetch_optional(&mut *conn)
        .await
    {
        let t = gh_tok.trim();
        if t.len() >= 4 {
            secrets.push(t.to_string());
        }
    }
    if let Ok(pg_passes) = sqlx::query_as::<_, (String,)>("SELECT db_password FROM postgres_databases WHERE length(db_password) >= 4")
        .fetch_all(&mut *conn)
        .await
    {
        for (pw,) in pg_passes {
            let t = pw.trim();
            if t.len() >= 4 {
                secrets.push(t.to_string());
            }
        }
    }
    secrets
}

fn slice_valid_utf8_prefix(raw: &[u8]) -> Result<(&str, usize), ()> {
    match std::str::from_utf8(raw) {
        Ok(s) => Ok((s, raw.len())),
        Err(e) => {
            let valid_up_to = e.valid_up_to();
            if valid_up_to == 0 && e.error_len().is_some() {
                return Err(());
            }
            let prefix = std::str::from_utf8(&raw[..valid_up_to]).map_err(|_| ())?;
            Ok((prefix, valid_up_to))
        }
    }
}

fn slice_valid_utf8_suffix(raw: &[u8]) -> &str {
    let mut start = 0usize;
    while start < raw.len() {
        match std::str::from_utf8(&raw[start..]) {
            Ok(s) => return s,
            Err(e) => {
                let bad_step = e.error_len().unwrap_or(1);
                start += e.valid_up_to() + bad_step;
            }
        }
    }
    ""
}

pub async fn get_deployment_logs(
    State(state): State<AppState>,
    AxumPath(deploy_id): AxumPath<String>,
    Query(query): Query<DeploymentLogsQuery>,
) -> Result<Json<crate::models::DeploymentLogsChunkResponse>, (StatusCode, String)> {
    let resp = get_deployment_logs_with_hook(&state.db, &deploy_id, &query, || async {}).await?;
    Ok(Json(resp))
}

/// Ardıcıl SQLite WAL read-snapshot daxilində (`BEGIN DEFERRED`) deployment metadata + delta chunk oxunuşu.
/// `after_meta_hook` yalnız metadata oxunuşu ilə chunk oxunuşu arasına deterministik yazma testi yerləşdirmək üçündür.
pub async fn get_deployment_logs_with_hook<F, Fut>(
    db: &SqlitePool,
    deploy_id: &str,
    query: &DeploymentLogsQuery,
    after_meta_hook: F,
) -> Result<crate::models::DeploymentLogsChunkResponse, (StatusCode, String)>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let mut conn = db
        .acquire()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    sqlx::query("BEGIN DEFERRED")
        .execute(&mut *conn)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let res = read_deployment_logs_snapshot(&mut conn, deploy_id, query, after_meta_hook).await;
    match &res {
        Ok(_) => {
            let _ = sqlx::query("COMMIT").execute(&mut *conn).await;
        }
        Err(_) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
        }
    }
    res
}

async fn read_deployment_logs_snapshot<F, Fut>(
    conn: &mut sqlx::SqliteConnection,
    deploy_id: &str,
    query: &DeploymentLogsQuery,
    after_meta_hook: F,
) -> Result<crate::models::DeploymentLogsChunkResponse, (StatusCode, String)>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let limit = query.limit.unwrap_or(65_536).clamp(256, 262_144);
    let requested_offset = query.offset.unwrap_or(0);

    #[derive(sqlx::FromRow)]
    struct DeployMetaRow {
        id: String,
        application_id: String,
        status: String,
        created_at: String,
        finished_at: Option<String>,
        revision: i64,
        total_bytes: i64,
    }

    let meta = match sqlx::query_as::<_, DeployMetaRow>(
        "SELECT id, application_id, status, CAST(created_at AS TEXT) as created_at, CAST(finished_at AS TEXT) as finished_at, COALESCE(log_revision, 1) as revision, COALESCE(log_bytes, LENGTH(CAST(logs AS BLOB)), 0) as total_bytes FROM deployments WHERE id = ?"
    )
    .bind(deploy_id)
    .fetch_optional(&mut *conn)
    .await
    {
        Ok(Some(m)) => m,
        Ok(None) => return Err((StatusCode::NOT_FOUND, "Deployment not found".to_string())),
        Err(e) if e.to_string().contains("log_bytes") || e.to_string().contains("log_revision") => {
            sqlx::query_as::<_, DeployMetaRow>(
                "SELECT id, application_id, status, CAST(created_at AS TEXT) as created_at, CAST(finished_at AS TEXT) as finished_at, CAST(1 AS INTEGER) as revision, COALESCE(LENGTH(CAST(logs AS BLOB)), 0) as total_bytes FROM deployments WHERE id = ?"
            )
            .bind(deploy_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|err| (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
            .ok_or((StatusCode::NOT_FOUND, "Deployment not found".to_string()))?
        }
        Err(e) => return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    };

    // Metadata oxunuşundan dərhal sonra (eyni WAL snapshot bağlanmadan əvvəl) deterministik test hook-u
    after_meta_hook().await;

    // `cancelled` statusu worker final loqu yazıb `finalize_deploy` ilə `finished_at` möhürləməzdən
    // əvvəl təyin olunduğu üçün bitmə meyarı yalnız `finished_at` mövcudluğuna əsaslanır.
    let is_finished = meta.finished_at.is_some();

    let total_bytes = meta.total_bytes.max(0) as usize;

    let mut reset = false;
    let mut reset_reason: Option<String> = None;
    let revision_mismatch = query.revision.map(|r| r != meta.revision).unwrap_or(false);
    let mut effective_offset = if revision_mismatch {
        reset = true;
        reset_reason = Some("revision_mismatch".to_string());
        0usize
    } else if requested_offset < 0 {
        reset = true;
        reset_reason = Some("negative_offset".to_string());
        0usize
    } else if (requested_offset as usize) > total_bytes {
        reset = true;
        reset_reason = Some("offset_out_of_range".to_string());
        0usize
    } else {
        requested_offset as usize
    };

    if effective_offset >= total_bytes {
        return Ok(crate::models::DeploymentLogsChunkResponse {
            id: meta.id,
            application_id: meta.application_id,
            status: meta.status,
            created_at: meta.created_at,
            finished_at: meta.finished_at,
            is_finished,
            revision: meta.revision,
            offset_unit: "bytes".to_string(),
            offset: effective_offset,
            next_offset: total_bytes,
            total_bytes,
            limit,
            has_more: false,
            reset,
            reset_reason,
            chunk: String::new(),
        });
    }

    let secrets = load_log_mask_secrets_conn(&mut *conn).await;
    let secret_refs: Vec<&str> = secrets.iter().map(String::as_str).collect();
    let max_secret_len = secret_refs.iter().map(|s| s.trim().len()).max().unwrap_or(0);
    let overlap_lb = 1024usize.max(max_secret_len + 128);
    let overlap_la = 1024usize.max(max_secret_len + 128);

    let read_chunk_sql = "SELECT SUBSTR(CAST(logs AS BLOB), ?, ?) FROM deployments WHERE id = ?";
    let win_start = effective_offset.saturating_sub(overlap_lb);
    let prefix_len = effective_offset - win_start;
    let read_len = prefix_len + limit + overlap_la;

    let mut all_bytes: Vec<u8> = sqlx::query_scalar(read_chunk_sql)
        .bind((win_start + 1) as i64)
        .bind(read_len as i64)
        .bind(deploy_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut split = prefix_len.min(all_bytes.len());
    let (lb_str, valid_str, valid_len, la_str) = {
        let tail_check = &all_bytes[split..];
        let chunk_max = &tail_check[..limit.min(tail_check.len())];
        match slice_valid_utf8_prefix(chunk_max) {
            Ok((_, n)) => {
                let lb = slice_valid_utf8_suffix(&all_bytes[..split]).to_string();
                let chunk_s = std::str::from_utf8(&tail_check[..n])
                    .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Invalid UTF-8 log slice".to_string()))?
                    .to_string();
                let la_end = (n + overlap_la).min(tail_check.len());
                let (la, _) = slice_valid_utf8_prefix(&tail_check[n..la_end])
                    .unwrap_or(("", 0));
                (lb, chunk_s, n, la.to_string())
            }
            Err(()) => {
                // Müştəri UTF-8 simvolunun ortasına düşən offset göndəribsə 0-dan reset et (eyni snapshot!)
                reset = true;
                reset_reason = Some("invalid_utf8_offset".to_string());
                effective_offset = 0;
                split = 0;
                all_bytes = sqlx::query_scalar(read_chunk_sql)
                    .bind(1_i64)
                    .bind((limit + overlap_la) as i64)
                    .bind(deploy_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                let tail_reset = &all_bytes[split..];
                let chunk_max_reset = &tail_reset[..limit.min(tail_reset.len())];
                let (s, n) = slice_valid_utf8_prefix(chunk_max_reset)
                    .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Invalid UTF-8 log encoding".to_string()))?;
                let la_end = (n + overlap_la).min(tail_reset.len());
                let (la, _) = slice_valid_utf8_prefix(&tail_reset[n..la_end])
                    .unwrap_or(("", 0));
                (String::new(), s.to_string(), n, la.to_string())
            }
        }
    };

    let next_offset = effective_offset + valid_len;
    let has_more = next_offset < total_bytes;

    let mut window_text = String::with_capacity(lb_str.len() + valid_str.len() + la_str.len());
    window_text.push_str(&lb_str);
    window_text.push_str(&valid_str);
    window_text.push_str(&la_str);
    let chunk_rel_start = lb_str.len();
    let chunk_rel_end = lb_str.len() + valid_str.len();

    let masked_chunk = crate::utils::mask_chunk_with_context(
        &window_text,
        chunk_rel_start,
        chunk_rel_end,
        &secret_refs,
    );

    Ok(crate::models::DeploymentLogsChunkResponse {
        id: meta.id,
        application_id: meta.application_id,
        status: meta.status,
        created_at: meta.created_at,
        finished_at: meta.finished_at,
        is_finished,
        revision: meta.revision,
        offset_unit: "bytes".to_string(),
        offset: effective_offset,
        next_offset,
        total_bytes,
        limit,
        has_more,
        reset,
        reset_reason,
        chunk: masked_chunk,
    })
}

pub async fn update_logs_helper(db: &SqlitePool, dep_id: &str, text: &str) -> Result<(), String> {
    if dep_id.is_empty() {
        return Ok(());
    }

    let gh_secret: Option<(String,)> = sqlx::query_as("SELECT value FROM settings WHERE key = 'github_token'")
        .fetch_optional(db)
        .await
        .unwrap_or(None);
    let sanitized_text = if let Some((ref tok,)) = gh_secret {
        crate::utils::mask_secrets(text, &[tok.as_str()])
    } else {
        crate::utils::mask_git_credentials(text)
    };

    let mut attempts = 0;
    loop {
        attempts += 1;
        // Açıq lifecycle/ownership qaydası:
        // Yalnız hələ möhürlənməmiş (finished_at IS NULL) deployment-lərə loq yazılmasına icazə verilir.
        // Ləğv olunmuş aktiv deploy-un öz son loqu (finished_at təyin olunana qədər) etibarlı saxlanılır.
        // finalize_deploy ilə möhürlənmiş (finished_at IS NOT NULL) deployment-ə isə heç bir köhnə işçi
        // (hansı mətni yazmasından asılı olmayaraq) yazı yaza bilməz.
        let log_len = sanitized_text.len() as i64;
        let upd_res = match sqlx::query("UPDATE deployments SET logs = ?, log_bytes = ? WHERE id = ? AND finished_at IS NULL")
            .bind(&sanitized_text)
            .bind(log_len)
            .bind(dep_id)
            .execute(db)
            .await
        {
            Ok(r) => Ok(r),
            Err(e) if e.to_string().contains("log_bytes") => {
                sqlx::query("UPDATE deployments SET logs = ? WHERE id = ? AND finished_at IS NULL")
                    .bind(&sanitized_text)
                    .bind(dep_id)
                    .execute(db)
                    .await
            }
            Err(e) => Err(e),
        };
        match upd_res {
            Ok(res) => {
                if res.rows_affected() == 0 {
                    let is_finished: Option<bool> = sqlx::query_scalar("SELECT finished_at IS NOT NULL FROM deployments WHERE id = ?")
                        .bind(dep_id)
                        .fetch_optional(db)
                        .await
                        .unwrap_or(None);
                    if is_finished == Some(true) {
                        return Err(format!("Deployment {} artıq möhürlənib (finished_at təyin olunub), loq yazılışı rədd edildi", dep_id));
                    }
                }
                return Ok(());
            }
            Err(e) => {
                if attempts >= 3 {
                    let err = format!("update_logs_helper failed after 3 attempts: {}", e);
                    eprintln!("[ERROR] {}", err);
                    return Err(err);
                }
                tokio::time::sleep(tokio::time::Duration::from_millis(50 * attempts)).await;
            }
        }
    }
}

pub async fn finalize_deploy(
    db: &SqlitePool,
    executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
    deploy_id: &str,
    app_id: &str,
    status: &str,
) {
    finalize_deploy_with_app_status(db, executor, deploy_id, app_id, status, None).await;
}

pub async fn finalize_deploy_with_app_status(
    db: &SqlitePool,
    executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
    deploy_id: &str,
    app_id: &str,
    status: &str,
    app_status_override: Option<&str>,
) {
    // rows_affected == 0 erkən dönüşündə də cancellation qeydiyyatı mütləq təmizlənsin
    executor.unregister_deployment(deploy_id).await;

    let final_status = if status.contains("success") {
        "success"
    } else if status.contains("cancelled") {
        "cancelled"
    } else {
        "failed"
    };

    let app_status = app_status_override.unwrap_or(if final_status == "success" {
        "running"
    } else if final_status == "cancelled" {
        "stopped"
    } else {
        "failed"
    });

    // deployments.finished_at və applications.status yenilənməsini eyni tranzaksiyada icra et ki,
    // uğurlu rollback sonrası heç bir paralel sorğu keçici 'failed' tətbiq statusu görməsin.
    let mut tx = match db.begin().await {
        Ok(t) => t,
        Err(_) => return,
    };

    let res = if final_status == "cancelled" {
        sqlx::query("UPDATE deployments SET status = 'cancelled', finished_at = CURRENT_TIMESTAMP WHERE id = ?")
            .bind(deploy_id)
            .execute(&mut *tx)
            .await
    } else {
        // Əgər deployment artıq cancelled-dirsə, status-u 'success' etmirik, lakin gecikmiş işçi bitdiyi üçün finished_at möhürünü vururuq!
        let _ = sqlx::query("UPDATE deployments SET finished_at = CURRENT_TIMESTAMP WHERE id = ? AND status = 'cancelled' AND finished_at IS NULL")
            .bind(deploy_id)
            .execute(&mut *tx)
            .await;

        sqlx::query("UPDATE deployments SET status = ?, finished_at = CURRENT_TIMESTAMP WHERE id = ? AND status != 'cancelled'")
            .bind(final_status)
            .bind(deploy_id)
            .execute(&mut *tx)
            .await
    };

    let rows_affected = match res {
        Ok(r) => r.rows_affected(),
        Err(_) => 0,
    };

    if rows_affected == 0 {
        let _ = tx.commit().await;
        return;
    }

    if final_status == "success" {
        let _ = sqlx::query("UPDATE deployments SET status = 'stopped' WHERE application_id = ? AND status = 'success' AND id != ?")
            .bind(app_id)
            .bind(deploy_id)
            .execute(&mut *tx)
            .await;
    }

    let _ = sqlx::query(
        "UPDATE applications 
         SET status = ? 
         WHERE id = ? 
           AND (current_deployment_id = ? OR current_deployment_id IS NULL)"
    )
    .bind(app_status)
    .bind(app_id)
    .bind(deploy_id)
    .execute(&mut *tx)
    .await;

    if tx.commit().await.is_err() {
        return;
    }

    if let Ok(Some(app)) = sqlx::query_as::<_, Application>("SELECT * FROM applications WHERE id = ?").bind(app_id).fetch_optional(db).await {
        if final_status == "success" {
            add_activity_log_pro(db, &format!("Deploy uğurla tamamlandı: '{}' (Port: {})", app.name, app.port), "success", Some("Deploy"), Some("System"), Some(app_id), None).await;
            
            if let Ok(sha) = executor.run_git_ls_remote(&app.repo_url, &app.branch).await {
                let _ = sqlx::query(
                    "UPDATE applications 
                     SET last_commit_hash = ? 
                     WHERE id = ? 
                       AND (current_deployment_id = ? OR current_deployment_id IS NULL)"
                )
                .bind(&sha)
                .bind(app_id)
                .bind(deploy_id)
                .execute(db)
                .await;
            }
        } else if final_status == "failed" {
            add_activity_log_pro(db, &format!("Deploy xətası: '{}' qurulumu uğursuz oldu", app.name), "error", Some("Deploy"), Some("System"), Some(app_id), None).await;
        }
    }
}

pub async fn run_ssh_cmd_stream_server_helper(
    executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
    server: &Server,
    key_path: &str,
    cmd: String,
    db: SqlitePool,
    deploy_id: String,
    logs: std::sync::Arc<tokio::sync::Mutex<String>>,
) -> Result<bool, std::io::Error> {
    if !deploy_id.is_empty() {
        if let Ok(Some((status,))) = sqlx::query_as::<_, (String,)>("SELECT status FROM deployments WHERE id = ?")
            .bind(&deploy_id)
            .fetch_optional(&db)
            .await
        {
            if status == "cancelled" {
                let _ = executor.signal_cancellation(&deploy_id).await;
                return Ok(false);
            }
        }
    }

    match executor.run_ssh_stream(server, key_path, &cmd, logs.clone(), &deploy_id, Some(db.clone())).await {
        Ok(success) => Ok(success),
        Err(e) => {
            let mut lock = logs.lock().await;
            lock.push_str(&format!("[SSH ERROR] {}\n", e));
            let _ = update_logs_helper(&db, &deploy_id, &lock).await;
            Ok(false)
        }
    }
}

pub async fn run_ssh_cmd_stream_helper(
    executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
    key_path: String,
    user: String,
    ip: String,
    cmd: String,
    db: SqlitePool,
    deploy_id: String,
    logs: std::sync::Arc<tokio::sync::Mutex<String>>,
) -> Result<bool, std::io::Error> {
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE ip = ? LIMIT 1")
        .bind(&ip)
        .fetch_optional(&db)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| Server {
            id: String::new(),
            name: "target-server".to_string(),
            ip,
            ssh_user: user,
            ssh_key: String::new(),
            ssh_key_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        });

    run_ssh_cmd_stream_server_helper(executor, &server, &key_path, cmd, db, deploy_id, logs).await
}

fn mask_conn_url(url: &str) -> String {
    if let Some(proto_end) = url.find("://") {
        let proto = &url[..proto_end + 3];
        let rest = &url[proto_end + 3..];
        if let Some(at_idx) = rest.find('@') {
            let auth = &rest[..at_idx];
            let after_at = &rest[at_idx..];
            let masked_auth = if let Some(colon_idx) = auth.find(':') {
                format!("{}:******", &auth[..colon_idx])
            } else {
                "******".to_string()
            };
            return format!("{}{}{}", proto, masked_auth, after_at);
        }
    }
    url.to_string()
}

fn extract_host_port(url_or_conn: &str, default_port: u16) -> Option<(String, u16)> {
    let s = url_or_conn.trim();
    if let Some(proto_end) = s.find("://") {
        let after_proto = &s[proto_end + 3..];
        let auth_host = after_proto.split('/').next().unwrap_or(after_proto);
        let auth_host = auth_host.split('?').next().unwrap_or(auth_host);
        let host_port = if let Some(at_idx) = auth_host.rfind('@') {
            &auth_host[at_idx + 1..]
        } else {
            auth_host
        };
        if let Some(colon_idx) = host_port.rfind(':') {
            let host = &host_port[..colon_idx];
            let port_str = &host_port[colon_idx + 1..];
            if let Ok(p) = port_str.parse::<u16>() {
                return Some((host.to_string(), p));
            }
        } else if !host_port.is_empty() {
            return Some((host_port.to_string(), default_port));
        }
    } else if let Some(colon_idx) = s.rfind(':') {
        let host = &s[..colon_idx];
        let port_str = &s[colon_idx + 1..];
        if let Ok(p) = port_str.parse::<u16>() {
            return Some((host.to_string(), p));
        }
    }
    None
}

pub async fn perform_preflight_env_and_service_checks(
    executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
    app: &Application,
    server: &Server,
    temp_key_path: &str,
    db_clone: &SqlitePool,
    deploy_id: &str,
    logs: &std::sync::Arc<tokio::sync::Mutex<String>>,
    is_git: bool,
) -> Result<(), String> {
    let mut fatal_error: Option<String> = None;
    let mut report = String::new();
    report.push_str("\n============================================================\n");
    report.push_str("🔍 [PRE-FLIGHT] Mühit Dəyişənləri və Qoşulma Yoxlanışı\n");
    report.push_str("============================================================\n");

    let mut configured_keys: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut db_targets: Vec<(String, String, u16)> = Vec::new();

    if let Some(ref env_vars_str) = app.env_vars {
        for line in env_vars_str.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(eq_idx) = trimmed.find('=') {
                let k = trimmed[..eq_idx].trim().to_string();
                let v = trimmed[eq_idx + 1..].trim().to_string();
                configured_keys.insert(k, v);
            }
        }
    }

    if !configured_keys.contains_key("PORT") {
        configured_keys.insert("PORT".to_string(), app.port.to_string());
    }

    report.push_str(&format!("📦 Layihə üçün təyin edilmiş mühit dəyişənləri (Cəmi: {}):\n", configured_keys.len()));
    let mut sorted_keys: Vec<String> = configured_keys.keys().cloned().collect();
    sorted_keys.sort();

    for k in &sorted_keys {
        let val = &configured_keys[k];
        let upper_k = k.to_uppercase();
        let is_sensitive = upper_k.contains("PASS") 
            || upper_k.contains("SECRET") 
            || upper_k.contains("KEY") 
            || upper_k.contains("TOKEN") 
            || upper_k.contains("AUTH")
            || upper_k.contains("CREDENTIAL");

        let display_val = if val.contains("://") && val.contains('@') {
            mask_conn_url(val)
        } else if is_sensitive {
            if val.len() > 6 {
                format!("{}***{}", &val[..2], &val[val.len()-2..])
            } else {
                "******".to_string()
            }
        } else if val.len() > 60 {
            format!("{}...", &val[..60])
        } else {
            val.clone()
        };

        report.push_str(&format!("  ├── 🔑 {} = {} (✅ Təyin olunub)\n", k, display_val));

        if upper_k.contains("DATABASE_URL") || upper_k.contains("POSTGRES_URL") || upper_k.contains("DB_URL") || upper_k.contains("POSTGRESQL_URL") {
            if let Some((h, p)) = extract_host_port(val, 5432) {
                db_targets.push(("PostgreSQL / Verilənlər Bazası".to_string(), h, p));
            }
        } else if upper_k.contains("MYSQL_URL") {
            if let Some((h, p)) = extract_host_port(val, 3306) {
                db_targets.push(("MySQL Verilənlər Bazası".to_string(), h, p));
            }
        } else if upper_k.contains("REDIS_URL") {
            if let Some((h, p)) = extract_host_port(val, 6379) {
                db_targets.push(("Redis Keş Xidməti".to_string(), h, p));
            }
        } else if upper_k.contains("MONGO_URL") || upper_k.contains("MONGODB_URL") {
            if let Some((h, p)) = extract_host_port(val, 27017) {
                db_targets.push(("MongoDB Verilənlər Bazası".to_string(), h, p));
            }
        }
    }

    let db_host_opt = configured_keys.get("DB_HOST").or_else(|| configured_keys.get("POSTGRES_HOST")).or_else(|| configured_keys.get("DATABASE_HOST"));
    if let Some(host) = db_host_opt {
        let port = configured_keys.get("DB_PORT").or_else(|| configured_keys.get("POSTGRES_PORT"))
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(5432);
        if !db_targets.iter().any(|(_, h, p)| h == host && *p == port) {
            db_targets.push(("Verilənlər Bazası (Host:Port)".to_string(), host.clone(), port));
        }
    }

    if is_git {
        let check_example_cmd = format!(
            "if [ -f \"/data/masterdeploy/apps/{}/.env.example\" ]; then cat \"/data/masterdeploy/apps/{}/.env.example\"; \
             elif [ -f \"/data/masterdeploy/apps/{}/.env.sample\" ]; then cat \"/data/masterdeploy/apps/{}/.env.sample\"; \
             elif [ -f \"/data/masterdeploy/apps/{}/.env.template\" ]; then cat \"/data/masterdeploy/apps/{}/.env.template\"; fi",
            app.name, app.name, app.name, app.name, app.name, app.name
        );
        let sample_output_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
        let _ = run_ssh_cmd_stream_server_helper(
            executor,
            server,
            temp_key_path,
            check_example_cmd,
            db_clone.clone(),
            String::new(),
            sample_output_logs.clone(),
        ).await;

        let sample_content = sample_output_logs.lock().await.clone();
        if !sample_content.trim().is_empty() {
            let mut missing_keys: Vec<String> = Vec::new();
            for line in sample_content.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                let k = if let Some(idx) = trimmed.find('=') {
                    trimmed[..idx].trim().to_string()
                } else {
                    trimmed.to_string()
                };
                if !k.is_empty() && !configured_keys.contains_key(&k) {
                    missing_keys.push(k);
                }
            }

            if !missing_keys.is_empty() {
                report.push_str("\n  ⚠️ [ENV XƏBƏRDARLIQ] Layihənin .env.example faylında tələb olunan aşağıdakı dəyişənlər sazlamalarda tapılmadı:\n");
                for mk in missing_keys {
                    report.push_str(&format!("  │   └── ⚠️ {} (Təyin olunmayıb! Layihə tələb edirsə, sazlamalara əlavə edin)\n", mk));
                }
            } else {
                report.push_str("  ├── ✅ [ENV ŞABLON] .env.example faylında tələb olunan bütün dəyişənlər təmin edilib.\n");
            }
        }

        // KOD ANALİZİ: Layihə asılılıqlarında verilənlər bazası tələb olunurmu?
        let code_check_cmd = format!(
            "cd /data/masterdeploy/apps/{} && \
             if [ -f package.json ] && grep -E -q '\"(pg|mysql2|prisma|typeorm|mongoose|sequelize)\"' package.json; then echo '===HAS_DB_DEP:Node.js==='; \
             elif [ -f requirements.txt ] && grep -E -i -q '(psycopg2|asyncpg|sqlalchemy|mysqlclient|pymongo)' requirements.txt; then echo '===HAS_DB_DEP:Python==='; \
             elif [ -f Cargo.toml ] && grep -E -q '(sqlx|diesel|tokio-postgres)' Cargo.toml; then echo '===HAS_DB_DEP:Rust==='; \
             elif [ -f go.mod ] && grep -E -q '(lib/pq|gorm|pgx)' go.mod; then echo '===HAS_DB_DEP:Go==='; fi",
            app.name
        );
        let code_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
        let _ = run_ssh_cmd_stream_server_helper(
            executor,
            server,
            temp_key_path,
            code_check_cmd,
            db_clone.clone(),
            String::new(),
            code_logs.clone(),
        ).await;

        let code_out = code_logs.lock().await.clone();
        if code_out.contains("===HAS_DB_DEP:") && db_targets.is_empty() {
            report.push_str("\n  ❌ [PRE-FLIGHT XƏTASI] Layihə asılılıqlarında Verilənlər Bazası kitabxanası ('pg' və s.) aşkarlandı, lakin mühit dəyişənlərində 'DATABASE_URL' təyin edilməyib.\n");
            report.push_str("  │   💡 Tələb: Layihə sazlamalarına daxil olaraq 'DATABASE_URL' mühit dəyişənini təyin edin.\n");
            fatal_error = Some("Layihə asılılıqlarında Verilənlər Bazası kitabxanası aşkarlandı, lakin 'DATABASE_URL' təyin edilməyib.".to_string());
        }
    }

    if db_targets.is_empty() {
        report.push_str("\n  ℹ️ [QOŞULMA YOXLANIŞI] Konfiqurasiyada xarici baza ünvanı (DATABASE_URL və s.) aşkar edilmədi.\n");
    } else {
        report.push_str("\n🔌 [ŞƏBƏKƏ VƏ BAZA YOXLANIŞI] Aşkar edilmiş xidmətlərin əlçatanlığı yoxlanılır:\n");
        for (label, host, port) in db_targets {
            report.push_str(&format!("  ├── 🌐 {} yoxlanılır: {}:{} ...\n", label, host, port));

            if host == "localhost" || host == "127.0.0.1" {
                report.push_str("  │   ⚠️ [DİQQƏT] Host 'localhost' olaraq təyin edilib. Docker konteyneri daxilindən ana serverin (host) bazasına qoşulmaq üçün 'host.docker.internal' və ya serverin xarici IP-si tələb oluna bilər!\n");
            }

            let esc_host = crate::utils::shell_escape(&host);
            let test_cmd = format!(
                "HOST={host} PORT={port}; python3 -c \"import os,socket; s=socket.socket(); s.settimeout(4); res=s.connect_ex((os.environ['HOST'], int(os.environ['PORT']))); print('===CONN_OK===' if res==0 else f'===CONN_ERR_{{res}}==='); s.close()\" 2>/dev/null || (timeout 4 bash -c \"cat < /dev/null > /dev/tcp/$HOST/$PORT\" 2>/dev/null && echo \"===CONN_OK===\" || echo \"===CONN_FAIL===\")",
                host = esc_host,
                port = port
            );

            let ping_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
            let _ = run_ssh_cmd_stream_server_helper(
                executor,
                server,
                temp_key_path,
                test_cmd,
                db_clone.clone(),
                String::new(),
                ping_logs.clone(),
            ).await;

            let out = ping_logs.lock().await.clone();
            if out.contains("===CONN_OK===") {
                report.push_str(&format!("  │   ✅ UĞURLU: '{}:{}' aktivdir və cavab verir! Qoşulma təsdiqləndi.\n", host, port));
            } else {
                report.push_str(&format!("  │   ❌ QOŞULMA XƏTASI: '{}:{}' ünvanına qoşulmaq mümkün olmadı (Port qapalıdır və ya cavab vermir)!\n", host, port));
                report.push_str("  │   💡 Tövsiyə: Verilənlər bazası xidmətinin işləkliyini, port icazəsini və firewall (UFW/Cloud Security List) qaydalarını yoxlayın.\n");
            }
        }
    }

    report.push_str("============================================================\n\n");

    {
        let mut lock = logs.lock().await;
        lock.push_str(&report);
        let _ = update_logs_helper(db_clone, deploy_id, &lock).await;
    }

    if let Some(err) = fatal_error {
        return Err(err);
    }

    Ok(())
}

pub fn build_git_clone_or_update_cmd(app_name: &str, repo_clone_url: &str, branch: &str) -> String {
    let esc_app_dir = crate::utils::shell_escape(&format!("/data/masterdeploy/apps/{}", app_name));
    let esc_git_dir = crate::utils::shell_escape(&format!("/data/masterdeploy/apps/{}/.git", app_name));
    let esc_url = crate::utils::shell_escape(repo_clone_url);
    let esc_branch = crate::utils::shell_escape(branch);
    format!(
        "if [ -d {git_dir} ]; then cd {app_dir} && git remote set-url origin {url} && git fetch --all && git reset --hard origin/{branch}; else rm -rf {app_dir} && git clone -b {branch} {url} {app_dir}; fi",
        git_dir = esc_git_dir,
        app_dir = esc_app_dir,
        url = esc_url,
        branch = esc_branch,
    )
}

pub fn build_dockerfile_mode_cmd(app_name: &str, df_file: &str, target: Option<&str>, no_cache: bool) -> String {
    let target_arg = if let Some(t) = target {
        if !t.trim().is_empty() {
            format!("--target {} ", crate::utils::shell_escape(t.trim()))
        } else {
            "".to_string()
        }
    } else {
        "".to_string()
    };

    let cache_flag = if no_cache { "--no-cache" } else { "" };
    let esc_app_dir = crate::utils::shell_escape(&format!("/data/masterdeploy/apps/{}", app_name));
    let esc_df = crate::utils::shell_escape(df_file);
    let esc_tag = crate::utils::shell_escape(&local_image_tag(app_name));

    format!(
        "cd {app_dir} && ( [ -f {df} ] || cat <<'__MD_DOCKERFILE__' > {df}\nFROM alpine:latest\nRUN apk add --no-cache curl\nCMD [\"sleep\", \"3600\"]\n__MD_DOCKERFILE__\n) && DOCKER_BUILDKIT=0 sudo docker build {target}{cache} -f {df} -t {tag} .",
        app_dir = esc_app_dir,
        df = esc_df,
        target = target_arg,
        cache = cache_flag,
        tag = esc_tag,
    )
}

/// Buildpack rejimi üçün Dockerfile yaratma əmrini `echo -e` olmadan, single-quoted heredoc
/// (`cat <<'__MD_DOCKERFILE__' > Dockerfile`) ilə qurur ki nə shell expansion, nə də
/// newline/directive injection baş verməsin; bütün POSIX `sh` delimiterləri yeni sətirlərlə ayrılır.
/// Qeyd: `build_command` və `run_command` tək sətirli istifadəçi əmridir (`validate_single_line_command`
/// ilə yoxlanılıb) və Docker build/runtime konteyneri daxilində icra olunur.
pub fn build_buildpack_dockerfile_cmd(
    app_name: &str,
    port: i64,
    no_cache: bool,
    docker_env_instructions: &str,
    bc: &str,
    rc: &str,
) -> String {
    let esc_app_dir = crate::utils::shell_escape(&format!("/data/masterdeploy/apps/{}", app_name));
    let esc_tag = crate::utils::shell_escape(&local_image_tag(app_name));
    let cache_flag = if no_cache { "--no-cache" } else { "" };

    let format_cmd_directive = |cmd_str: &str| -> String {
        let json_cmd = serde_json::to_string(cmd_str).unwrap_or_else(|_| "\"sh\"".to_string());
        format!("CMD [\"sh\", \"-c\", {}]", json_cmd)
    };

    let node_cmd_dir = if !rc.trim().is_empty() {
        format_cmd_directive(rc.trim())
    } else {
        "CMD [\"npm\", \"start\"]".to_string()
    };

    let node_build = if !bc.trim().is_empty() {
        format!(
            "cat <<'__MD_DOCKERFILE__' > Dockerfile\nFROM node:20-alpine AS builder\nWORKDIR /app\n{env}COPY . .\nRUN {run_build}\nFROM node:20-alpine\nWORKDIR /app\n{env}COPY --from=builder /app .\nEXPOSE {port}\n{cmd_dir}\n__MD_DOCKERFILE__",
            env = docker_env_instructions,
            run_build = bc.trim(),
            port = port,
            cmd_dir = node_cmd_dir,
        )
    } else {
        format!(
            "if grep -q '\"build\":' package.json; then\n\
             cat <<'__MD_DOCKERFILE__' > Dockerfile\nFROM node:20-alpine AS builder\nWORKDIR /app\n{env}COPY . .\nRUN npm install && npm run build\nFROM node:20-alpine\nWORKDIR /app\n{env}COPY --from=builder /app .\nEXPOSE {port}\n{cmd_dir}\n__MD_DOCKERFILE__\n\
             else\n\
             cat <<'__MD_DOCKERFILE__' > Dockerfile\nFROM node:20-alpine AS builder\nWORKDIR /app\n{env}COPY . .\nRUN npm install\nFROM node:20-alpine\nWORKDIR /app\n{env}COPY --from=builder /app .\nEXPOSE {port}\n{cmd_dir}\n__MD_DOCKERFILE__\n\
             fi",
            env = docker_env_instructions,
            port = port,
            cmd_dir = node_cmd_dir,
        )
    };

    let py_build_step = if !bc.trim().is_empty() {
        bc.trim()
    } else {
        "pip install --no-cache-dir -r requirements.txt"
    };
    let py_block = if !rc.trim().is_empty() {
        format!(
            "cat <<'__MD_DOCKERFILE__' > Dockerfile\nFROM python:3.11-slim\nWORKDIR /app\n{env}COPY . .\nRUN {run_build}\nEXPOSE {port}\n{cmd_dir}\n__MD_DOCKERFILE__",
            env = docker_env_instructions,
            run_build = py_build_step,
            port = port,
            cmd_dir = format_cmd_directive(rc.trim()),
        )
    } else {
        format!(
            "if [ -f main.py ]; then\n\
             cat <<'__MD_DOCKERFILE__' > Dockerfile\nFROM python:3.11-slim\nWORKDIR /app\n{env}COPY . .\nRUN {run_build}\nEXPOSE {port}\nCMD [\"python\", \"main.py\"]\n__MD_DOCKERFILE__\n\
             else\n\
             cat <<'__MD_DOCKERFILE__' > Dockerfile\nFROM python:3.11-slim\nWORKDIR /app\n{env}COPY . .\nRUN {run_build}\nEXPOSE {port}\nCMD [\"python\", \"app.py\"]\n__MD_DOCKERFILE__\n\
             fi",
            env = docker_env_instructions,
            run_build = py_build_step,
            port = port,
        )
    };

    let go_build_step = if !bc.trim().is_empty() {
        bc.trim()
    } else {
        "go build -o main ."
    };
    let go_cmd_dir = if !rc.trim().is_empty() {
        format_cmd_directive(rc.trim())
    } else {
        "CMD [\"./main\"]".to_string()
    };
    let go_block = format!(
        "cat <<'__MD_DOCKERFILE__' > Dockerfile\nFROM golang:1.21-alpine AS builder\nWORKDIR /app\n{env}COPY . .\nRUN {run_build}\nFROM alpine:latest\nWORKDIR /app\n{env}COPY --from=builder /app/main .\nEXPOSE {port}\n{cmd_dir}\n__MD_DOCKERFILE__",
        env = docker_env_instructions,
        run_build = go_build_step,
        port = port,
        cmd_dir = go_cmd_dir,
    );

    let rust_build_step = if !bc.trim().is_empty() {
        bc.trim()
    } else {
        "cargo build --release -j 1"
    };
    let rust_bin_copy = if !rc.trim().is_empty() {
        format!("cp {} ./app_bin", crate::utils::shell_escape(rc.trim()))
    } else {
        "cp ./target/release/$(sed -n 's/^name *= *\"\\(.*\\)\"/\\1/p' Cargo.toml | head -n 1) ./app_bin".to_string()
    };
    let rust_block = format!(
        "rm -f Cargo.lock && cat <<'__MD_DOCKERFILE__' > Dockerfile\nFROM rust:1-slim AS builder\nRUN apt-get update && apt-get install -y pkg-config libssl-dev\nWORKDIR /app\n{env}COPY . .\nRUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/app/target {run_build} && {bin_copy}\nFROM debian:bookworm-slim\nRUN apt-get update && apt-get install -y libssl3 ca-certificates && rm -rf /var/lib/apt/lists/*\nWORKDIR /app\n{env}COPY --from=builder /app/app_bin ./app_bin\nEXPOSE {port}\nCMD [\"./app_bin\"]\n__MD_DOCKERFILE__",
        env = docker_env_instructions,
        run_build = rust_build_step,
        bin_copy = rust_bin_copy,
        port = port,
    );

    format!(
        "cd {app_dir} && if [ -f package.json ]; then\n\
         echo 'Node.js project detected.'\n\
         {node_block}\n\
         elif [ -f requirements.txt ]; then\n\
         echo 'Python project detected.'\n\
         {py_block}\n\
         elif [ -f go.mod ]; then\n\
         echo 'Go project detected.'\n\
         {go_block}\n\
         elif [ -f Cargo.toml ]; then\n\
         echo 'Rust project detected.'\n\
         {rust_block}\n\
         else\n\
         echo 'Fallback static/generic server.'\n\
         cat <<'__MD_DOCKERFILE__' > Dockerfile\nFROM alpine:latest\nRUN apk add --no-cache curl\nCMD [\"sleep\", \"3600\"]\n__MD_DOCKERFILE__\n\
         fi && DOCKER_BUILDKIT=0 sudo docker build {cache} -t {tag} .",
        app_dir = esc_app_dir,
        node_block = node_build,
        py_block = py_block,
        go_block = go_block,
        rust_block = rust_block,
        cache = cache_flag,
        tag = esc_tag,
    )
}

async fn is_deployment_cancelled(db: &SqlitePool, deploy_id: &str) -> bool {
    sqlx::query_scalar::<_, String>("SELECT status FROM deployments WHERE id = ?")
        .bind(deploy_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .map(|s| s == "cancelled")
        .unwrap_or(false)
}

async fn is_deployment_owner(db: &SqlitePool, app_id: &str, deploy_id: &str) -> bool {
    let cur: Option<Option<String>> = sqlx::query_scalar("SELECT current_deployment_id FROM applications WHERE id = ?")
        .bind(app_id)
        .fetch_optional(db)
        .await
        .ok();
    match cur {
        Some(Some(cid)) => cid == deploy_id,
        Some(None) => true,
        None => false,
    }
}

#[allow(clippy::too_many_arguments)]
async fn perform_rollback_and_finalize(
    db: &SqlitePool,
    executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
    server: &Server,
    temp_key_path: &str,
    app: &Application,
    app_id: &str,
    deploy_id: &str,
    old_image_id: &str,
    env_args: &str,
    logs: std::sync::Arc<tokio::sync::Mutex<String>>,
    is_crash_guard: bool,
) {
    let valid_old_image = !old_image_id.is_empty()
        && old_image_id != "Tapılmadı"
        && crate::utils::validate_registry_image(old_image_id).is_ok();

    if !valid_old_image {
        {
            let mut lock = logs.lock().await;
            lock.push_str("[ROLLBACK] Əvvəlki işlək imic SHA-sı tapılmadığı üçün rollback edilə bilmədi.\n");
            let _ = update_logs_helper(db, deploy_id, &lock).await;
        }
        finalize_deploy(db, executor, deploy_id, app_id, "failed").await;
        return;
    }

    if !is_deployment_owner(db, app_id, deploy_id).await {
        {
            let mut lock = logs.lock().await;
            lock.push_str("[ROLLBACK SKIPPED] Daha yeni deploy aktiv olduğu üçün köhnə işçi rollback etmədi.\n");
            let _ = update_logs_helper(db, deploy_id, &lock).await;
        }
        finalize_deploy(db, executor, deploy_id, app_id, "failed").await;
        return;
    }

    // Yarış şəraitinin qarşısını almaq üçün: ownership yoxlamasından sonra və rollback əmri
    // göndərilməzdən dərhal əvvəl hook + ikinci atomik ownership/cancellation yoxlaması
    executor.before_rollback_after_ownership_check(deploy_id).await;

    if !is_deployment_owner(db, app_id, deploy_id).await || is_deployment_cancelled(db, deploy_id).await {
        {
            let mut lock = logs.lock().await;
            lock.push_str("[ROLLBACK SKIPPED] Rollback başlamazdan dərhal əvvəl daha yeni deploy və ya ləğv aşkarlandı; konteynerə müdaxilə edilmədi.\n");
            let _ = update_logs_helper(db, deploy_id, &lock).await;
        }
        let final_st = if is_deployment_cancelled(db, deploy_id).await { "cancelled" } else { "failed" };
        finalize_deploy(db, executor, deploy_id, app_id, final_st).await;
        return;
    }

    {
        let mut lock = logs.lock().await;
        if is_crash_guard {
            lock.push_str(&format!(
                "[ROLLBACK] Əvvəlki işlək versiyaya (SHA: {}) geri qayıdış başladılır...\n",
                old_image_id
            ));
        } else {
            lock.push_str(&format!(
                "[ROLLBACK] Yeni versiya işə düşmədi. Əvvəlki işlək versiya (SHA: {}) yenidən aktivləşdirilir...\n",
                old_image_id
            ));
        }
        let _ = update_logs_helper(db, deploy_id, &lock).await;
    }

    let esc_name = crate::utils::shell_escape(&app.name);
    let esc_old_img = crate::utils::shell_escape(old_image_id);
    let rollback_cmd = format!(
        "sudo docker rm -f {name} || true && sudo docker run -d --name {name} --restart always -p {port}:{port} {env} {img}",
        name = esc_name,
        port = app.port,
        env = env_args,
        img = esc_old_img,
    );

    let rollback_res = run_ssh_cmd_stream_server_helper(
        executor,
        server,
        temp_key_path,
        rollback_cmd,
        db.clone(),
        deploy_id.to_string(),
        logs.clone(),
    )
    .await;

    match rollback_res {
        Ok(true) => {
            {
                let mut lock_rb = logs.lock().await;
                lock_rb.push_str("[ROLLBACK SUCCESS] Uğursuz quraşdırmadan sonra əvvəlki işlək versiyaya geri qayıdış (rollback) tamamlandı! 🎉 Layihə aktiv qalacaq.\n");
                let _ = update_logs_helper(db, deploy_id, &lock_rb).await;
            }
            finalize_deploy_with_app_status(db, executor, deploy_id, app_id, "failed", Some("running")).await;
        }
        _ => {
            {
                let mut lock_rb = logs.lock().await;
                lock_rb.push_str("[ROLLBACK FAILED] Əvvəlki versiyaya geri qayıdış baş tutmadı! Tətbiq sönülü qaldı.\n");
                let _ = update_logs_helper(db, deploy_id, &lock_rb).await;
            }
            finalize_deploy(db, executor, deploy_id, app_id, "failed").await;
        }
    }
}

/// Server restart sonrası yarımçıq qalmış (`queued`, `building`, `deploying`) deploy qeydlərini
/// deterministik şəkildə `failed` statusuna keçirir, `finished_at` möhürləyir və
/// uyğun tətbiq statuslarını `stopped` vəziyyətinə qaytarır.
pub async fn recover_deployments_on_startup(db: &SqlitePool) -> usize {
    let stuck: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(logs, '') FROM deployments WHERE status IN ('queued', 'building', 'deploying')"
    )
    .fetch_all(db)
    .await
    .unwrap_or_default();

    let count = stuck.len();
    for (dep_id, mut prev_logs) in stuck {
        if !prev_logs.ends_with('\n') && !prev_logs.is_empty() {
            prev_logs.push('\n');
        }
        prev_logs.push_str("[RECOVERY] Server yenidən başladıldığı üçün yarımçıq deploy dayandırıldı.\n");
        let _ = update_logs_helper(db, &dep_id, &prev_logs).await;
    }

    let _ = sqlx::query(
        "UPDATE deployments SET status = 'failed', finished_at = COALESCE(finished_at, CURRENT_TIMESTAMP) WHERE status IN ('queued', 'building', 'deploying')"
    )
    .execute(db)
    .await;

    let _ = sqlx::query(
        "UPDATE applications SET status = 'stopped' WHERE status IN ('queued', 'deploying')"
    )
    .execute(db)
    .await;

    count
}


fn probe_http_status(completed: bool, output: &str) -> Option<u16> {
    let raw = output.lines().last()?.trim();
    if !completed || raw.len() != 3 { return None; }
    raw.parse::<u16>().ok().filter(|n| (200..600).contains(n))
}

#[test]
fn http_probe_rejects_transport_errors_and_preserves_http_errors() {
    for raw in ["", "000", "000000", "curl failed", "600"] {
        assert_eq!(probe_http_status(true, raw), None);
    }
    assert_eq!(probe_http_status(false, "200"), None);
    for status in [200, 302, 403, 503] {
        assert_eq!(probe_http_status(true, &status.to_string()), Some(status));
    }
}


// Preserve existing tags for valid lowercase names. Namespace normalized names
// by their original bytes so Lechek and lechek cannot overwrite one another.
fn local_image_tag(name: &str) -> String {
    let slug = name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>().join("-").to_ascii_lowercase();
    let valid = name.split(['.', '_', '-']).all(|part| !part.is_empty())
        && name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c));
    if valid {
        return format!("{name}:latest");
    }
    let key: String = name.bytes().map(|b| format!("{b:02x}")).collect();
    format!("md-local/{key}/{slug}:latest")
}

#[test]
fn local_image_tag_matches_both_build_modes() {
    assert_eq!(local_image_tag("web-api_2.0"), "web-api_2.0:latest");
    let tag = local_image_tag("Lechek");
    assert!(tag.ends_with("/lechek:latest"));
    assert_ne!(tag, local_image_tag("lechek"));
    assert!(local_image_tag("Web..api_").ends_with("/web-api:latest"));
    assert!(build_dockerfile_mode_cmd("Lechek", "Dockerfile", None, true).contains(&tag));
    assert!(build_buildpack_dockerfile_cmd("Lechek", 8081, false, "", "", "").contains(&tag));
}
