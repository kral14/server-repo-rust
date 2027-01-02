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

pub(crate) fn get_app_container_lock(app_id: &str) -> Arc<tokio::sync::Mutex<()>> {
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

    // Silinmədə və ya yarımçıq silinmədə olan layihəyə yeni deploy bloklanır
    if app.status == "deleting" || app.status == "delete_failed" {
        return Err(DeployTriggerError::Internal(
            "Bu layihə silinmə mərhələsindədir — yeni deploy başladıla bilməz.".to_string(),
        ));
    }

    let direct_slot = deploy_queue.try_reserve_slot(&app.server_id).await;
    if let Err(ref q_err) = direct_slot {
        if !deploy_queue.peek_has_queued_app(&app_id).await {
            return Err(DeployTriggerError::QueueFull(q_err.clone()));
        }
    }

    let mut tx = crate::db::ImmediateTx::begin(&db).await.map_err(DeployTriggerError::Internal)?;

    // Silinmə ilə yarış şəraitini bağlamaq üçün əməliyyat daxilində tətbiq və serverin mövcudluğunu təsdiqləyirik
    let app_exists: Option<(String,)> = sqlx::query_as("SELECT id FROM applications WHERE id = ? AND status NOT IN ('deleting', 'delete_failed')")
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

        let host_port = app.port;
        let container_port = app.container_port.unwrap_or(app.port);
        let service_kind_early = app
            .service_kind
            .as_deref()
            .unwrap_or("web")
            .trim()
            .to_ascii_lowercase();
        let needs_port_check = service_kind_early == "web";
        let deploy_short: String = deploy_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(8)
            .collect::<String>()
            .to_ascii_lowercase();
        let deploy_short = if deploy_short.is_empty() { "00000000".to_string() } else { deploy_short };
        let app_build_root = format!("/data/masterdeploy/builds/{}/{}", app.name, deploy_short);
        let norm_build_ctx = crate::build_plan::validate_relative_repo_path(
            app.build_context.as_deref().unwrap_or("."),
            "build_context",
        )
        .unwrap_or_else(|_| ".".to_string());

        {
            let mut lock = logs.lock().await;
            if needs_port_check {
                lock.push_str(&format!("[0/5] Port toqquşması və Firewall icazəsi yoxlanılır (Host: {} → Konteyner: {})...\n", host_port, container_port));
            } else {
                lock.push_str(&format!("[0/5] '{}' xidmət növü üçün port toqquşması yoxlaması atlanır.\n", service_kind_early));
            }
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
        }

        let port_check_cmd = if !needs_port_check {
            "echo \"===PORT_OK===\"".to_string()
        } else if crate::ssh::is_local_server(&server) {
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
                host_port, app.name, crate::utils::shell_escape(&app.name),
                container_port, host_port, host_port, container_port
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
                host_port, app.name, host_port, host_port, host_port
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
            lock.push_str("[1/5] Yığım qovluğu və yazma icazəsi yoxlanılır...\n");
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
        }
        
        let prep_cmd = build_workspace_cmd(&app.name, &deploy_short, app.deploy_type.as_deref() != Some("image"));
        match run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, prep_cmd, db_clone.clone(), deploy_id.clone(), logs.clone()).await {
            Ok(true) => {
                let mut lock = logs.lock().await;
                lock.push_str("[SUCCESS] Layihə qovluğu hazırdır.\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            }
            _ => {
                let mut lock = logs.lock().await;
                lock.push_str("[ERROR] Layihə qovluğu hazırlana bilmədi. SSH istifadəçisinin sudo və yazma icazəsini yoxlayın.\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                return;
            }
        }

        let mut built_sha: Option<String> = None;
        let mut built_image_id: Option<String> = None;
        let deploy_type = app.deploy_type.clone().unwrap_or_else(|| "git".to_string());
        let deploy_image_tag = if deploy_type == "image" {
            app.registry_image.clone().unwrap_or_else(|| local_image_tag(&app.name))
        } else {
            local_image_tag_for_deploy(&app.name, &deploy_short)
        };
        if deploy_type == "image" {
            let reg_img = app.registry_image.clone().unwrap_or_default();
            let reg_host = parse_registry_host(&reg_img);
            let is_exact_ghcr = reg_host == "ghcr.io";
            {
                let mut lock = logs.lock().await;
                lock.push_str(&format!("[2/5] Registry imici uzaq serverə çəkilir (Host: {}, Image: {})...\n", reg_host, reg_img));
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            }

            let explicit_reg_user = app
                .registry_username
                .as_deref()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .or_else(|| std::env::var("MD_REGISTRY_USER").ok().filter(|s| !s.trim().is_empty()));

            let esc_reg_img = crate::utils::shell_escape(&reg_img);
            // Anonim yükləmə öz boş müvəqqəti DOCKER_CONFIG qovluğunda icra olunur ki,
            // hostun əvvəlki ~/.docker/config.json sessiyasından asılı qalmasın.
            let anon_pull_cmd = format!(
                "MD_DCFG=$(mktemp -d /tmp/.md-dcfg-XXXXXX) && trap 'rm -rf \"$MD_DCFG\"' EXIT && sudo env DOCKER_CONFIG=\"$MD_DCFG\" docker pull {}",
                esc_reg_img
            );

            let mut pull_ok = if explicit_reg_user.is_none() {
                let mut lock = logs.lock().await;
                lock.push_str("[INFO] Anonim docker pull təcrid olunmuş DOCKER_CONFIG ilə icra olunur (token göndərilmir)...\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                drop(lock);
                matches!(
                    run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, anon_pull_cmd, db_clone.clone(), deploy_id.clone(), logs.clone()).await,
                    Ok(true)
                )
            } else {
                false
            };

            if !pull_ok && (explicit_reg_user.is_some() || is_exact_ghcr) {
                // KRİTİK TƏHLÜKƏSİZLİK: qlobal github_token YALNIZ dəqiq 'ghcr.io' hostuna göndərilə bilər!
                if !is_exact_ghcr {
                    let mut lock = logs.lock().await;
                    lock.push_str(&format!("[ERROR] Təhlükəsizlik qadağası: '{}' hostu üçün qlobal GitHub tokeni göndərilmədi. Bu registry üçün ayrıca host-uyğun giriş məlumatı tələb olunur.\n", reg_host));
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                    finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                    return;
                }
                let token_row: Option<(String,)> = sqlx::query_as("SELECT value FROM settings WHERE key = 'github_token'")
                    .fetch_optional(&db_clone)
                    .await
                    .unwrap_or_default();
                let github_token = token_row.map(|r| r.0).unwrap_or_default();
                if github_token.trim().is_empty() {
                    let mut lock = logs.lock().await;
                    lock.push_str("[ERROR] Özəl ghcr.io imici üçün uyğun GitHub tokeni tapılmadı.\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                    finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                    return;
                }
                let reg_user = explicit_reg_user.unwrap_or_else(|| "x-access-token".to_string());
                {
                    let mut lock = logs.lock().await;
                    lock.push_str("[DEBUG] ghcr.io-ya təcrid olunmuş DOCKER_CONFIG ilə daxil olunur və pull icra edilir...\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }
                let stdin_token = format!("{}\n", github_token.trim());
                // Login və pull EYNİ müvəqqəti DOCKER_CONFIG-də icra olunur; login uğursuz olarsa gizlədilmir!
                let auth_pull_cmd = format!(
                    "MD_DCFG=$(mktemp -d /tmp/.md-dcfg-XXXXXX) && trap 'rm -rf \"$MD_DCFG\"' EXIT && (sudo env DOCKER_CONFIG=\"$MD_DCFG\" docker login ghcr.io -u {u} --password-stdin || {{ echo '[ERROR] Registry girişi uğursuz oldu'; exit 1; }}) && sudo env DOCKER_CONFIG=\"$MD_DCFG\" docker pull {img}",
                    u = crate::utils::shell_escape(&reg_user),
                    img = esc_reg_img,
                );
                let auth_ok = executor_clone
                    .run_ssh_stream_with_stdin(
                        &server,
                        &temp_key_path,
                        &auth_pull_cmd,
                        Some(&stdin_token),
                        logs.clone(),
                        &deploy_id,
                        Some(db_clone.clone()),
                    )
                    .await;
                pull_ok = matches!(auth_ok, Ok(true));
            }

            if pull_ok {
                let mut lock = logs.lock().await;
                lock.push_str("[SUCCESS] Registry imici uğurla çəkildi.\n");
                lock.push_str("[3/5] Docker build mərhələsi keçildi (Hazır imic istifadə olunur).\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                let id_cmd = format!(
                    "sudo docker image inspect --format '{{{{.Id}}}}' {}",
                    esc_reg_img
                );
                let id_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                let id_ok = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, id_cmd, db_clone.clone(), String::new(), id_logs.clone()).await;
                let d_out = id_logs.lock().await.lines().last().unwrap_or("").trim().to_string();
                if d_out.starts_with("sha256:") && !d_out.contains(' ') {
                    built_image_id = Some(d_out);
                } else if !matches!(id_ok, Ok(true)) || (!d_out.is_empty() && d_out != "ok") {
                    let mut lock = logs.lock().await;
                    lock.push_str(&format!("[ERROR] Çəkilmiş imicin dəyişməz ID-si oxunmadı ('{}') — dəyişən tag ilə davam etmək dayandırıldı.\n", d_out));
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                    finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                    return;
                }
            } else {
                let mut lock = logs.lock().await;
                lock.push_str("[ERROR] Docker pull/login command failed. Registry imici mövcud deyil və ya giriş icazəsi yoxdur.\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                return;
            }

            if let Err(preflight_err) = perform_preflight_env_and_service_checks(&executor_clone, &app, &server, &temp_key_path, &db_clone, &deploy_id, &logs, false).await {
                let mut lock = logs.lock().await;
                lock.push_str(&format!("\n[XƏTA] Deploy dayandırıldı: {}\n", preflight_err));
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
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
                finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                return;
            }

            {
                let mut lock = logs.lock().await;
                lock.push_str(&format!("[2/5] Git repository təcrid olunmuş qovluğa klonlanır (Branch: {}, Qovluq: {})...\n", branch, app_build_root));
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            }
            
            // The exclusive mkdir above succeeded. Only this deploy owns this checkout.
            let cleanup_checkout = || async {
                let cmd = format!("rm -rf -- {}", crate::utils::shell_escape(&app_build_root));
                if !matches!(run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, cmd, db_clone.clone(), String::new(), logs.clone()).await, Ok(true)) {
                    logs.lock().await.push_str("[WARN] Müvəqqəti yığım qovluğu təmizlənmədi.\n");
                }
            };
            let gh_token = crate::github::for_app(&db_clone, &app.id).await;
            let clean_url_no_creds = crate::utils::format_github_repo_url(clean_repo_url, None);
            let is_exact_github_git = parse_git_host(&clean_url_no_creds) == Some("github.com");
            let git_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));

            let git_ok = if let Some(ref tok) = gh_token.as_deref().map(str::trim).filter(|s| !s.is_empty() && is_exact_github_git) {
                // Token YALNIZ dəqiq 'github.com' hostuna, stdin ilə və http.extraHeader olaraq ötürülür!
                let git_cmd = build_git_clone_isolated_cmd(&app_build_root, &clean_url_no_creds, &branch, true);
                let stdin_tok = format!("{}\n", tok);
                let r = executor_clone
                    .run_ssh_stream_with_stdin(
                        &server,
                        &temp_key_path,
                        &git_cmd,
                        Some(&stdin_tok),
                        logs.clone(),
                        &deploy_id,
                        Some(db_clone.clone()),
                    )
                    .await;
                matches!(r, Ok(true))
            } else {
                let git_cmd = build_git_clone_isolated_cmd(&app_build_root, &clean_url_no_creds, &branch, false);
                matches!(
                    run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, git_cmd, db_clone.clone(), deploy_id.clone(), logs.clone()).await,
                    Ok(true)
                )
            };
            
            if git_ok {
                let sha_cmd = format!(
                    "git -C {} rev-parse HEAD 2>/dev/null || true",
                    crate::utils::shell_escape(&app_build_root)
                );
                let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, sha_cmd, db_clone.clone(), String::new(), git_logs.clone()).await;
                let parsed_sha = git_logs.lock().await.lines().last().unwrap_or("").trim().to_string();
                if parsed_sha.len() >= 7 && parsed_sha.chars().all(|c| c.is_ascii_hexdigit()) {
                    built_sha = Some(parsed_sha.clone());
                }
                let mut lock = logs.lock().await;
                if let Some(ref s) = built_sha {
                    lock.push_str(&format!("[SUCCESS] Repository cloned cleanly (built SHA: {}).\n", s));
                } else {
                    lock.push_str("[SUCCESS] Repository cloned cleanly.\n");
                }
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            } else {
                cleanup_checkout().await;
                let mut lock = logs.lock().await;
                lock.push_str("[ERROR] Git klonlama alınmadı. Yuxarıdakı Git xətasını yoxlayın.\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                return;
            }

            if let Err(preflight_err) = perform_preflight_env_and_service_checks_in_dir(&executor_clone, &app, &server, &temp_key_path, &db_clone, &deploy_id, &logs, true, &app_build_root, &norm_build_ctx).await {
                cleanup_checkout().await;
                let mut lock = logs.lock().await;
                lock.push_str(&format!("\n[XƏTA] Deploy dayandırıldı: {}\n", preflight_err));
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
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

            // Runtime ENV values are NEVER baked into generated Dockerfile layers (prevents secret leaks in image history).
            // They are injected exclusively at container runtime.
            let docker_env_instructions = String::new();

            let build_pack_type = app
                .build_mode
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| app.build_pack_type.clone())
                .unwrap_or_else(|| "auto".to_string());
            
            let build_cmd = if build_pack_type == "buildpack" {
                {
                    let mut lock = logs.lock().await;
                    lock.push_str(&format!("Buildpack seçilib (kontekst: '{}'). Layihə tipi yoxlanılır (saxta fallback/sleep yoxdur)...\n", norm_build_ctx));
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }

                let bc = app.build_command.clone().unwrap_or_default();
                let rc = app.run_command.clone().unwrap_or_default();
                build_buildpack_dockerfile_cmd_in_dir(
                    &app_build_root,
                    &norm_build_ctx,
                    &deploy_image_tag,
                    container_port,
                    no_cache,
                    &docker_env_instructions,
                    &bc,
                    &rc,
                )
            } else if build_pack_type == "auto" {
                {
                    let mut lock = logs.lock().await;
                    lock.push_str(&format!("Avtomatik qurucu rejimi (kontekst: '{}'): əvvəl Dockerfile, yoxdursa layihə manifestləri yoxlanılır...\n", norm_build_ctx));
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }
                let bc = app.build_command.clone().unwrap_or_default();
                let rc = app.run_command.clone().unwrap_or_default();
                build_auto_mode_cmd_in_dir(
                    &app_build_root,
                    &norm_build_ctx,
                    &deploy_image_tag,
                    container_port,
                    app.target.as_deref(),
                    no_cache,
                    &bc,
                    &rc,
                )
            } else {
                let df_path = app.dockerfile_path.clone().unwrap_or_default();
                let df_file = if df_path.trim().is_empty() { "Dockerfile".to_string() } else { df_path.trim().to_string() };
                build_dockerfile_mode_cmd_in_dir(&app_build_root, &norm_build_ctx, &deploy_image_tag, &df_file, app.target.as_deref(), no_cache)
            };
            
            let build_result = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, build_cmd, db_clone.clone(), deploy_id.clone(), logs.clone()).await;
            cleanup_checkout().await;
            match build_result {
                Ok(true) => {
                    let id_cmd = format!(
                        "sudo docker image inspect --format '{{{{.Id}}}}' {}",
                        crate::utils::shell_escape(&deploy_image_tag)
                    );
                    let id_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                    let id_ok = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, id_cmd, db_clone.clone(), String::new(), id_logs.clone()).await;
                    let img_id = id_logs.lock().await.lines().last().unwrap_or("").trim().to_string();
                    if img_id.starts_with("sha256:") && !img_id.contains(' ') {
                        built_image_id = Some(img_id);
                    } else if !matches!(id_ok, Ok(true)) || (!img_id.is_empty() && img_id != "ok") {
                        let mut lock = logs.lock().await;
                        lock.push_str(&format!("[ERROR] Yığılmış imicin dəyişməz ID-si oxunmadı ('{}') — dəyişən tag ilə davam etmək dayandırıldı.\n", img_id));
                        let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                        finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "failed").await;
                        return;
                    }
                    let mut lock = logs.lock().await;
                    lock.push_str(&format!("[SUCCESS] Docker image yığıldı (tag: {}).\n", deploy_image_tag));
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }
                _ => {
                    let mut lock = logs.lock().await;
                    lock.push_str("[ERROR] Docker build failed.\n");
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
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
            finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "cancelled").await;
            return;
        }

        {
            let mut lock = logs.lock().await;
            lock.push_str("[4/5] Əvvəlki işlək konteyner bərpa üçün qorunur (rename rollback strategiyası)...\n");
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
        }
        
        let mut old_image_id = String::new();
        let mut old_host_port: i64 = app.port;
        let old_active_container_name = app.effective_container_name().to_string();
        let esc_old_active_name = crate::utils::shell_escape(&old_active_container_name);
        let inspect_old_cmd = format!(
            "sudo docker inspect --type container --format 'SHA: {{{{.Image}}}} | İmic: {{{{.Config.Image}}}} | Yaradılma: {{{{.Created}}}} | Başlama: {{{{.State.StartedAt}}}} | CID: {{{{.Id}}}}' {} 2>/dev/null || echo 'Tapılmadı'",
            esc_old_active_name
        );
        let old_image_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
        let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, inspect_old_cmd, db_clone.clone(), String::new(), old_image_logs.clone()).await;
        let old_image_info = old_image_logs.lock().await.trim().to_string();
        let has_old_container_info = !old_image_info.is_empty() && old_image_info != "Tapılmadı";
        if has_old_container_info {
            if old_image_info.contains("SHA: ") {
                if let Some(sha_part) = old_image_info.split('|').next() {
                    old_image_id = sha_part.replace("SHA: ", "").trim().to_string();
                }
            }
            let old_port_cmd = format!(
                "sudo docker port {} 2>/dev/null | head -n 1 | sed -n 's/.*:\\([0-9][0-9]*\\)$/\\1/p' || true",
                esc_old_active_name
            );
            let old_port_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
            let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, old_port_cmd, db_clone.clone(), String::new(), old_port_logs.clone()).await;
            if let Ok(p) = old_port_logs.lock().await.trim().parse::<i64>() {
                if (1..=65535).contains(&p) {
                    old_host_port = p;
                }
            }
            let mut lock = logs.lock().await;
            lock.push_str(&format!("[INFO] Köhnə versiya məlumatı (HostPort: {}):\n  {}\n", old_host_port, old_image_info));
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
        }

        let health_path = crate::build_plan::validate_health_path(
            app.health_path.as_deref().unwrap_or("/"),
        )
        .unwrap_or_else(|_| "/".to_string());
        let health_expected = crate::build_plan::validate_expected_status(
            app.health_expected_status.as_deref().unwrap_or("2xx"),
        )
        .unwrap_or_else(|_| "2xx".to_string());
        let service_kind = service_kind_early.clone();
        let restart_policy = match service_kind.as_str() {
            "job" => "no",
            "worker" => "unless-stopped",
            _ => "always",
        };

        // Aktiv (V1) versiyanın öz təsdiqlənmiş parametrlərini yeni redaktə olunmuş dəyərlərdən ayır!
        let old_health_path = app
            .active_health_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&health_path)
            .to_string();
        let old_health_expected = app
            .active_health_expected
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&health_expected)
            .to_string();
        let old_service_kind = app
            .active_service_kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&service_kind)
            .to_string();
        let old_host_port = app.active_host_port.unwrap_or(old_host_port);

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
        if !has_port_env && service_kind == "web" {
            env_args.push_str(&format!(" -e PORT={}", container_port));
        }

        let mut runtime_flags = String::new();
        if let Some(wd) = app.work_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            runtime_flags.push_str(&format!(" -w {}", crate::utils::shell_escape(wd)));
        }
        if let Some(mem) = app.memory_limit.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            runtime_flags.push_str(&format!(" --memory {}", crate::utils::shell_escape(mem)));
        }
        if let Some(cpu) = app.cpu_limit.filter(|c| *c > 0.0) {
            runtime_flags.push_str(&format!(" --cpus {}", cpu));
        }
        if let Some(ep) = app.entrypoint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            runtime_flags.push_str(&format!(" --entrypoint {}", crate::utils::shell_escape(ep)));
        }
        let cmd_suffix = app
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|c| format!(" sh -c {}", crate::utils::shell_escape(c)))
            .unwrap_or_default();

        // Dəyişə bilən tag yerinə təsdiqlənmiş dəyişməz imic ID-si ilə işə sal!
        let run_image_ref = built_image_id.as_deref().unwrap_or(&deploy_image_tag);
        let esc_image = crate::utils::shell_escape(run_image_ref);
        let esc_name = crate::utils::shell_escape(&app.name);
        let rb_name = format!("{}-rb-{}", app.name, deploy_short);
        let esc_rb_name = crate::utils::shell_escape(&rb_name);
        let mut deploy_strategy = "single_instance_rename";

        // ========================================================
        // 🛡️ PARALEL NAMİZƏD YOXLAMASI (V1 DAYANDIRILMADAN!)
        // ========================================================
        if service_kind == "web" && has_old_container_info {
            let cand_name = format!("{}-cand-{}", app.name, deploy_short);
            let esc_cand = crate::utils::shell_escape(&cand_name);
            let is_gateway_routed: bool = match sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM gateway_public WHERE primary_id = ? OR backup_id = ?"
            )
            .bind(&app_id_clone)
            .bind(&app_id_clone)
            .fetch_one(&db_clone)
            .await
            {
                Ok(cnt) => cnt > 0,
                Err(e) if e.to_string().contains("no such table") => false,
                Err(e) => {
                    // Fail-closed: Gateway marşrutlarını oxuya bilmədiksə V1-i heç vaxt dayandırma!
                    let drop_cand = format!("sudo docker rm -f {} >/dev/null 2>&1 || true", esc_cand);
                    let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, drop_cand, db_clone.clone(), String::new(), logs.clone()).await;
                    let err_msg = format!("Gateway marşrutları yoxlanarkən SQL xətası: {}", e);
                    let mut lock = logs.lock().await;
                    lock.push_str(&format!("[ERROR] {} — V1 toxunulmaz saxlanıldı.\n", err_msg));
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                    finalize_deploy_with_details(
                        &db_clone,
                        &executor_clone,
                        &deploy_id,
                        &app_id_clone,
                        "failed",
                        Some("running"),
                        DeployFinalizeDetails {
                            app_ready: None,
                            last_deploy_status: Some("failed"),
                            last_deploy_error: Some(&err_msg),
                            deploy_strategy: Some("candidate_promote"),
                            ..Default::default()
                        },
                    )
                    .await;
                    return;
                }
            };

            let cand_run_cmd = format!(
                "sudo docker rm -f {cand} >/dev/null 2>&1 || true && sudo docker run -d --name {cand} --label md.deployment={deploy_id} --restart {rpol} -p 127.0.0.1::{cport}{rflags} {env} {img}{csfx}",
                cand = esc_cand,
                rpol = if is_gateway_routed { "always" } else { "no" },
                cport = container_port,
                rflags = runtime_flags,
                env = env_args,
                img = esc_image,
                csfx = cmd_suffix,
            );
            let cand_started = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, cand_run_cmd, db_clone.clone(), deploy_id.clone(), logs.clone()).await;
            let cand_port_opt = if matches!(cand_started, Ok(true)) {
                let p_cmd = format!(
                    "sudo docker port {} {}/tcp 2>/dev/null | head -n 1 | sed -n 's/.*:\\([0-9][0-9]*\\)$/\\1/p' || true",
                    esc_cand, container_port
                );
                let p_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, p_cmd, db_clone.clone(), String::new(), p_logs.clone()).await;
                let parsed = p_logs.lock().await.trim().parse::<i64>().ok().filter(|p| (1..=65535).contains(p));
                parsed
            } else {
                None
            };

            if let Some(cand_port) = cand_port_opt {
                deploy_strategy = if is_gateway_routed { "candidate_promote" } else { "candidate_precheck_swap" };
                {
                    let mut lock = logs.lock().await;
                    lock.push_str(&format!("[CANDIDATE] V2 namizədi V1-ə toxunmadan təcrid olunmuş 127.0.0.1:{} ünvanında yoxlanılır (strategiya: {})...\n", cand_port, deploy_strategy));
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }
                tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;
                let cand_state_cmd = format!(
                    "sudo docker inspect --format '{{{{.State.Status}}}}|{{{{.State.Running}}}}|{{{{.State.ExitCode}}}}' {} 2>/dev/null || echo 'NOT_FOUND'",
                    esc_cand
                );
                let cand_state_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, cand_state_cmd, db_clone.clone(), String::new(), cand_state_logs.clone()).await;
                let cs_str = cand_state_logs.lock().await.trim().to_string();
                let cs_parts: Vec<&str> = cs_str.split('|').collect();
                let cand_running = cs_parts.len() >= 3 && cs_parts[1] == "true" && cs_parts[2] == "0";

                let (cand_ok, cand_code, cand_err) = if !cand_running {
                    let cl_cmd = format!("sudo docker logs --tail 30 {} 2>&1 || true", esc_cand);
                    let cl_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                    let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, cl_cmd, db_clone.clone(), String::new(), cl_logs.clone()).await;
                    let mut lock = logs.lock().await;
                    lock.push_str(&format!("\n❌ [CANDIDATE CRASH] V2 namizədi dayandı ({}); V1 heç vaxt dayandırılmadı!\n{}\n", cs_str, cl_logs.lock().await.trim()));
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                    (false, None, Some(format!("Namizəd konteyner dayandı: {}", cs_str)))
                } else {
                    let hcmd = build_http_readiness_cmd(cand_port, &health_path, &health_expected, &cand_name);
                    let hlogs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                    let hres = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, hcmd, db_clone.clone(), String::new(), hlogs.clone()).await;
                    let hout = hlogs.lock().await.clone();
                    let bad_hc = hout.contains("===DOCKER_UNHEALTHY===") || hout.contains("===DOCKER_STARTING_TIMEOUT===");
                    let code = probe_http_status(matches!(hres, Ok(true)), &hout);
                    if !bad_hc && matches!(code, Some(s) if crate::build_plan::status_matches_expectation(s, &health_expected)) {
                        let mut lock = logs.lock().await;
                        lock.push_str(&format!("✅ [CANDIDATE READY] V2 namizədi hazır oldu (HTTP: {:?}).\n", code));
                        let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                        (true, code.map(|c| c as i64), None)
                    } else {
                        let mut lock = logs.lock().await;
                        lock.push_str(&format!("❌ [CANDIDATE FAILED] V2 namizədi {} cavabını vermədi (faktiki: {:?}, bad_hc: {}). V1 toxunulmaz qaldı (0ms fasilə)!\n", health_expected, code, bad_hc));
                        let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                        (false, code.map(|c| c as i64), Some(format!("Namizəd HTTP hazırlıq yoxlamasından keçmədi: {:?}", code)))
                    }
                };

                if !cand_ok {
                    // Hər halda müvəqqəti namizədi təmizlə; V1 100% aktiv qalır!
                    let drop_cand = format!("sudo docker rm -f {} >/dev/null 2>&1 || true", esc_cand);
                    let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, drop_cand, db_clone.clone(), String::new(), logs.clone()).await;
                    finalize_deploy_with_details(
                        &db_clone,
                        &executor_clone,
                        &deploy_id,
                        &app_id_clone,
                        "failed",
                        Some("running"),
                        DeployFinalizeDetails {
                            app_ready: None, // V1-in hazır statusu qorunur!
                            last_deploy_status: Some("failed"),
                            last_deploy_error: cand_err.as_deref(),
                            last_deploy_downtime_ms: Some(0),
                            deploy_strategy: Some(deploy_strategy),
                            ..Default::default()
                        },
                    )
                    .await;
                    return;
                }

                    // Gateway üzərindən yönləndirilən veb tətbiqdə YOXLANMIŞ EYNİ namizəd konteynerini
                    // əvvəlcə pending_* kimi qeyd et (V1 active_* toxunulmaz qalır!), Gateway-dən
                    // fail-closed təsdiq al, YALNIZ sonra success yazıb köhnə konteyneri sil!
                    if is_gateway_routed {
                        let previous_id = old_image_info.rsplit_once("CID: ").map(|(_,v)|v.trim())
                            .filter(|v|v.len()==64 && v.bytes().all(|b|b.is_ascii_hexdigit()));
                        let handover_started_unix = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs_f64();

                        // Mərhələ 1: Namizədi pending_* kimi Gateway-ə təqdim et (V1 active_* dəyişmir!)
                        let stage_res = sqlx::query(
                            "UPDATE applications
                             SET pending_container_name = ?, pending_host_port = ?, pending_container_port = ?, pending_deploy_id = ?, pending_health_path = ?, pending_health_expected = ?, pending_old_id = ?
                             WHERE id = ? AND status NOT IN ('deleting', 'delete_failed') AND (current_deployment_id = ? OR current_deployment_id IS NULL)"
                        )
                        .bind(&cand_name)
                        .bind(cand_port)
                        .bind(container_port)
                        .bind(&deploy_id)
                        .bind(&health_path)
                        .bind(&health_expected)
                        .bind(previous_id)
                        .bind(&app_id_clone)
                        .bind(&deploy_id)
                        .execute(&db_clone)
                        .await;
                        match stage_res {
                            Ok(r) if r.rows_affected() == 1 => {}
                            Err(e) if e.to_string().contains("no such column") => {
                                // Legacy schema without pending_* columns still requires fail-closed Gateway confirmation!
                            }
                            other => {
                                let drop_cand = format!("sudo docker rm -f {} >/dev/null 2>&1 || true", esc_cand);
                                let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, drop_cand, db_clone.clone(), String::new(), logs.clone()).await;
                                let err_msg = format!("Gateway namizədini qeyd etmək alınmadı: {:?}", other);
                                let mut lock = logs.lock().await;
                                lock.push_str(&format!("[ERROR] {} — V1 toxunulmaz saxlanıldı.\n", err_msg));
                                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                                finalize_deploy_with_details(
                                    &db_clone,
                                    &executor_clone,
                                    &deploy_id,
                                    &app_id_clone,
                                    "failed",
                                    Some("running"),
                                    DeployFinalizeDetails {
                                        app_ready: None,
                                        last_deploy_status: Some("failed"),
                                        last_deploy_error: Some(&err_msg),
                                        deploy_strategy: Some("candidate_promote"),
                                        ..Default::default()
                                    },
                                )
                                .await;
                                return;
                            }
                        }

                        // Mərhələ 2: Fail-closed Gateway təsdiqi (hesabat yoxdursa/köhnədirsə/SQL xətasıdırsa -> FALSE!)
                        let gw_confirmed = wait_gateway_ack(
                            &db_clone,
                            std::path::Path::new("/run/mdpublic/status.json"),
                            &app_id_clone,
                            &cand_name,
                            cand_port,
                            std::time::Duration::from_secs(20),
                            Some(handover_started_unix.floor()),
                            Some((&deploy_id, container_port, &health_expected)),
                        )
                        .await;

                        if !gw_confirmed {
                            reject_candidate(&db_clone, &app_id_clone, &deploy_id).await;
                            let err_msg = format!("Gateway yeni marşrutu ({}:{}) təsdiqləmədi — V1 toxunulmaz saxlanıldı, köhnə konteyner silinmədi.", cand_name, cand_port);
                            let mut lock = logs.lock().await;
                            lock.push_str(&format!("[ERROR] {}\n", err_msg));
                            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                            finalize_deploy_with_details(
                                &db_clone,
                                &executor_clone,
                                &deploy_id,
                                &app_id_clone,
                                "failed",
                                Some("running"),
                                DeployFinalizeDetails {
                                    app_ready: None, // V1-in hazır statusu qorunur!
                                    last_deploy_status: Some("failed"),
                                    last_deploy_error: Some(&err_msg),
                                    last_deploy_downtime_ms: None,
                                    deploy_strategy: Some("candidate_promote"),
                                    ..Default::default()
                                },
                            )
                            .await;
                            return;
                        }

                        // Mərhələ 3: Final sahiblik və ləğv yoxlaması
                        if !is_deployment_owner(&db_clone, &app_id_clone, &deploy_id).await
                            || is_deployment_cancelled(&db_clone, &deploy_id).await
                        {
                            reject_candidate(&db_clone, &app_id_clone, &deploy_id).await;
                            finalize_deploy(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "cancelled").await;
                            return;
                        }

                        // Mərhələ 4: Gateway təsdiqləndi -> atomik DB commit (active_* = cand_*, pending_* = NULL)
                        let details = DeployFinalizeDetails {
                            app_ready: Some(1),
                            last_health_code: cand_code,
                            last_deploy_status: Some("success"),
                            last_deploy_error: None,
                            built_sha: built_sha.as_deref(),
                            built_image_id: built_image_id.as_deref(),
                            running_version: built_sha.as_deref().or(built_image_id.as_deref()),
                            update_active_snapshot: true,
                            active_container_name: Some(&cand_name),
                            active_host_port: Some(cand_port),
                            active_container_port: Some(container_port),
                            active_health_path: Some(&health_path),
                            active_health_expected: Some(&health_expected),
                            active_service_kind: Some(&service_kind),
                            last_deploy_downtime_ms: None,
                            deploy_strategy: Some("candidate_promote"),
                        };
                        let committed = finalize_deploy_with_details(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "success", None, details).await;
                        if !committed {
                            reject_candidate(&db_clone, &app_id_clone, &deploy_id).await;
                            finalize_deploy_with_details(&db_clone, &executor_clone, &deploy_id, &app_id_clone,
                                "failed", Some("running"), DeployFinalizeDetails {
                                    last_deploy_status: Some("failed"),
                                    last_deploy_error: Some("Yeni versiyanın bazaya yazılması alınmadı."),
                                    ..Default::default()
                                }).await;
                            return;
                        }
                        // The cleanup ticket retires the old Docker ID only after the real cutover.
                        if !wait_for_gateway_target_ready(&db_clone, &app_id_clone, &cand_name, cand_port,
                            std::time::Duration::from_secs(20)).await {
                            eprintln!("Gateway cutover pending for {deploy_id}, retaining old container");
                        }
                        return;
                    }

                // Fixed host port cutover: verified candidate cleared before brief stop->rename->start
                let drop_cand = format!("sudo docker rm -f {} >/dev/null 2>&1 || true", esc_cand);
                let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, drop_cand, db_clone.clone(), String::new(), logs.clone()).await;
            } else if !matches!(cand_started, Ok(true)) {
                // Namizəd başlaya bilmədisə V1-i HEÇ VAXT dayandırma!
                let mut lock = logs.lock().await;
                lock.push_str("[ERROR] V2 namizəd konteyneri işə düşmədi — V1 toxunulmaz saxlanıldı (dayandırılmadı).\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                finalize_deploy_with_details(
                    &db_clone,
                    &executor_clone,
                    &deploy_id,
                    &app_id_clone,
                    "failed",
                    Some("running"),
                    DeployFinalizeDetails {
                        app_ready: None,
                        last_deploy_status: Some("failed"),
                        last_deploy_error: Some("V2 namizəd konteyneri işə düşmədi"),
                        last_deploy_downtime_ms: None,
                        deploy_strategy: Some("candidate_precheck_swap"),
                        ..Default::default()
                    },
                )
                .await;
                return;
            } else {
                // Namizəd başlayıb, amma portu oxunmadı: V1-i HEÇ VAXT dayandırma!
                let drop_cand = format!("sudo docker rm -f {} >/dev/null 2>&1 || true", esc_cand);
                let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, drop_cand, db_clone.clone(), String::new(), logs.clone()).await;
                let mut lock = logs.lock().await;
                lock.push_str("[ERROR] V2 namizəd konteynerinin portu oxunmadı — namizəd təmizləndi, V1 toxunulmaz saxlanıldı (dayandırılmadı).\n");
                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                finalize_deploy_with_details(
                    &db_clone,
                    &executor_clone,
                    &deploy_id,
                    &app_id_clone,
                    "failed",
                    Some("running"),
                    DeployFinalizeDetails {
                        app_ready: None,
                        last_deploy_status: Some("failed"),
                        last_deploy_error: Some("V2 namizəd konteynerinin portu oxunmadı"),
                        last_deploy_downtime_ms: None,
                        deploy_strategy: Some("candidate_precheck_swap"),
                        ..Default::default()
                    },
                )
                .await;
                return;
            }
        }

        let cutover_start = std::time::Instant::now();
        // Rename-based rollback preserves exact old container config (port, ENV, cmd, resources, mounts, networks).
        let preserve_cmd = format!(
            "sudo docker rm -f {rb} >/dev/null 2>&1 || true; if sudo docker container inspect {old_name} >/dev/null 2>&1; then sudo docker stop --time 5 {old_name} >/dev/null 2>&1 || true; sudo docker rename {old_name} {rb} && echo '===RB_SAVED==='; fi",
            rb = esc_rb_name,
            old_name = esc_old_active_name,
        );
        let preserve_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
        let preserve_ok = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, preserve_cmd, db_clone.clone(), deploy_id.clone(), preserve_logs.clone()).await;
        let has_rb_container = preserve_logs.lock().await.contains("===RB_SAVED===");
        if has_old_container_info && !has_rb_container && !matches!(preserve_ok, Ok(true)) {
            let mut lock = logs.lock().await;
            lock.push_str("[ERROR] V1 konteynerini bərpa üçün qorumaq mümkün olmadı — V1-i riskə atmamaq üçün deploy dayandırıldı.\n");
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
            finalize_deploy_with_details(
                &db_clone,
                &executor_clone,
                &deploy_id,
                &app_id_clone,
                "failed",
                Some("running"),
                DeployFinalizeDetails {
                    last_deploy_status: Some("failed"),
                    last_deploy_error: Some("Köhnə konteyneri bərpa üçün qorumaq alınmadı"),
                    ..Default::default()
                },
            )
            .await;
            return;
        }

        {
            let mut lock = logs.lock().await;
            lock.push_str(&format!("[5/5] Yeni konteyner işə salınır (Host: {} → Konteyner: {}, Növ: {}, Restart: {}, Strategiya: {}, İmic: {})...\n", host_port, container_port, service_kind, restart_policy, deploy_strategy, run_image_ref));
            if app.privileged.unwrap_or(0) != 0 {
                lock.push_str("[WARN] Köhnə 'privileged=1' sahəsi təhlükəsizlik səbəbindən avtomatik aktivləşdirilmədi.\n");
            }
            let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
        }

        let port_flag = if service_kind == "web" {
            format!(" -p {}:{}", host_port, container_port)
        } else {
            String::new()
        };

        let run_cmd = format!(
            "sudo docker run -d --name {name} --restart {rpol}{pflag}{rflags} {env} {img}{csfx}",
            name = esc_name,
            rpol = restart_policy,
            pflag = port_flag,
            rflags = runtime_flags,
            env = env_args,
            img = esc_image,
            csfx = cmd_suffix,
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

                let (mut is_running, mut exit_code, mut status_val, mut job_timed_out) = (false, "0".to_string(), "unknown".to_string(), false);
                if service_kind == "job" {
                    // Birdəfəlik 'job' üçün son çıxış kodu alınana qədər məhdud müddət gözlə!
                    let job_timeout = app.auto_deploy_timeout.unwrap_or(60).clamp(10, 300);
                    let wait_cmd = format!(
                        "WCODE=$(timeout {to} sudo docker wait {name} 2>/dev/null); WRC=$?; if [ \"$WRC\" = \"124\" ]; then echo '===JOB_TIMEOUT==='; elif [ -z \"$WCODE\" ]; then echo '===JOB_ERR==='; else echo \"===JOB_EXIT:$WCODE===\"; fi",
                        to = job_timeout,
                        name = esc_name,
                    );
                    let wlogs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                    let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, wait_cmd, db_clone.clone(), deploy_id.clone(), wlogs.clone()).await;
                    let wout = wlogs.lock().await.clone();
                    if wout.contains("===JOB_TIMEOUT===") {
                        job_timed_out = true;
                        status_val = "timeout".to_string();
                        exit_code = "124".to_string();
                    } else if let Some(rest) = wout.split("===JOB_EXIT:").nth(1) {
                        let code_s = rest.split("===").next().unwrap_or("1").trim();
                        exit_code = code_s.to_string();
                        status_val = "exited".to_string();
                    } else {
                        status_val = "error".to_string();
                        exit_code = "1".to_string();
                    }
                } else {
                    tokio::time::sleep(tokio::time::Duration::from_secs(4)).await;
                    let inspect_state_cmd = format!(
                        "sudo docker inspect --format '{{{{.State.Status}}}}|{{{{.State.Running}}}}|{{{{.State.ExitCode}}}}|{{{{.State.Error}}}}' {} 2>/dev/null || echo 'NOT_FOUND'",
                        esc_name
                    );
                    let state_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                    let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, inspect_state_cmd, db_clone.clone(), String::new(), state_logs.clone()).await;
                    let state_str = state_logs.lock().await.trim().to_string();
                    if !state_str.is_empty() && state_str != "NOT_FOUND" {
                        let parts: Vec<&str> = state_str.split('|').collect();
                        if parts.len() >= 3 {
                            status_val = parts[0].to_string();
                            is_running = parts[1] == "true";
                            exit_code = parts[2].to_string();
                        }
                    }
                }

                let state_ok = if service_kind == "job" {
                    !job_timed_out && exit_code == "0" && status_val == "exited"
                } else {
                    is_running && exit_code == "0"
                };

                if !state_ok {
                    // ❌ KONTEYNER ÇÖKÜB / CRASHED / JOB FAILED!
                    let app_crash_logs_cmd = format!("sudo docker logs --tail 40 {} 2>&1", esc_name);
                    let crash_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                    let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, app_crash_logs_cmd, db_clone.clone(), String::new(), crash_logs.clone()).await;
                    let crash_output = crash_logs.lock().await.trim().to_string();

                    {
                        let mut lock = logs.lock().await;
                        lock.push_str("\n============================================================\n");
                        lock.push_str(&format!("❌ [CRASH GUARD] Tətbiq konteyneri uğursuz oldu! (Status: {}, Exit Code: {})\n", status_val, exit_code));
                        lock.push_str("============================================================\n");
                        lock.push_str("📜 [TƏTBİQİN DAXİLİ XƏTA LOQU]:\n");
                        lock.push_str(&crash_output);
                        lock.push_str("\n============================================================\n\n");
                        let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                    }

                    // Rollback V1-in ÖZ yoxlama parametrlərini (old_host_port, old_health_path, old_health_expected) işlədir!
                    perform_rollback_and_finalize(
                        &db_clone,
                        &executor_clone,
                        &server,
                        &temp_key_path,
                        &app,
                        &app_id_clone,
                        &deploy_id,
                        &old_image_id,
                        &rb_name,
                        has_rb_container,
                        old_host_port,
                        &old_health_path,
                        &old_health_expected,
                        &old_service_kind,
                        &env_args,
                        logs.clone(),
                        true,
                        Some(format!("Konteyner dayandı (Status: {}, Exit Code: {})", status_val, exit_code)),
                    )
                    .await;
                    return;
                }

                // Web services MUST return the expected HTTP status (never 000/5xx) AND Docker HEALTHCHECK must not be unhealthy/starting!
                let (http_ok, health_code, health_err) = if service_kind == "web" {
                    let http_check_cmd = build_http_readiness_cmd(host_port, &health_path, &health_expected, &app.name);
                    let http_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
                    let checked = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, http_check_cmd, db_clone.clone(), String::new(), http_logs.clone()).await;
                    let output = http_logs.lock().await;
                    let docker_unhealthy = output.contains("===DOCKER_UNHEALTHY===");
                    let docker_starting_timeout = output.contains("===DOCKER_STARTING_TIMEOUT===");
                    let code = probe_http_status(matches!(checked, Ok(true)), &output);
                    drop(output);
                    if docker_unhealthy {
                        let mut lock = logs.lock().await;
                        lock.push_str("❌ [HEALTHCHECK FAILED] Docker HEALTHCHECK statusu 'unhealthy' qaytardı — rollback icra olunur.\n");
                        let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                        (false, code.map(|c| c as i64), Some("Docker HEALTHCHECK unhealthy oldu".to_string()))
                    } else if docker_starting_timeout {
                        let mut lock = logs.lock().await;
                        lock.push_str("❌ [HEALTHCHECK FAILED] Docker HEALTHCHECK 'starting' mərhələsində vaxt limitini aşdı — erkən hazır elan edilmədi.\n");
                        let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                        (false, code.map(|c| c as i64), Some("Docker HEALTHCHECK starting vaxt limiti aşdı".to_string()))
                    } else {
                        match code {
                            Some(status) if crate::build_plan::status_matches_expectation(status, &health_expected) => {
                                let mut lock = logs.lock().await;
                                lock.push_str(&format!("✅ [HEALTHCHECK] Host {} → Konteyner {} ({}), HTTP Status: {}\n", host_port, container_port, health_path, status));
                                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                                (true, Some(status as i64), None)
                            }
                            other => {
                                let mut lock = logs.lock().await;
                                lock.push_str(&format!("❌ [HEALTHCHECK FAILED] Port {} ({}) gözlənilən {} cavabını vermədi (faktiki: {:?}). Səhv versiya uğur kimi qəbul edilmir — rollback icra olunur.\n", host_port, health_path, health_expected, other));
                                let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                                (false, other.map(|c| c as i64), Some(format!("HTTP hazırlıq yoxlaması uğursuz oldu: {:?}", other)))
                            }
                        }
                    }
                } else {
                    let mut lock = logs.lock().await;
                    lock.push_str(&format!("ℹ️ [HEALTHCHECK] '{}' xidmət növü üçün HTTP yoxlaması tələb olunmur (exit_code={}, status={}).\n", service_kind, exit_code, status_val));
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                    (true, None, None)
                };

                if !http_ok {
                    // Rollback V1-in ÖZ yoxlama parametrlərini işlədir!
                    perform_rollback_and_finalize(
                        &db_clone,
                        &executor_clone,
                        &server,
                        &temp_key_path,
                        &app,
                        &app_id_clone,
                        &deploy_id,
                        &old_image_id,
                        &rb_name,
                        has_rb_container,
                        old_host_port,
                        &old_health_path,
                        &old_health_expected,
                        &old_service_kind,
                        &env_args,
                        logs.clone(),
                        true,
                        health_err,
                    )
                    .await;
                    return;
                }

                let downtime_ms = cutover_start.elapsed().as_millis() as i64;
                let details = DeployFinalizeDetails {
                    app_ready: Some(if service_kind == "web" { 1 } else { 0 }),
                    last_health_code: health_code,
                    last_deploy_status: Some("success"),
                    last_deploy_error: None,
                    built_sha: built_sha.as_deref(),
                    built_image_id: built_image_id.as_deref(),
                    running_version: built_sha.as_deref().or(built_image_id.as_deref()),
                    update_active_snapshot: true,
                    active_container_name: Some(&app.name),
                    active_host_port: Some(host_port),
                    active_container_port: Some(container_port),
                    active_health_path: Some(&health_path),
                    active_health_expected: Some(&health_expected),
                    active_service_kind: Some(&service_kind),
                    last_deploy_downtime_ms: Some(downtime_ms),
                    deploy_strategy: Some(deploy_strategy),
                };
                let final_app_st = if service_kind == "job" {
                    Some("stopped")
                } else {
                    None
                };
                // Bərpa nüsxəsi YALNIZ aktiv versiyanın bazaya uğurlu yazılışından SONRA silinir!
                let committed = finalize_deploy_with_details(&db_clone, &executor_clone, &deploy_id, &app_id_clone, "success", final_app_st, details).await;
                if committed && is_deployment_owner(&db_clone, &app_id_clone, &deploy_id).await {
                    if has_rb_container {
                        let drop_rb_cmd = format!("sudo docker rm -f {} >/dev/null 2>&1 || true", esc_rb_name);
                        let _ = run_ssh_cmd_stream_server_helper(&executor_clone, &server, &temp_key_path, drop_rb_cmd, db_clone.clone(), String::new(), logs.clone()).await;
                    }
                    let mut lock = logs.lock().await;
                    lock.push_str(&format!("[SUCCESS] Aktiv versiya bazaya yazıldı (keçid vaxtı: {} ms, strategiya: {}). Müvəqqəti rollback nüsxəsi və yığım qovluğu təmizləndi.\n", downtime_ms, deploy_strategy));
                    let _ = update_logs_helper(&db_clone, &deploy_id, &lock).await;
                }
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
                    &rb_name,
                    has_rb_container,
                    old_host_port,
                    &old_health_path,
                    &old_health_expected,
                    &old_service_kind,
                    &env_args,
                    logs.clone(),
                    false,
                    Some("Docker konteyner işə salınmadı".to_string()),
                )
                .await;
            }
        }
        // `_key_guard` burada avtomatik drop olunur və müvəqqəti SSH açarını təhlükəsiz silir.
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

    // Cancel only the staged version. Leave a confirmed serving snapshot online.
    reject_candidate(&state.db, &deployment.application_id, &deploy_id).await;
    let _ = sqlx::query(
        "UPDATE applications 
         SET status = CASE WHEN active_container_name IS NOT NULL AND app_ready = 1 THEN 'running' ELSE 'stopped' END
         WHERE id = ? AND status NOT IN ('deleting', 'delete_failed') AND (current_deployment_id = ? OR current_deployment_id IS NULL)"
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

#[derive(Default, Clone)]
pub struct DeployFinalizeDetails<'a> {
    pub app_ready: Option<i64>,
    pub last_health_code: Option<i64>,
    pub last_deploy_status: Option<&'a str>,
    pub last_deploy_error: Option<&'a str>,
    pub built_sha: Option<&'a str>,
    pub built_image_id: Option<&'a str>,
    pub running_version: Option<&'a str>,
    pub update_active_snapshot: bool,
    pub active_container_name: Option<&'a str>,
    pub active_host_port: Option<i64>,
    pub active_container_port: Option<i64>,
    pub active_health_path: Option<&'a str>,
    pub active_health_expected: Option<&'a str>,
    pub active_service_kind: Option<&'a str>,
    pub last_deploy_downtime_ms: Option<i64>,
    pub deploy_strategy: Option<&'a str>,
}

pub async fn finalize_deploy(
    db: &SqlitePool,
    executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
    deploy_id: &str,
    app_id: &str,
    status: &str,
) -> bool {
    finalize_deploy_with_details(db, executor, deploy_id, app_id, status, None, DeployFinalizeDetails::default()).await
}

pub async fn finalize_deploy_with_app_status(
    db: &SqlitePool,
    executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
    deploy_id: &str,
    app_id: &str,
    status: &str,
    app_status_override: Option<&str>,
) -> bool {
    finalize_deploy_with_details(db, executor, deploy_id, app_id, status, app_status_override, DeployFinalizeDetails::default()).await
}

pub async fn finalize_deploy_with_details(
    db: &SqlitePool,
    executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
    deploy_id: &str,
    app_id: &str,
    status: &str,
    app_status_override: Option<&str>,
    details: DeployFinalizeDetails<'_>,
) -> bool {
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

    // ATOMİK SAHİBLİK VƏ TRANZAKSİYA QORUMASI (Round 4):
    // 1. BEGIN IMMEDIATE istifadə edirik ki paralel worker-lər SQLite DEFERRED->WRITE deadlock-u
    //    (dərhal SQLITE_BUSY) almasın; busy/locked hallarında qısa backoff ilə təkrar sınaq edilir.
    // 2. Əvvəlcə deployment və tətbiqin cari sahiblik vəziyyətini oxu.
    // 3. Köhnə/ləğv olunmuş/əvəzlənmiş iş yeni uğurlu versiyanı HEÇ VAXT 'stopped' edə bilməz.
    // 4. Hər SQL xətası və gözlənilən rows_affected yoxlanır; səhvdə bütün tranzaksiya ROLLBACK olur!
    fn is_sqlite_busy(err: &sqlx::Error) -> bool {
        let s = err.to_string().to_ascii_lowercase();
        s.contains("database is locked") || s.contains("database is busy") || s.contains("sqlite_busy")
    }

    let mut committed = false;
    for attempt in 0..8u64 {
        let mut conn = match db.acquire().await {
            Ok(c) => c,
            Err(e) => {
                if is_sqlite_busy(&e) && attempt < 7 {
                    tokio::time::sleep(tokio::time::Duration::from_millis(25 * (attempt + 1))).await;
                    continue;
                }
                eprintln!("[ERROR] finalize_deploy acquire failed for {}: {}", deploy_id, e);
                return false;
            }
        };

        if let Err(e) = sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await {
            if is_sqlite_busy(&e) && attempt < 7 {
                tokio::time::sleep(tokio::time::Duration::from_millis(25 * (attempt + 1))).await;
                continue;
            }
            eprintln!("[ERROR] finalize_deploy BEGIN IMMEDIATE failed for {}: {}", deploy_id, e);
            return false;
        }

        let tx_res: Result<bool, sqlx::Error> = async {
            let dep_row: Option<(String, Option<String>)> = sqlx::query_as(
                "SELECT status, CAST(finished_at AS TEXT) FROM deployments WHERE id = ? AND application_id = ?"
            )
            .bind(deploy_id)
            .bind(app_id)
            .fetch_optional(&mut *conn)
            .await?;

            let Some((existing_dep_status, existing_dep_finished)) = dep_row else {
                return Ok(false);
            };

            // Idempotent repeat completion: artıq tamamlanmış uğurlu işi təkrar yazma!
            if final_status == "success" && existing_dep_status == "success" && existing_dep_finished.is_some() {
                return Ok(false);
            }

            let owner_opt: Option<Option<String>> = sqlx::query_scalar(
                "SELECT current_deployment_id FROM applications WHERE id = ? AND status NOT IN ('deleting', 'delete_failed')"
            )
            .bind(app_id)
            .fetch_optional(&mut *conn)
            .await?;

            // Ləğv olunmuş deployment üçün gecikmiş 'success'/'failed' çağırışı:
            // Statusu dəyişmə və applications-a toxunma, amma finished_at boşdursa möhürlə ki köhnə işçi loq yaza bilməsin.
            if final_status != "cancelled" && existing_dep_status == "cancelled" {
                if existing_dep_finished.is_none() {
                    sqlx::query(
                        "UPDATE deployments SET finished_at = CURRENT_TIMESTAMP WHERE id = ? AND status = 'cancelled' AND finished_at IS NULL"
                    )
                    .bind(deploy_id)
                    .execute(&mut *conn)
                    .await?;
                    sqlx::query("COMMIT").execute(&mut *conn).await?;
                } else {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                }
                // Return Ok(false) WITHOUT a second rollback if already committed/rolled back via explicit sentinel:
                return Err(sqlx::Error::RowNotFound);
            }

            let is_owner = match owner_opt {
                Some(Some(ref cur)) => cur == deploy_id,
                Some(None) => true,
                None => {
                    if final_status == "cancelled" {
                        false
                    } else {
                        return Ok(false);
                    }
                }
            };

            // Əvəzlənmiş (superseded) iş yeni 'success' qeydini HEÇ VAXT 'stopped' edə bilməz!
            if final_status == "success" && !is_owner {
                if existing_dep_status != "success" && existing_dep_status != "cancelled" && existing_dep_status != "failed" {
                    sqlx::query(
                        "UPDATE deployments SET status = 'cancelled', finished_at = COALESCE(finished_at, CURRENT_TIMESTAMP) WHERE id = ? AND application_id = ?"
                    )
                    .bind(deploy_id)
                    .bind(app_id)
                    .execute(&mut *conn)
                    .await?;
                    sqlx::query("COMMIT").execute(&mut *conn).await?;
                } else {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                }
                return Err(sqlx::Error::RowNotFound);
            }

            let res = if final_status == "cancelled" {
                sqlx::query("UPDATE deployments SET status = 'cancelled', finished_at = CURRENT_TIMESTAMP WHERE id = ? AND application_id = ?")
                    .bind(deploy_id)
                    .bind(app_id)
                    .execute(&mut *conn)
                    .await?
            } else {
                sqlx::query("UPDATE deployments SET status = ?, finished_at = CURRENT_TIMESTAMP WHERE id = ? AND application_id = ? AND status != 'cancelled'")
                    .bind(final_status)
                    .bind(deploy_id)
                    .bind(app_id)
                    .execute(&mut *conn)
                    .await?
            };

            if res.rows_affected() != 1 {
                return Ok(false);
            }

            if final_status == "success" {
                sqlx::query("UPDATE deployments SET status = 'stopped' WHERE application_id = ? AND status = 'success' AND id != ?")
                    .bind(app_id)
                    .bind(deploy_id)
                    .execute(&mut *conn)
                    .await?;
            }

            if is_owner {
                let keep_running = final_status == "cancelled" &&
                    sqlx::query_scalar::<_,bool>("SELECT app_ready=1 AND active_container_name IS NOT NULL FROM applications WHERE id=?")
                        .bind(app_id).fetch_one(&mut *conn).await.unwrap_or(false);
                let app_status = if keep_running { "running" } else { app_status };
                let st_res = sqlx::query(
                    "UPDATE applications SET status = ?
                     WHERE id = ? AND status NOT IN ('deleting','delete_failed')
                       AND (current_deployment_id = ? OR current_deployment_id IS NULL)"
                )
                .bind(app_status)
                .bind(app_id)
                .bind(deploy_id)
                .execute(&mut *conn)
                .await?;

                if st_res.rows_affected() != 1 {
                    return Ok(false);
                }

                // Optional Round 2/3 readiness & build metadata columns (STRICT error + row-count check!)
                if details.app_ready.is_some()
                    || details.last_health_code.is_some()
                    || details.last_deploy_status.is_some()
                    || details.last_deploy_error.is_some()
                    || details.built_sha.is_some()
                    || details.built_image_id.is_some()
                    || details.running_version.is_some()
                {
                    let eff_deploy_status = details.last_deploy_status.unwrap_or(final_status);
                    let meta_res = sqlx::query(
                        "UPDATE applications SET
                            app_ready = COALESCE(?, app_ready),
                            last_health_code = COALESCE(?, last_health_code),
                            last_health_checked_at = CASE WHEN ? IS NOT NULL THEN CURRENT_TIMESTAMP ELSE last_health_checked_at END,
                            last_deploy_status = ?,
                            last_deploy_error = ?,
                            last_built_sha = COALESCE(?, last_built_sha),
                            last_built_image_id = COALESCE(?, last_built_image_id),
                            running_version = COALESCE(?, running_version),
                            last_commit_hash = COALESCE(?, last_commit_hash)
                         WHERE id = ?
                           AND (current_deployment_id = ? OR current_deployment_id IS NULL)"
                    )
                    .bind(details.app_ready)
                    .bind(details.last_health_code)
                    .bind(details.last_health_code)
                    .bind(eff_deploy_status)
                    .bind(details.last_deploy_error)
                    .bind(details.built_sha)
                    .bind(details.built_image_id)
                    .bind(details.running_version)
                    .bind(details.built_sha)
                    .bind(app_id)
                    .bind(deploy_id)
                    .execute(&mut *conn)
                    .await?;

                    if meta_res.rows_affected() != 1 {
                        return Ok(false);
                    }
                }

                if details.update_active_snapshot {
                    let snap_res = sqlx::query(
                        "UPDATE applications SET
                            active_container_name = COALESCE(?, active_container_name),
                            active_host_port = COALESCE(?, active_host_port),
                            active_container_port = COALESCE(?, active_container_port),
                            active_health_path = COALESCE(?, active_health_path),
                            active_health_expected = COALESCE(?, active_health_expected),
                            active_service_kind = COALESCE(?, active_service_kind),
                            active_image_id = COALESCE(?, active_image_id),
                            active_built_sha = COALESCE(?, active_built_sha),
                            last_deploy_downtime_ms = COALESCE(?, last_deploy_downtime_ms),
                            deploy_strategy = COALESCE(?, deploy_strategy)
                         WHERE id = ?
                           AND (current_deployment_id = ? OR current_deployment_id IS NULL)"
                    )
                    .bind(details.active_container_name)
                    .bind(details.active_host_port)
                    .bind(details.active_container_port)
                    .bind(details.active_health_path)
                    .bind(details.active_health_expected)
                    .bind(details.active_service_kind)
                    .bind(details.built_image_id)
                    .bind(details.built_sha)
                    .bind(details.last_deploy_downtime_ms)
                    .bind(details.deploy_strategy)
                    .bind(app_id)
                    .bind(deploy_id)
                    .execute(&mut *conn)
                    .await?;

                    if snap_res.rows_affected() != 1 {
                        return Ok(false);
                    }

                    // Clear staged pending_* columns after successful promotion (ignore on legacy DBs lacking those columns).
                    if let Err(e) = sqlx::query(
                        "UPDATE applications
                         SET pending_container_name = NULL, pending_host_port = NULL, pending_container_port = NULL, pending_deploy_id = NULL, pending_health_path = NULL, pending_health_expected = NULL, pending_old_id = NULL
                         WHERE id = ? AND (pending_deploy_id = ? OR pending_deploy_id IS NULL)"
                    )
                    .bind(app_id)
                    .bind(deploy_id)
                    .execute(&mut *conn)
                    .await
                    {
                        if !e.to_string().contains("no such column") {
                            return Err(e);
                        }
                    }
                } else if details.last_deploy_downtime_ms.is_some() || details.deploy_strategy.is_some() {
                    let dt_res = sqlx::query(
                        "UPDATE applications SET
                            last_deploy_downtime_ms = COALESCE(?, last_deploy_downtime_ms),
                            deploy_strategy = COALESCE(?, deploy_strategy)
                         WHERE id = ?
                           AND (current_deployment_id = ? OR current_deployment_id IS NULL)"
                    )
                    .bind(details.last_deploy_downtime_ms)
                    .bind(details.deploy_strategy)
                    .bind(app_id)
                    .bind(deploy_id)
                    .execute(&mut *conn)
                    .await?;

                    if dt_res.rows_affected() != 1 {
                        return Ok(false);
                    }
                }
            }

            Ok(true)
        }
        .await;

        match tx_res {
            Ok(true) => {
                if let Err(e) = sqlx::query("COMMIT").execute(&mut *conn).await {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                    if is_sqlite_busy(&e) && attempt < 7 {
                        tokio::time::sleep(tokio::time::Duration::from_millis(25 * (attempt + 1))).await;
                        continue;
                    }
                    eprintln!("[ERROR] finalize_deploy COMMIT failed for {}: {}", deploy_id, e);
                    return false;
                }
                committed = true;
                break;
            }
            Ok(false) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                return false;
            }
            Err(sqlx::Error::RowNotFound) => {
                // Already cleanly committed or rolled back in cancelled/superseded early path.
                return false;
            }
            Err(e) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                if is_sqlite_busy(&e) && attempt < 7 {
                    tokio::time::sleep(tokio::time::Duration::from_millis(25 * (attempt + 1))).await;
                    continue;
                }
                eprintln!("[ERROR] finalize_deploy tx failed for app={} dep={}: {}", app_id, deploy_id, e);
                return false;
            }
        }
    }

    if !committed {
        return false;
    }

    if let Ok(Some(app)) = sqlx::query_as::<_, Application>("SELECT * FROM applications WHERE id = ?").bind(app_id).fetch_optional(db).await {
        if final_status == "success" {
            add_activity_log_pro(db, &format!("Deploy uğurla tamamlandı: '{}' (Port: {})", app.name, app.port), "success", Some("Deploy"), Some("System"), Some(app_id), None).await;
            
            // Faktiki yığılmış SHA artıq qeyd olunubsa, sonradan dəyişmiş branch başı ilə əvəz etmə!
            if details.built_sha.is_none() {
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
            }
        } else if final_status == "failed" {
            add_activity_log_pro(db, &format!("Deploy xətası: '{}' qurulumu uğursuz oldu", app.name), "error", Some("Deploy"), Some("System"), Some(app_id), None).await;
        }
    }
    true
}

/// Fail-closed Gateway handover confirmation.
/// - Queries BOTH `primary_id` and `backup_id` in `gateway_public`.
/// - SQL errors (except missing `gateway_public` table) return `false`.
/// - Only an app with genuinely zero Gateway routes returns `true` immediately.
/// - For routed apps: missing/unreadable/invalid/stale status.json, wrong revision,
///   `active != true`, `pending != false`, or role container/port mismatch ALL return `false`.
pub async fn wait_for_gateway_target_ready_at(
    db: &SqlitePool,
    status_path: &std::path::Path,
    app_id: &str,
    expected_container: &str,
    expected_port: i64,
    timeout: std::time::Duration,
    not_before_unix: Option<f64>,
) -> bool {
    wait_gateway_ack(db, status_path, app_id, expected_container, expected_port, timeout, not_before_unix, None).await
}

async fn wait_gateway_ack(
    db: &SqlitePool,
    status_path: &std::path::Path,
    app_id: &str,
    expected_container: &str,
    expected_port: i64,
    timeout: std::time::Duration,
    not_before_unix: Option<f64>,
    attempt: Option<(&str, i64, &str)>,
) -> bool {
    let routes: Vec<(String, String, Option<String>, String)> = match sqlx::query_as(
        "SELECT slug, primary_id, backup_id, revision FROM gateway_public WHERE primary_id = ? OR backup_id = ?"
    )
    .bind(app_id)
    .bind(app_id)
    .fetch_all(db)
    .await
    {
        Ok(rows) => rows,
        Err(e) if e.to_string().contains("no such table") => return attempt.is_none(),
        Err(e) => {
            eprintln!("[ERROR] wait_for_gateway_target_ready SQL failed for app={}: {}", app_id, e);
            return false;
        }
    };

    if routes.is_empty() {
        return attempt.is_none();
    }

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(bytes) = tokio::fs::read(status_path).await {
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                let now_unix = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64();
                let report_time_ok = val["time"].as_f64().is_some_and(|t| {
                    let fresh_vs_now = (now_unix - t).abs() <= 90.0;
                    let fresh_vs_handover = not_before_unix.is_none_or(|nb| t >= nb);
                    fresh_vs_now && fresh_vs_handover
                });
                if report_time_ok {
                    let all_ok = routes.iter().all(|(slug, primary_id, backup_id, rev)| {
                        let r = &val["routes"][slug];
                        let online = r["active"].as_bool() == Some(true)
                            && r["pending"].as_bool() == Some(false);
                        // A broken previous target must not veto a privately verified candidate.
                        // Never accept this proof for public readiness or container cleanup.
                        let recovering = attempt.is_some()
                            && primary_id == app_id && backup_id.is_none()
                            && r["active"].as_bool() == Some(false)
                            && r["recovery_prepared"].as_bool() == Some(true)
                            && slug.split_once('.').is_some_and(|(_, zone)| {
                                !zone.is_empty() && val["cloudflare_zone"].as_str() == Some(zone)
                            });
                        if (!online && !recovering) || r["revision"].as_str() != Some(rev.as_str()) {
                            return false;
                        }
                        let matches_role = |role: &str| {
                            let meta = if attempt.is_some() { &r["prepared"][role] } else { r };
                            let field = |key: &str| if attempt.is_some() {
                                &meta[key]
                            } else {
                                &meta[format!("{role}_{key}")]
                            };
                            if field("container_name").as_str() != Some(expected_container)
                                || field("host_port").as_i64() != Some(expected_port) { return false; }
                            let Some((deploy_id, cport, expected)) = attempt else { return true; };
                            field("app_id").as_str() == Some(app_id)
                                && field("deploy_id").as_str() == Some(deploy_id)
                                && field("container_port").as_i64() == Some(cport)
                                && field("http").as_u64().is_some_and(|code| code < 500 &&
                                    crate::build_plan::status_matches_expectation(code as u16, expected))
                        };
                        let primary_ok = primary_id != app_id || matches_role("active");
                        let backup_ok = backup_id.as_deref() != Some(app_id) || matches_role("backup");
                        primary_ok && backup_ok
                    });
                    if all_ok {
                        let current = sqlx::query_as::<_, (String, String, Option<String>, String)>(
                            "SELECT slug, primary_id, backup_id, revision FROM gateway_public WHERE primary_id = ? OR backup_id = ?"
                        ).bind(app_id).bind(app_id).fetch_all(db).await;
                        return current.is_ok_and(|rows| rows.len() == routes.len() && rows.iter().all(|row| routes.contains(row)));
                    }
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(250)).await;
    }
}

pub async fn wait_for_gateway_target_ready(
    db: &SqlitePool,
    app_id: &str,
    expected_container: &str,
    expected_port: i64,
    timeout: std::time::Duration,
) -> bool {
    wait_for_gateway_target_ready_at(
        db,
        std::path::Path::new("/run/mdpublic/status.json"),
        app_id,
        expected_container,
        expected_port,
        timeout,
        None,
    )
    .await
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
    let default_dir = format!("/data/masterdeploy/apps/{}", app.name);
    perform_preflight_env_and_service_checks_in_dir(executor, app, server, temp_key_path, db_clone, deploy_id, logs, is_git, &default_dir, ".").await
}

#[allow(clippy::too_many_arguments)]
pub async fn perform_preflight_env_and_service_checks_in_dir(
    executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
    app: &Application,
    server: &Server,
    temp_key_path: &str,
    db_clone: &SqlitePool,
    deploy_id: &str,
    logs: &std::sync::Arc<tokio::sync::Mutex<String>>,
    is_git: bool,
    repo_root: &str,
    build_context: &str,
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
        configured_keys.insert("PORT".to_string(), app.container_port.unwrap_or(app.port).to_string());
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
        let effective_dir = if build_context == "." || build_context.is_empty() {
            repo_root.to_string()
        } else {
            format!("{}/{}", repo_root.trim_end_matches('/'), build_context.trim_start_matches('/'))
        };
        let esc_eff = crate::utils::shell_escape(&effective_dir);
        let check_example_cmd = format!(
            "if [ -f {d}/.env.example ]; then cat {d}/.env.example; \
             elif [ -f {d}/.env.sample ]; then cat {d}/.env.sample; \
             elif [ -f {d}/.env.template ]; then cat {d}/.env.template; fi",
            d = esc_eff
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
            "cd {d} && \
             if [ -f package.json ] && grep -E -q '\"(pg|mysql2|prisma|typeorm|mongoose|sequelize)\"' package.json; then echo '===HAS_DB_DEP:Node.js==='; \
             elif [ -f requirements.txt ] && grep -E -i -q '(psycopg2|asyncpg|sqlalchemy|mysqlclient|pymongo)' requirements.txt; then echo '===HAS_DB_DEP:Python==='; \
             elif [ -f Cargo.toml ] && grep -E -q '(sqlx|diesel|tokio-postgres)' Cargo.toml; then echo '===HAS_DB_DEP:Rust==='; \
             elif [ -f go.mod ] && grep -E -q '(lib/pq|gorm|pgx)' go.mod; then echo '===HAS_DB_DEP:Go==='; fi",
            d = esc_eff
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

// Only the SSH user creates/removes leaves. Never give it ownership of the shared
// builds root, recursively chown an old checkout, or reuse a colliding directory.
fn build_workspace_cmd(name: &str, short: &str, git: bool) -> String {
    let app_dir = crate::utils::shell_escape(&format!("/data/masterdeploy/apps/{name}"));
    let mut cmd = format!("sudo mkdir -p {app_dir}");
    if git {
        let parent = crate::utils::shell_escape(&format!("/data/masterdeploy/builds/{name}"));
        let leaf = crate::utils::shell_escape(&format!("/data/masterdeploy/builds/{name}/{short}"));
        cmd.push_str(&format!(
            " && sudo mkdir -p {parent} && test ! -L {parent} \
             && sudo chown -h \"$(id -u):$(id -g)\" {parent} \
             && chmod 700 {parent} && mkdir -m 700 {leaf} && test -w {leaf}"
        ));
    }
    cmd
}

pub fn build_git_clone_isolated_cmd(
    build_dir: &str,
    clean_repo_url: &str,
    branch: &str,
    use_stdin_token: bool,
) -> String {
    let esc_dir = crate::utils::shell_escape(build_dir);
    let esc_url = crate::utils::shell_escape(clean_repo_url);
    let esc_branch = crate::utils::shell_escape(branch);
    if use_stdin_token {
        // Read token from stdin into shell var, pass via transient git extraHeader, NEVER write to remote.origin.url!
        format!(
            "IFS= read -r MD_GH_TOKEN && MD_B64=$(printf 'x-access-token:%s' \"$MD_GH_TOKEN\" | base64 | tr -d '\\n') && unset MD_GH_TOKEN && GIT_TERMINAL_PROMPT=0 git -c http.extraHeader=\"AUTHORIZATION: basic $MD_B64\" clone --depth 1 -b {branch} {url} {dir} && unset MD_B64",
            dir = esc_dir,
            branch = esc_branch,
            url = esc_url,
        )
    } else {
        format!(
            "GIT_TERMINAL_PROMPT=0 git clone --depth 1 -b {branch} {url} {dir}",
            dir = esc_dir,
            branch = esc_branch,
            url = esc_url,
        )
    }
}

pub fn parse_registry_host(image: &str) -> String {
    let img = image.trim();
    if let Some((first, _)) = img.split_once('/') {
        if first.contains('.') || first.contains(':') || first.eq_ignore_ascii_case("localhost") {
            return first.to_ascii_lowercase();
        }
    }
    "docker.io".to_string()
}

pub fn parse_git_host(url: &str) -> Option<&str> {
    let s = url.trim();
    let rest = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .or_else(|| s.strip_prefix("ssh://"))?;
    let authority = rest.split('/').next()?;
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port.split(':').next().unwrap_or(host_port);
    if host.is_empty() { None } else { Some(host) }
}

pub fn build_http_readiness_cmd(
    host_port: i64,
    health_path: &str,
    health_expected: &str,
    container_name: &str,
) -> String {
    let url = format!("http://127.0.0.1:{}{}", host_port, health_path);
    let esc_url = crate::utils::shell_escape(&url);
    let esc_name = crate::utils::shell_escape(container_name);
    let esc_expected = crate::utils::shell_escape(health_expected);
    format!(
        "CODE=000; HSTAT=''; for i in 1 2 3 4 5 6 7 8 9 10 11 12; do \
            HSTAT=$(sudo docker inspect -f '{{{{if .State.Health}}}}{{{{.State.Health.Status}}}}{{{{end}}}}' {name} 2>/dev/null || true); \
            if [ \"$HSTAT\" = \"unhealthy\" ]; then echo '===DOCKER_UNHEALTHY==='; break; fi; \
            if [ \"$HSTAT\" = \"starting\" ]; then [ \"$i\" = 12 ] && echo '===DOCKER_STARTING_TIMEOUT===' || sleep 1; continue; fi; \
            CODE=$(curl -s -o /dev/null -w '%{{http_code}}' --max-time 3 {url} 2>/dev/null) || CODE=000; \
            if python3 -c \"import sys; c=int(sys.argv[1]); exp=sys.argv[2].strip().lower(); ok=(200<=c<500) and any((int(p)==c if p.isdigit() else (int(p[0])*100<=c<int(p[0])*100+100 if len(p)==3 and p.endswith('xx') and p[0] in '234' else (int(p.split('-')[0])<=c<=int(p.split('-')[1]) if '-' in p and all(x.isdigit() for x in p.split('-',1)) else False))) for p in [t.strip() for t in exp.split(',') if t.strip()]); sys.exit(0 if ok else 1)\" \"$CODE\" {exp} 2>/dev/null; then break; fi; \
            [ \"$i\" = 12 ] || sleep 1; \
         done; echo \"$CODE\"",
        name = esc_name,
        url = esc_url,
        exp = esc_expected,
    )
}

pub fn build_git_clone_or_update_cmd(app_name: &str, repo_clone_url: &str, branch: &str) -> String {
    let esc_app_dir = crate::utils::shell_escape(&format!("/data/masterdeploy/apps/{}", app_name));
    let esc_git_dir = crate::utils::shell_escape(&format!("/data/masterdeploy/apps/{}/.git", app_name));
    let esc_url = crate::utils::shell_escape(repo_clone_url);
    let esc_branch = crate::utils::shell_escape(branch);
    let clean_url = crate::utils::format_github_repo_url(repo_clone_url, None);
    let esc_clean_url = crate::utils::shell_escape(&clean_url);
    format!(
        "if [ -d {git_dir} ]; then cd {app_dir} && git remote set-url origin {url} && git fetch --all && git reset --hard origin/{branch} && git remote set-url origin {clean_url}; else rm -rf {app_dir} && git clone -b {branch} {url} {app_dir} && git -C {app_dir} remote set-url origin {clean_url}; fi",
        git_dir = esc_git_dir,
        app_dir = esc_app_dir,
        url = esc_url,
        clean_url = esc_clean_url,
        branch = esc_branch,
    )
}

pub fn build_dockerfile_mode_cmd(app_name: &str, df_file: &str, target: Option<&str>, no_cache: bool) -> String {
    build_dockerfile_mode_cmd_in_dir(
        &format!("/data/masterdeploy/apps/{}", app_name),
        ".",
        &local_image_tag(app_name),
        df_file,
        target,
        no_cache,
    )
}

pub fn build_dockerfile_mode_cmd_in_dir(
    repo_root: &str,
    build_context: &str,
    image_tag: &str,
    df_file: &str,
    target: Option<&str>,
    no_cache: bool,
) -> String {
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
    let ctx_dir = if build_context.trim().is_empty() || build_context == "." {
        repo_root.to_string()
    } else {
        format!("{}/{}", repo_root.trim_end_matches('/'), build_context.trim_start_matches('/'))
    };
    let esc_ctx_dir = crate::utils::shell_escape(&ctx_dir);
    let esc_df = crate::utils::shell_escape(df_file);
    let esc_tag = crate::utils::shell_escape(image_tag);

    // Never create a fake `sleep 3600` Dockerfile! Fail clearly if the selected Dockerfile does not exist.
    format!(
        "cd {app_dir} && if [ ! -f {df} ]; then echo \"[ERROR] Seçilən Dockerfile tapılmadı: {df}\"; exit 1; fi && if sudo docker buildx version >/dev/null 2>&1; then DOCKER_BUILDKIT=1 sudo docker build {target}{cache} -f {df} -t {tag} .; else DOCKER_BUILDKIT=0 sudo docker build {target}{cache} -f {df} -t {tag} .; fi",
        app_dir = esc_ctx_dir,
        df = esc_df,
        target = target_arg,
        cache = cache_flag,
        tag = esc_tag,
    )
}

pub fn build_auto_mode_cmd(
    app_name: &str,
    port: i64,
    target: Option<&str>,
    no_cache: bool,
    bc: &str,
    rc: &str,
) -> String {
    build_auto_mode_cmd_in_dir(
        &format!("/data/masterdeploy/apps/{}", app_name),
        ".",
        &local_image_tag(app_name),
        port,
        target,
        no_cache,
        bc,
        rc,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_auto_mode_cmd_in_dir(
    repo_root: &str,
    build_context: &str,
    image_tag: &str,
    port: i64,
    target: Option<&str>,
    no_cache: bool,
    bc: &str,
    rc: &str,
) -> String {
    let ctx_dir = if build_context.trim().is_empty() || build_context == "." {
        repo_root.to_string()
    } else {
        format!("{}/{}", repo_root.trim_end_matches('/'), build_context.trim_start_matches('/'))
    };
    let esc_ctx_dir = crate::utils::shell_escape(&ctx_dir);
    let df_cmd = build_dockerfile_mode_cmd_in_dir(repo_root, build_context, image_tag, "Dockerfile", target, no_cache);
    let bp_cmd = build_buildpack_dockerfile_cmd_in_dir(repo_root, build_context, image_tag, port, no_cache, "", bc, rc);
    format!(
        "if [ -f {app_dir}/Dockerfile ]; then\n  echo '[AUTO] Dockerfile aşkarlandı — seçilmiş kontekst ilə yığılır.'\n  {df_cmd}\nelse\n  echo '[AUTO] Dockerfile yoxdur — layihə manifestləri yoxlanılır.'\n  {bp_cmd}\nfi",
        app_dir = esc_ctx_dir,
        df_cmd = df_cmd,
        bp_cmd = bp_cmd,
    )
}

/// Buildpack rejimi üçün Dockerfile yaratma əmrini single-quoted heredoc ilə ayrı müvəqqəti
/// fayla (`-f`) yazır ki, Git-dəki orijinal `Dockerfile`, `.dockerignore` və `Cargo.lock`
/// toxunulmaz qalsın. Runtime `ENV` sirləri imic qatına yazılmır. `sleep 3600` ehtiyat yolu
/// tamamilə silinib: naməlum repoda açıq xəta (`exit 1`) qaytarılır.
pub fn build_buildpack_dockerfile_cmd(
    app_name: &str,
    port: i64,
    no_cache: bool,
    _docker_env_instructions: &str,
    bc: &str,
    rc: &str,
) -> String {
    build_buildpack_dockerfile_cmd_in_dir(
        &format!("/data/masterdeploy/apps/{}", app_name),
        ".",
        &local_image_tag(app_name),
        port,
        no_cache,
        _docker_env_instructions,
        bc,
        rc,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_buildpack_dockerfile_cmd_in_dir(
    repo_root: &str,
    build_context: &str,
    image_tag: &str,
    port: i64,
    no_cache: bool,
    _docker_env_instructions: &str,
    bc: &str,
    rc: &str,
) -> String {
    let ctx_dir = if build_context.trim().is_empty() || build_context == "." {
        repo_root.to_string()
    } else {
        format!("{}/{}", repo_root.trim_end_matches('/'), build_context.trim_start_matches('/'))
    };
    let esc_app_dir = crate::utils::shell_escape(&ctx_dir);
    let esc_tag = crate::utils::shell_escape(image_tag);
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
            "cat <<'__MD_DOCKERFILE__' > \"$MD_DF\"\nFROM node:20-alpine AS builder\nWORKDIR /app\nCOPY . .\nRUN {run_build}\nFROM node:20-alpine\nWORKDIR /app\nCOPY --from=builder /app .\nEXPOSE {port}\n{cmd_dir}\n__MD_DOCKERFILE__",
            run_build = bc.trim(),
            port = port,
            cmd_dir = node_cmd_dir,
        )
    } else {
        format!(
            "if [ -f pnpm-lock.yaml ]; then NODE_INST='corepack enable && pnpm install --frozen-lockfile'; NODE_RUN='pnpm run build';\n\
             elif [ -f yarn.lock ]; then NODE_INST='corepack enable && yarn install --frozen-lockfile'; NODE_RUN='yarn build';\n\
             elif [ -f bun.lockb ] || [ -f bun.lock ]; then NODE_INST='npm install -g bun && bun install --frozen-lockfile'; NODE_RUN='bun run build';\n\
             elif [ -f package-lock.json ]; then NODE_INST='npm ci'; NODE_RUN='npm run build';\n\
             else NODE_INST='npm install'; NODE_RUN='npm run build'; fi\n\
             if grep -q '\"build\":' package.json; then\n\
             cat <<'__MD_DOCKERFILE__' > \"$MD_DF\"\nFROM node:20-alpine AS builder\nWORKDIR /app\nCOPY . .\nRUN __MD_NODE_BUILD__\nFROM node:20-alpine\nWORKDIR /app\nCOPY --from=builder /app .\nEXPOSE {port}\n{cmd_dir}\n__MD_DOCKERFILE__\n\
             sed -i \"s|__MD_NODE_BUILD__|$NODE_INST \\&\\& $NODE_RUN|g\" \"$MD_DF\"\n\
             else\n\
             cat <<'__MD_DOCKERFILE__' > \"$MD_DF\"\nFROM node:20-alpine AS builder\nWORKDIR /app\nCOPY . .\nRUN __MD_NODE_BUILD__\nFROM node:20-alpine\nWORKDIR /app\nCOPY --from=builder /app .\nEXPOSE {port}\n{cmd_dir}\n__MD_DOCKERFILE__\n\
             sed -i \"s|__MD_NODE_BUILD__|$NODE_INST|g\" \"$MD_DF\"\n\
             fi",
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
            "cat <<'__MD_DOCKERFILE__' > \"$MD_DF\"\nFROM python:3.12-slim\nWORKDIR /app\nCOPY . .\nRUN {run_build}\nEXPOSE {port}\n{cmd_dir}\n__MD_DOCKERFILE__",
            run_build = py_build_step,
            port = port,
            cmd_dir = format_cmd_directive(rc.trim()),
        )
    } else {
        format!(
            "if [ -f main.py ]; then\n\
             cat <<'__MD_DOCKERFILE__' > \"$MD_DF\"\nFROM python:3.12-slim\nWORKDIR /app\nCOPY . .\nRUN {run_build}\nEXPOSE {port}\nCMD [\"python\", \"main.py\"]\n__MD_DOCKERFILE__\n\
             elif [ -f app.py ]; then\n\
             cat <<'__MD_DOCKERFILE__' > \"$MD_DF\"\nFROM python:3.12-slim\nWORKDIR /app\nCOPY . .\nRUN {run_build}\nEXPOSE {port}\nCMD [\"python\", \"app.py\"]\n__MD_DOCKERFILE__\n\
             else\n\
             echo '[ERROR] Python başlanğıc faylı (main.py/app.py) tapılmadı. run_command sahəsini doldurun.'\n\
             exit 1\n\
             fi",
            run_build = py_build_step,
            port = port,
        )
    };

    let go_build_step = if !bc.trim().is_empty() {
        bc.trim()
    } else {
        "CGO_ENABLED=0 go build -o main ."
    };
    let go_cmd_dir = if !rc.trim().is_empty() {
        format_cmd_directive(rc.trim())
    } else {
        "CMD [\"./main\"]".to_string()
    };
    let go_block = format!(
        "cat <<'__MD_DOCKERFILE__' > \"$MD_DF\"\nFROM golang:1.22-alpine AS builder\nWORKDIR /app\nCOPY . .\nRUN {run_build}\nFROM alpine:latest\nRUN apk add --no-cache ca-certificates\nWORKDIR /app\nCOPY --from=builder /app/main .\nEXPOSE {port}\n{cmd_dir}\n__MD_DOCKERFILE__",
        run_build = go_build_step,
        port = port,
        cmd_dir = go_cmd_dir,
    );

    let rust_build_step = if !bc.trim().is_empty() {
        bc.trim()
    } else {
        "cargo build --release --locked -j 1"
    };
    let rust_bin_copy = if !rc.trim().is_empty() {
        format!("cp {} ./app_bin", crate::utils::shell_escape(rc.trim()))
    } else {
        "cp ./target/release/$(sed -n 's/^name *= *\"\\(.*\\)\"/\\1/p' Cargo.toml | head -n 1) ./app_bin".to_string()
    };
    // Preserve Cargo.lock; NEVER emit BuildKit-only --mount=type=cache when running without BuildKit!
    let rust_block = format!(
        "if sudo docker buildx version >/dev/null 2>&1; then\n\
         cat <<'__MD_DOCKERFILE__' > \"$MD_DF\"\nFROM rust:1-slim AS builder\nRUN apt-get update && apt-get install -y pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*\nWORKDIR /app\nCOPY . .\nRUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/app/target {run_build} && {bin_copy}\nFROM debian:bookworm-slim\nRUN apt-get update && apt-get install -y libssl3 ca-certificates && rm -rf /var/lib/apt/lists/*\nWORKDIR /app\nCOPY --from=builder /app/app_bin ./app_bin\nEXPOSE {port}\nCMD [\"./app_bin\"]\n__MD_DOCKERFILE__\n\
         else\n\
         cat <<'__MD_DOCKERFILE__' > \"$MD_DF\"\nFROM rust:1-slim AS builder\nRUN apt-get update && apt-get install -y pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*\nWORKDIR /app\nCOPY . .\nRUN {run_build} && {bin_copy}\nFROM debian:bookworm-slim\nRUN apt-get update && apt-get install -y libssl3 ca-certificates && rm -rf /var/lib/apt/lists/*\nWORKDIR /app\nCOPY --from=builder /app/app_bin ./app_bin\nEXPOSE {port}\nCMD [\"./app_bin\"]\n__MD_DOCKERFILE__\n\
         fi",
        run_build = rust_build_step,
        bin_copy = rust_bin_copy,
        port = port,
    );

    let static_block = format!(
        "cat <<'__MD_DOCKERFILE__' > \"$MD_DF\"\nFROM nginx:stable-alpine AS md_static_clean\nCOPY . /tmp/md_src\nRUN mkdir -p /tmp/md_clean && cp -r /tmp/md_src/* /tmp/md_clean/ 2>/dev/null || true && find /tmp/md_clean \\( -name '.env' -o -name '.env.*' -o -name '.git*' -o -name '*.key' -o -name '*.pem' -o -name '.npmrc' -o -name '.pypirc' \\) -exec rm -rf {{}} + 2>/dev/null || true\nFROM nginx:stable-alpine\nCOPY --from=md_static_clean /tmp/md_clean /usr/share/nginx/html\nRUN printf 'server {{\\n  listen {port};\\n  root /usr/share/nginx/html;\\n  index index.html;\\n  location / {{ try_files $uri $uri/ /index.html; }}\\n}}\\n' > /etc/nginx/conf.d/default.conf\nEXPOSE {port}\nCMD [\"nginx\", \"-g\", \"daemon off;\"]\n__MD_DOCKERFILE__",
        port = port,
    );

    format!(
        "cd {app_dir} && MD_DF=\"/tmp/.md-gen-$$.Dockerfile\" && trap 'rm -f \"$MD_DF\"' EXIT && if [ -f package.json ]; then\n\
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
         elif [ -f index.html ]; then\n\
         echo 'Static site detected (root index.html).'\n\
         {static_block}\n\
         else\n\
         echo '[ERROR] Qurucu seçilməlidir: uyğun Dockerfile və ya manifest tapılmadı (sleep fallback silinib).'\n\
         exit 1\n\
         fi && if sudo docker buildx version >/dev/null 2>&1; then DOCKER_BUILDKIT=1 sudo docker build {cache} -f \"$MD_DF\" -t {tag} .; else DOCKER_BUILDKIT=0 sudo docker build {cache} -f \"$MD_DF\" -t {tag} .; fi",
        app_dir = esc_app_dir,
        node_block = node_build,
        py_block = py_block,
        go_block = go_block,
        rust_block = rust_block,
        static_block = static_block,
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
    let cur: Option<Option<String>> = sqlx::query_scalar("SELECT current_deployment_id FROM applications WHERE id = ? AND status NOT IN ('deleting', 'delete_failed')")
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
    rb_name: &str,
    has_rb_container: bool,
    old_host_port: i64,
    health_path: &str,
    health_expected: &str,
    service_kind: &str,
    env_args: &str,
    logs: std::sync::Arc<tokio::sync::Mutex<String>>,
    is_crash_guard: bool,
    failure_reason: Option<String>,
) {
    let valid_old_image = !old_image_id.is_empty()
        && old_image_id != "Tapılmadı"
        && crate::utils::validate_registry_image(old_image_id).is_ok();

    if !has_rb_container && !valid_old_image {
        {
            let mut lock = logs.lock().await;
            lock.push_str("[ROLLBACK] Əvvəlki işlək konteyner və ya imic SHA-sı tapılmadığı üçün rollback edilə bilmədi.\n");
            let _ = update_logs_helper(db, deploy_id, &lock).await;
        }
        finalize_deploy_with_details(
            db,
            executor,
            deploy_id,
            app_id,
            "failed",
            None,
            DeployFinalizeDetails {
                app_ready: Some(0),
                last_deploy_status: Some("failed"),
                last_deploy_error: failure_reason.as_deref(),
                ..Default::default()
            },
        )
        .await;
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
        let strategy = if has_rb_container { "qorunmuş konteyner (tam konfiqurasiya)" } else { "əvvəlki imic SHA" };
        if is_crash_guard {
            lock.push_str(&format!("[ROLLBACK] Əvvəlki işlək versiyaya geri qayıdış başladılır ({}, SHA: {})...\n", strategy, old_image_id));
        } else {
            lock.push_str(&format!("[ROLLBACK] Yeni versiya işə düşmədi. Əvvəlki versiya yenidən aktivləşdirilir ({}, SHA: {})...\n", strategy, old_image_id));
        }
        let _ = update_logs_helper(db, deploy_id, &lock).await;
    }

    let esc_name = crate::utils::shell_escape(&app.name);
    let esc_rb = crate::utils::shell_escape(rb_name);
    let rollback_cmd = if has_rb_container {
        format!(
            "sudo docker rm -f {name} >/dev/null 2>&1 || true && sudo docker rename {rb} {name} && sudo docker start {name}",
            name = esc_name,
            rb = esc_rb,
        )
    } else {
        let esc_old_img = crate::utils::shell_escape(old_image_id);
        let hport = app.port;
        let cport = app.container_port.unwrap_or(app.port);
        format!(
            "sudo docker rm -f {name} || true && sudo docker run -d --name {name} --restart always -p {hport}:{cport} {env} {img}",
            name = esc_name,
            hport = hport,
            cport = cport,
            env = env_args,
            img = esc_old_img,
        )
    };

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

    if matches!(rollback_res, Ok(true)) {
        // Bərpanın özünü də HTTP hazırlıq yoxlaması ilə təsdiqlə!
        let (rb_http_ok, rb_code) = if service_kind == "web" {
            let http_check_cmd = build_http_readiness_cmd(old_host_port, health_path, health_expected, &app.name);
            let http_logs = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
            let checked = run_ssh_cmd_stream_server_helper(executor, server, temp_key_path, http_check_cmd, db.clone(), String::new(), http_logs.clone()).await;
            let output = http_logs.lock().await;
            let docker_unhealthy = output.contains("===DOCKER_UNHEALTHY===");
            let code = probe_http_status(matches!(checked, Ok(true)), &output);
            drop(output);
            let ok = !docker_unhealthy && matches!(code, Some(s) if crate::build_plan::status_matches_expectation(s, health_expected));
            (ok, code.map(|c| c as i64))
        } else {
            (true, None)
        };

        if rb_http_ok {
            {
                let mut lock_rb = logs.lock().await;
                lock_rb.push_str(&format!("[ROLLBACK SUCCESS] Əvvəlki işlək versiyaya geri qayıdış tamamlandı və təsdiqləndi (HTTP: {:?})! 🎉\n", rb_code));
                let _ = update_logs_helper(db, deploy_id, &lock_rb).await;
            }
            finalize_deploy_with_details(
                db,
                executor,
                deploy_id,
                app_id,
                "failed",
                Some("running"),
                DeployFinalizeDetails {
                    app_ready: Some(if service_kind == "web" { 1 } else { 0 }),
                    last_health_code: rb_code,
                    last_deploy_status: Some("rolled_back"),
                    last_deploy_error: failure_reason.as_deref(),
                    ..Default::default()
                },
            )
            .await;
        } else {
            {
                let mut lock_rb = logs.lock().await;
                lock_rb.push_str(&format!("[ROLLBACK FAILED] Əvvəlki versiya başladılsa da HTTP hazırlıq yoxlamasından keçmədi (HTTP: {:?}).\n", rb_code));
                let _ = update_logs_helper(db, deploy_id, &lock_rb).await;
            }
            finalize_deploy_with_details(
                db,
                executor,
                deploy_id,
                app_id,
                "failed",
                Some("failed"),
                DeployFinalizeDetails {
                    app_ready: Some(0),
                    last_health_code: rb_code,
                    last_deploy_status: Some("rollback_failed"),
                    last_deploy_error: Some("Rollback sonrası HTTP hazırlıq yoxlaması uğursuz oldu"),
                    ..Default::default()
                },
            )
            .await;
        }
    } else {
        {
            let mut lock_rb = logs.lock().await;
            lock_rb.push_str("[ROLLBACK FAILED] Əvvəlki versiyaya geri qayıdış baş tutmadı! Tətbiq sönülü qaldı.\n");
            let _ = update_logs_helper(db, deploy_id, &lock_rb).await;
        }
        finalize_deploy_with_details(
            db,
            executor,
            deploy_id,
            app_id,
            "failed",
            None,
            DeployFinalizeDetails {
                app_ready: Some(0),
                last_deploy_status: Some("rollback_failed"),
                last_deploy_error: Some("Əvvəlki versiyaya geri qayıdış əmri uğursuz oldu"),
                ..Default::default()
            },
        )
        .await;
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
        "UPDATE applications SET status = CASE WHEN active_container_name IS NOT NULL AND app_ready = 1 THEN 'running' ELSE 'stopped' END WHERE status IN ('queued', 'deploying')"
    )
    .execute(db)
    .await;

    // Recover interrupted deletions so they remain visible and retryable after panel restart.
    let _ = sqlx::query(
        "UPDATE applications SET status = 'delete_failed', runtime_error = COALESCE(runtime_error, 'Panel yenidən başladıldı — silmə əməliyyatını təkrarlayın') WHERE status = 'deleting'"
    )
    .execute(db)
    .await;

    let _ = sqlx::query(
        "UPDATE applications SET pending_container_name = NULL, pending_host_port = NULL, pending_container_port = NULL, pending_deploy_id = NULL, pending_health_path = NULL, pending_health_expected = NULL, pending_old_id = NULL WHERE pending_container_name IS NOT NULL"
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

fn local_image_tag_for_deploy(name: &str, deploy_short: &str) -> String {
    let base = local_image_tag(name);
    let repo = base.strip_suffix(":latest").unwrap_or(&base);
    let tag: String = deploy_short
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect::<String>()
        .to_ascii_lowercase();
    if tag.is_empty() {
        base
    } else {
        format!("{repo}:dep-{tag}")
    }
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

async fn reject_candidate(db: &SqlitePool, app_id: &str, deploy_id: &str) {
    let mut delay = 100;
    loop {
        match sqlx::query("UPDATE applications SET pending_container_name = NULL, pending_host_port = NULL,
            pending_container_port = NULL, pending_deploy_id = NULL, pending_health_path = NULL, pending_health_expected = NULL, pending_old_id = NULL
            WHERE id = ? AND pending_deploy_id = ?")
            .bind(app_id).bind(deploy_id).execute(db).await {
            Ok(_) | Err(sqlx::Error::PoolClosed) => return,
            Err(e) if e.to_string().contains("no such column") => return,
            Err(e) => eprintln!("Gateway rollback pending for {deploy_id}: {e}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        delay = (delay * 2).min(5000);
    }
}

// Retry only durable rollback tickets. The controller echoes tickets from the
// same SQLite snapshot as the routes, after applying nginx configuration.
pub async fn gateway_cleanup_loop(db: SqlitePool, executor: std::sync::Arc<dyn crate::executor::CommandExecutor>) {
    while !db.is_closed() {
        if let Err(e) = clean_rejected(&db, &executor, std::path::Path::new("/run/mdpublic/status.json")).await {
            eprintln!("Gateway cleanup deferred: {e}");
        }
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    }
}

async fn clean_rejected(db: &SqlitePool, executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
                        path: &std::path::Path) -> Result<(), sqlx::Error> {
    let jobs: Vec<(String,String,String,String)> = sqlx::query_as(
        "SELECT deploy_id, app_id, server_id, candidate FROM gateway_cleanup")
        .fetch_all(db).await?;
    if jobs.is_empty() { return Ok(()); }
    let Ok(bytes) = tokio::fs::read(path).await else { return Ok(()); };
    let Ok(report) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return Ok(()); };
    let Some(acks) = report["cleanup"].as_array() else { return Ok(()); };
    for (id,app,server_id,name) in jobs {
        let previous = name.strip_prefix("id:").filter(|cid|cid.len()==64 && cid.bytes().all(|b|b.is_ascii_hexdigit()));
        if !acks.iter().any(|v| v.as_str() == Some(&id)) || (previous.is_none() && crate::utils::validate_docker_name(&name).is_err())
            || uuid::Uuid::parse_str(&id).is_err() { continue; }
        let target: Option<(String,i64)> = sqlx::query_as(
            "SELECT COALESCE(active_container_name, name), COALESCE(active_host_port,port)
             FROM applications WHERE id=? AND server_id=? AND pending_deploy_id IS NULL
               AND COALESCE(active_container_name,name) != ? AND status NOT IN ('stopped','deleting','delete_failed')")
            .bind(&app).bind(&server_id).bind(&name).fetch_optional(db).await?;
        if let Some((active,port)) = target {
            if !wait_for_gateway_target_ready_at(db,path,&app,&active,port,std::time::Duration::ZERO,None).await { continue; }
        } else {
            let attached: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM gateway_public WHERE primary_id=? OR backup_id=?
                UNION ALL SELECT 1 FROM applications WHERE id=? AND (active_container_name=? OR pending_deploy_id IS NOT NULL))")
                .bind(&app).bind(&app).bind(&app).bind(&name).fetch_one(db).await?;
            if attached { continue; }
        }
        let Some(server) = sqlx::query_as::<_,crate::models::Server>("SELECT * FROM servers WHERE id=?")
            .bind(&server_id).fetch_optional(db).await? else { continue; };
        // Select and remove by immutable ID. A reused name never grants ownership.
        let filter = previous.map(|cid|format!("id={cid}")).unwrap_or_else(||format!("label=md.deployment={id}"));
        let cmd = format!("cid=$(sudo docker ps -aq --no-trunc --filter {filter}) || exit 1; [ -z \"$cid\" ] || sudo docker rm -f \"$cid\"");
        if crate::applications::run_ssh_command_with_executor(db,executor,&server,&cmd).await.is_ok() {
            sqlx::query("DELETE FROM gateway_cleanup WHERE deploy_id=?").bind(id).execute(db).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod workspace_tests {
    use super::*;

    #[test]
    fn checkout_owned_by_ssh_user_does_not_replace_a_sibling() {
        let prep = build_workspace_cmd("lechek", "d895c8b3", true);
        assert!(prep.contains("sudo chown -h \"$(id -u):$(id -g)\" '/data/masterdeploy/builds/lechek'"));
        assert!(prep.contains("&& mkdir -m 700 '/data/masterdeploy/builds/lechek/d895c8b3'"));
        assert!(!prep.contains("chown -R"));
        assert!(!build_workspace_cmd("lechek", "d895c8b3", false).contains("/builds/"));
        for auth in [true, false] {
            let clone = build_git_clone_isolated_cmd("/data/masterdeploy/builds/lechek/d895c8b3",
                "https://github.com/example/lechek.git", "main", auth);
            assert!(!clone.contains("rm -"));
            assert!(!clone.contains("sudo"));
            assert!(clone.contains("clone --depth 1"));
        }
    }
}
