use axum::{
    extract::{Path as AxumPath, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use uuid::Uuid;
use sqlx::SqlitePool;
use crate::models::{Application, CreateApplicationInput, UpdateApplicationInput, QuickAutoDeployInput, Server};
use crate::utils::add_activity_log_pro;
use crate::AppState;
use crate::deploy::trigger_deployment_with_queue;

pub fn applications_router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_applications).post(create_with_profile))
        .route("/autodeploy-list", get(list_autodeploy_applications))
        .route("/check-all-deploy", post(check_all_applications_deploy))
        .route("/:app_id", get(get_application).put(update_application).delete(delete_application))
        .route("/:app_id/refresh-status", post(refresh_application_status))
        .route("/:app_id/quick-autodeploy", post(quick_update_autodeploy))
        .route("/:app_id/stop", post(stop_application))
        .route("/:app_id/restart", post(restart_application))
        .route("/:app_id/check-deploy", post(check_application_deploy))
}

pub async fn fetch_applications_where(db: &SqlitePool, where_order_sql: &str) -> Result<Vec<Application>, sqlx::Error> {
    let query = format!(
        "SELECT {} FROM applications {}",
        crate::models::APPLICATION_SELECT_COLUMNS,
        where_order_sql
    );
    match sqlx::query_as::<_, Application>(&query).fetch_all(db).await {
        Ok(list) => Ok(list),
        Err(e) if e.to_string().contains("no such column: runtime_") => {
            let legacy_query = format!(
                "SELECT {} FROM applications {}",
                crate::models::APPLICATION_SELECT_COLUMNS_BASE,
                where_order_sql
            );
            sqlx::query_as::<_, Application>(&legacy_query).fetch_all(db).await
        }
        Err(e) => Err(e),
    }
}

pub async fn fetch_application_by_id(db: &SqlitePool, app_id: &str) -> Result<Option<Application>, sqlx::Error> {
    let query = format!(
        "SELECT {} FROM applications WHERE id = ?",
        crate::models::APPLICATION_SELECT_COLUMNS
    );
    match sqlx::query_as::<_, Application>(&query)
        .bind(app_id)
        .fetch_optional(db)
        .await
    {
        Ok(app) => Ok(app),
        Err(e) if e.to_string().contains("no such column: runtime_") => {
            let legacy_query = format!(
                "SELECT {} FROM applications WHERE id = ?",
                crate::models::APPLICATION_SELECT_COLUMNS_BASE
            );
            sqlx::query_as::<_, Application>(&legacy_query)
                .bind(app_id)
                .fetch_optional(db)
                .await
        }
        Err(e) => Err(e),
    }
}

pub async fn list_applications(State(state): State<AppState>) -> Result<Json<Vec<Application>>, (StatusCode, String)> {
    let apps = fetch_applications_where(
        &state.db,
        "WHERE name NOT LIKE 'cf-tunnel-%' AND name NOT LIKE 'masterdeploy-%' AND TRIM(name) != '' ORDER BY created_at DESC",
    )
    .await
    .map_err(|e| {
        eprintln!("[ERROR] Failed to fetch applications from DB: {}", e);
        (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    })?;
    Ok(Json(apps))
}

pub async fn list_autodeploy_applications(State(state): State<AppState>) -> Result<Json<Vec<Application>>, (StatusCode, String)> {
    let apps = fetch_applications_where(
        &state.db,
        "WHERE name NOT LIKE 'cf-tunnel-%' AND TRIM(name) != '' ORDER BY auto_deploy_enabled DESC, created_at DESC",
    )
    .await
    .map_err(|e| {
        eprintln!("[ERROR] Failed to fetch autodeploy applications from DB: {}", e);
        (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    })?;

    Ok(Json(apps))
}

#[derive(serde::Deserialize)]
struct ProfileRequest {
    github_profile: Option<String>,
    #[serde(flatten)]
    input: CreateApplicationInput,
}

async fn create_with_profile(State(state): State<AppState>, Json(req): Json<ProfileRequest>) -> Result<(StatusCode, Json<Application>), (StatusCode, String)> {
    create_inner(state, req.input, req.github_profile.filter(|p| p != "default")).await
}

pub async fn create_application(State(state): State<AppState>, Json(input): Json<CreateApplicationInput>) -> Result<(StatusCode, Json<Application>), (StatusCode, String)> {
    create_inner(state, input, None).await
}

async fn create_inner(state: AppState, input: CreateApplicationInput, profile: Option<String>) -> Result<(StatusCode, Json<Application>), (StatusCode, String)> {
    if let Err(err) = crate::utils::validate_application_fields(
        &input.name,
        &input.repo_url,
        &input.branch,
        input.deploy_type.as_deref(),
        input.registry_image.as_deref(),
        input.dockerfile_path.as_deref(),
        input.target.as_deref(),
        input.work_dir.as_deref(),
        input.build_command.as_deref(),
        input.run_command.as_deref(),
        input.entrypoint.as_deref(),
        input.command.as_deref(),
        input.memory_limit.as_deref(),
        input.cpu_limit,
        input.env_vars.as_deref(),
    ) {
        return Err((StatusCode::BAD_REQUEST, format!("Yolverilməz tətbiq parametri: {}", err)));
    }
    let id = Uuid::new_v4().to_string();
    let bp_type = input.build_pack_type.clone().unwrap_or_else(|| "dockerfile".to_string());
    let dep_type = input.deploy_type.clone().unwrap_or_else(|| "git".to_string());
    let auto_enabled = input.auto_deploy_enabled.unwrap_or(0);
    let auto_interval = input.auto_deploy_interval.unwrap_or(15);
    let auto_timeout = input.auto_deploy_timeout.unwrap_or(10);
    
    let mut tx = state.db.begin().await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR,e.to_string()))?;
    if let Some(id) = &profile {
        if sqlx::query_scalar::<_,i64>("SELECT count(*) FROM github_profiles WHERE id=?").bind(id).fetch_one(&mut *tx).await.unwrap_or(0) != 1 {
            return Err((StatusCode::BAD_REQUEST,"GitHub profili tapılmadı".into()));
        }
    }
    sqlx::query(
        "INSERT INTO applications (
            id, name, repo_url, branch, port, server_id, status, env_vars,
            build_pack_type, build_command, run_command, dockerfile_path,
            entrypoint, command, target, work_dir, privileged, memory_limit, cpu_limit,
            deploy_type, registry_image,
            auto_deploy_enabled, auto_deploy_interval, auto_deploy_timeout, github_profile
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
    )
    .bind(&id)
    .bind(&input.name)
    .bind(&input.repo_url)
    .bind(&input.branch)
    .bind(input.port)
    .bind(&input.server_id)
    .bind("stopped")
    .bind(&input.env_vars)
    .bind(&bp_type)
    .bind(&input.build_command)
    .bind(&input.run_command)
    .bind(&input.dockerfile_path)
    .bind(&input.entrypoint)
    .bind(&input.command)
    .bind(&input.target)
    .bind(&input.work_dir)
    .bind(input.privileged.unwrap_or(0))
    .bind(&input.memory_limit)
    .bind(input.cpu_limit)
    .bind(&dep_type)
    .bind(&input.registry_image)
    .bind(auto_enabled)
    .bind(auto_interval)
    .bind(auto_timeout)
    .bind(profile)
    .execute(&mut *tx)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    
    tx.commit().await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR,e.to_string()))?;
    let app = Application {
        id: id.clone(),
        name: input.name.clone(),
        repo_url: input.repo_url,
        branch: input.branch,
        port: input.port,
        server_id: input.server_id,
        status: "stopped".to_string(),
        env_vars: input.env_vars,
        build_pack_type: Some(bp_type),
        build_command: input.build_command,
        run_command: input.run_command,
        dockerfile_path: input.dockerfile_path,
        entrypoint: input.entrypoint,
        command: input.command,
        target: input.target,
        work_dir: input.work_dir,
        privileged: Some(input.privileged.unwrap_or(0)),
        memory_limit: input.memory_limit,
        cpu_limit: input.cpu_limit,
        last_commit_hash: None,
        tunnel_id: None,
        cloudflare_url: None,
        backup_cloudflare_url: None,
        backup_tunnel_id: None,
        cf_worker_url: None,
        deploy_type: Some(dep_type),
        registry_image: input.registry_image,
        auto_deploy_enabled: Some(auto_enabled),
        auto_deploy_interval: Some(auto_interval),
        auto_deploy_timeout: Some(auto_timeout),
        last_auto_deploy_check: None,
        current_deployment_id: None,
        deploy_generation: Some(0),
        runtime_status: None,
        runtime_checked_at: None,
        runtime_error: None,
        runtime_latency_ms: None,
        runtime_freshness: Some("unknown".to_string()),
        status_checking: Some(false),
        probe_backoff_until: None,
        consecutive_probe_failures: Some(0),
        probe_deferred: Some(false),
        probe_defer_reason: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    add_activity_log_pro(&state.db, &format!("Yeni tətbiq əlavə edildi: '{}' (Port: {})", app.name, app.port), "success", Some("System"), Some("admin"), Some(&app.id), None).await;
    
    Ok((StatusCode::CREATED, Json(app)))
}

pub async fn get_application(State(state): State<AppState>, AxumPath(app_id): AxumPath<String>) -> Result<Json<Application>, (StatusCode, String)> {
    let mut app = fetch_application_by_id(&state.db, &app_id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Application not found".to_string()))?;

    // Detal sorğusu uzaq SSH gözləməsindən ayrılır: DB məlumatı dərhal qaytarılır,
    // köhnəlmiş/naməlum runtime vəziyyəti isə arxa planda coalesced + bounded probe ilə yoxlanır.
    state
        .status_probe
        .evaluate_and_maybe_trigger(&state.db, &state.executor, &mut app)
        .await;

    Ok(Json(app))
}

pub async fn refresh_application_status(
    State(state): State<AppState>,
    AxumPath(app_id): AxumPath<String>,
) -> Result<Json<Application>, (StatusCode, String)> {
    let app = state
        .status_probe
        .refresh_status_now(&state.db, &state.executor, &app_id)
        .await?;
    Ok(Json(app))
}

pub async fn update_application(
    State(state): State<AppState>,
    AxumPath(app_id): AxumPath<String>,
    Json(input): Json<UpdateApplicationInput>,
) -> Result<Json<bool>, (StatusCode, String)> {
    if let Err(err) = crate::utils::validate_application_fields(
        "valid_placeholder",
        input.repo_url.as_deref().unwrap_or(""),
        input.branch.as_deref().unwrap_or(""),
        input.deploy_type.as_deref(),
        input.registry_image.as_deref(),
        input.dockerfile_path.as_deref(),
        input.target.as_deref(),
        input.work_dir.as_deref(),
        input.build_command.as_deref(),
        input.run_command.as_deref(),
        input.entrypoint.as_deref(),
        input.command.as_deref(),
        input.memory_limit.as_deref(),
        input.cpu_limit,
        input.env_vars.as_deref(),
    ) {
        return Err((StatusCode::BAD_REQUEST, format!("Yolverilməz tətbiq parametri: {}", err)));
    }
    sqlx::query(
        "UPDATE applications SET 
            repo_url = ?, branch = ?, port = ?, env_vars = ?, build_pack_type = ?, 
            build_command = ?, run_command = ?, dockerfile_path = ?, entrypoint = ?, 
            command = ?, target = ?, work_dir = ?, privileged = ?, memory_limit = ?, cpu_limit = ?,
            deploy_type = ?, registry_image = ?,
            auto_deploy_enabled = ?,
            auto_deploy_interval = ?,
            auto_deploy_timeout = ?,
            updated_at = CURRENT_TIMESTAMP
        WHERE id = ?"
    )
    .bind(&input.repo_url)
    .bind(&input.branch)
    .bind(input.port)
    .bind(&input.env_vars)
    .bind(&input.build_pack_type)
    .bind(&input.build_command)
    .bind(&input.run_command)
    .bind(&input.dockerfile_path)
    .bind(&input.entrypoint)
    .bind(&input.command)
    .bind(&input.target)
    .bind(&input.work_dir)
    .bind(input.privileged)
    .bind(&input.memory_limit)
    .bind(input.cpu_limit)
    .bind(&input.deploy_type)
    .bind(&input.registry_image)
    .bind(input.auto_deploy_enabled.unwrap_or(0))
    .bind(input.auto_deploy_interval.unwrap_or(15))
    .bind(input.auto_deploy_timeout.unwrap_or(10))
    .bind(&app_id)
    .execute(&state.db)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    add_activity_log_pro(&state.db, "Tətbiq sazlamaları yeniləndi.", "info", Some("System"), Some("admin"), Some(&app_id), None).await;

    Ok(Json(true))
}

pub async fn quick_update_autodeploy(
    State(state): State<AppState>,
    AxumPath(app_id): AxumPath<String>,
    Json(input): Json<QuickAutoDeployInput>,
) -> Result<Json<bool>, (StatusCode, String)> {

    if app_id == "sys-autoclean" {
        if let Some(enabled) = input.auto_deploy_enabled {
            let _ = sqlx::query("INSERT INTO settings (key, value) VALUES ('bg_autoclean_enabled', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
                .bind(if enabled == 1 { "1" } else { "0" })
                .execute(&state.db).await;
        }
        return Ok(Json(true));
    }

    let mut query = String::from("UPDATE applications SET updated_at = CURRENT_TIMESTAMP");
    if let Some(enabled) = input.auto_deploy_enabled {
        query.push_str(&format!(", auto_deploy_enabled = {}", enabled));
    }
    if let Some(interval) = input.auto_deploy_interval {
        query.push_str(&format!(", auto_deploy_interval = {}", interval.max(1)));
    }
    if let Some(timeout) = input.auto_deploy_timeout {
        query.push_str(&format!(", auto_deploy_timeout = {}", timeout.max(3).min(60)));
    }
    query.push_str(" WHERE id = ?");

    sqlx::query(&query)
        .bind(&app_id)
        .execute(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(true))
}

pub async fn check_application_deploy(
    State(state): State<AppState>,
    AxumPath(app_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {

    if app_id == "sys-autoclean" {
        return crate::system::trigger_clean_now(State(state)).await;
    }

    let app = fetch_application_by_id(&state.db, &app_id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Application not found".to_string()))?;

    let _ = sqlx::query("UPDATE applications SET last_auto_deploy_check = CURRENT_TIMESTAMP WHERE id = ?")
        .bind(&app_id)
        .execute(&state.db)
        .await;

    let timeout_secs = app.auto_deploy_timeout.unwrap_or(10).max(3).min(60) as u64;
    let deploy_type = app.deploy_type.clone().unwrap_or_else(|| "git".to_string());

    if deploy_type == "image" {
        let reg_image = app.registry_image.clone().unwrap_or_default();
        if reg_image.trim().is_empty() {
            add_activity_log_pro(&state.db, &format!("'{}' üçün registry imic ünvanı təyin edilməyib.", app.name), "warning", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
            return Ok(Json(serde_json::json!({
                "status": "error",
                "message": "Registry imic ünvanı boşdur!"
            })));
        }
        if let Err(err) = crate::utils::validate_registry_image(&reg_image) {
            return Err((StatusCode::BAD_REQUEST, format!("Etibarsız registry imic ünvanı: {}", err)));
        }

        if !reg_image.contains('/') {
            add_activity_log_pro(&state.db, &format!("'{}' üçün təyin edilmiş imic ({}) lokal servisdir, registry yoxlanışı keçildi.", app.name, reg_image), "info", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
            return Ok(Json(serde_json::json!({
                "status": "up_to_date",
                "message": format!("'{}' lokal imicdir ({}), registry yoxlanışına ehtiyac yoxdur.", app.name, reg_image)
            })));
        }

        add_activity_log_pro(&state.db, &format!("'{}' layihəsi üçün registry imici dərhal yoxlanılır (İmic: {}, Timeout: {}s)...", app.name, reg_image, timeout_secs), "info", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;

        let inspect_output = tokio::time::timeout(
            tokio::time::Duration::from_secs(timeout_secs),
            tokio::process::Command::new("docker")
                .args(["manifest", "inspect", &reg_image])
                .output()
        ).await;

        match inspect_output {
            Ok(Ok(out)) if out.status.success() => {
                let inspect_json = String::from_utf8_lossy(&out.stdout);
                let mut remote_digest = String::new();
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&inspect_json) {
                    if let Some(digest) = parsed.pointer("/config/digest").and_then(|v| v.as_str()) {
                        remote_digest = digest.to_string();
                    } else if let Some(manifests) = parsed.pointer("/manifests").and_then(|v| v.as_array()) {
                        if let Some(first) = manifests.first() {
                            if let Some(digest) = first.pointer("/digest").and_then(|v| v.as_str()) {
                                remote_digest = digest.to_string();
                            }
                        }
                    }
                }

                if !remote_digest.is_empty() {
                    match app.last_commit_hash {
                        None => {
                            let _ = sqlx::query("UPDATE applications SET last_commit_hash = ? WHERE id = ?")
                                .bind(&remote_digest)
                                .bind(&app.id)
                                .execute(&state.db)
                                .await;
                            add_activity_log_pro(&state.db, &format!("'{}' layihəsinin ilkin imic imzası qeyd edildi: {}", app.name, remote_digest), "info", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                            Ok(Json(serde_json::json!({
                                "status": "up_to_date",
                                "message": format!("İlkin imic imzası qeyd edildi: {}", remote_digest)
                            })))
                        }
                        Some(ref local_digest) if local_digest != &remote_digest => {
                            trigger_deployment_with_queue(state.db.clone(), state.executor.clone(), state.deploy_queue.clone(), app.id.clone(), false)
                                .await
                                .map_err(|e| e.into_http())?;
                            let _ = sqlx::query("UPDATE applications SET last_commit_hash = ? WHERE id = ?")
                                .bind(&remote_digest)
                                .bind(&app.id)
                                .execute(&state.db)
                                .await;
                            add_activity_log_pro(&state.db, &format!("'{}' layihəsi üçün yeni registry imici tapıldı ({} -> {}). Avtomatik yenilənmə başladılır...", app.name, local_digest, remote_digest), "success", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                            Ok(Json(serde_json::json!({
                                "status": "new_version",
                                "message": format!("Yeni imic aşkarlandı ({} -> {}). Yenilənmə başladıldı!", local_digest, remote_digest)
                            })))
                        }
                        _ => {
                            add_activity_log_pro(&state.db, &format!("'{}' yoxlanıldı. Yenilik yoxdur (İmic: {}).", app.name, remote_digest), "info", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                            Ok(Json(serde_json::json!({
                                "status": "up_to_date",
                                "message": "Layihə ən son versiyadadır. Yenilik yoxdur."
                            })))
                        }
                    }
                } else {
                    add_activity_log_pro(&state.db, &format!("'{}' üçün imic manifestindən digest oxuna bilmədi.", app.name), "error", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                    Ok(Json(serde_json::json!({
                        "status": "error",
                        "message": "İmic manifestindən digest oxuna bilmədi."
                    })))
                }
            }
            Ok(Ok(out)) => {
                let err_str = String::from_utf8_lossy(&out.stderr);
                add_activity_log_pro(&state.db, &format!("'{}' üçün manifest yoxlanışı xəta verdi: {}", app.name, err_str.trim()), "error", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                Ok(Json(serde_json::json!({
                    "status": "error",
                    "message": format!("Manifest yoxlanışı xəta verdi: {}", err_str.trim())
                })))
            }
            Ok(Err(e)) => {
                add_activity_log_pro(&state.db, &format!("'{}' üçün yoxlanış əmri icra edilə bilmədi: {}", app.name, e), "error", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                Ok(Json(serde_json::json!({
                    "status": "error",
                    "message": format!("Docker əmri icra edilə bilmədi: {}", e)
                })))
            }
            Err(_) => {
                add_activity_log_pro(&state.db, &format!("'{}' üçün manifest yoxlanışı vaxt aşımına uğradı ({}s limit).", app.name, timeout_secs), "error", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                Ok(Json(serde_json::json!({
                    "status": "timeout",
                    "message": format!("Yoxlanış vaxt aşımına uğradı ({}s limit).", timeout_secs)
                })))
            }
        }
    } else {
        if app.repo_url.is_empty() || app.repo_url.starts_with("DOCKER_IMAGE:") {
            return Ok(Json(serde_json::json!({
                "status": "error",
                "message": "Git repo linki təyin edilməyib!"
            })));
        }

        add_activity_log_pro(&state.db, &format!("'{}' layihəsi üçün dərhal Git commit yoxlanılır (Budaq: {}, Timeout: {}s)...", app.name, app.branch, timeout_secs), "info", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;

        let gh_token = crate::github::for_app(&state.db, &app.id).await;
            let token_str = gh_token.as_deref();
        let final_repo_url = crate::utils::format_github_repo_url(&app.repo_url, token_str);

        let mut _git_key_guard: Option<crate::ssh::TempKeyGuard> = None;
        let mut cmd = tokio::process::Command::new("git");
        cmd.kill_on_drop(true);
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        cmd.env("GCM_INTERACTIVE", "never");
        cmd.env("GIT_ASKPASS", "");
        cmd.env("SSH_ASKPASS", "");
        cmd.env("SSH_ASKPASS_REQUIRE", "never");
        if final_repo_url.starts_with("git@") || final_repo_url.starts_with("ssh://") {
            if let Some((guard, ssh_cmd)) = crate::ssh::prepare_git_ssh_env(&state.db, &app.server_id, "git_check").await {
                cmd.env("GIT_SSH_COMMAND", ssh_cmd);
                _git_key_guard = Some(guard);
            }
        }
        cmd.args(["ls-remote", &final_repo_url, &app.branch])
           .stdout(std::process::Stdio::piped())
           .stderr(std::process::Stdio::piped());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                add_activity_log_pro(&state.db, &format!("'{}' üçün Git əmri başladıla bilmədi: {}", app.name, e), "error", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                return Ok(Json(serde_json::json!({
                    "status": "error",
                    "message": format!("Git əmri başladıla bilmədi: {}", e)
                })));
            }
        };

        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();

        let wait_fut = async {
            use tokio::io::AsyncReadExt;
            let status = child.wait().await;
            let mut out_buf = Vec::new();
            let mut err_buf = Vec::new();
            let _ = stdout.read_to_end(&mut out_buf).await;
            let _ = stderr.read_to_end(&mut err_buf).await;
            (status, out_buf, err_buf)
        };

        let timeout_res = tokio::time::timeout(tokio::time::Duration::from_secs(timeout_secs), wait_fut).await;

        let final_res = match timeout_res {
            Ok((Ok(status), out_bytes, err_bytes)) => {
                if status.success() {
                    let result_str = String::from_utf8_lossy(&out_bytes);
                    if let Some(remote_sha) = result_str.split_whitespace().next() {
                        let remote_sha = remote_sha.to_string();
                        match app.last_commit_hash {
                            None => {
                                let _ = sqlx::query("UPDATE applications SET last_commit_hash = ? WHERE id = ?")
                                    .bind(&remote_sha)
                                    .bind(&app.id)
                                    .execute(&state.db)
                                    .await;
                                add_activity_log_pro(&state.db, &format!("'{}' layihəsinin ilkin Git commit imzası qeyd edildi: {}", app.name, remote_sha), "info", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                                Ok(Json(serde_json::json!({
                                    "status": "up_to_date",
                                    "message": format!("İlkin commit qeyd edildi: {}", remote_sha)
                                })))
                            }
                            Some(ref local_sha) if local_sha != &remote_sha => {
                                trigger_deployment_with_queue(state.db.clone(), state.executor.clone(), state.deploy_queue.clone(), app.id.clone(), false)
                                    .await
                                    .map_err(|e| e.into_http())?;
                                let _ = sqlx::query("UPDATE applications SET last_commit_hash = ? WHERE id = ?")
                                    .bind(&remote_sha)
                                    .bind(&app.id)
                                    .execute(&state.db)
                                    .await;
                                add_activity_log_pro(&state.db, &format!("'{}' layihəsi üçün yeni commit tapıldı ({} -> {}). Avtomatik yenilənmə başladılır...", app.name, local_sha, remote_sha), "success", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                                Ok(Json(serde_json::json!({
                                    "status": "new_version",
                                    "message": format!("Yeni commit aşkarlandı ({} -> {}). Yayım başladıldı!", local_sha, remote_sha)
                                })))
                            }
                            _ => {
                                add_activity_log_pro(&state.db, &format!("'{}' yoxlanıldı. Yenilik yoxdur (Commit: {}).", app.name, remote_sha), "info", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                                Ok(Json(serde_json::json!({
                                    "status": "up_to_date",
                                    "message": "Layihə ən son commit-dədir. Yenilik yoxdur."
                                })))
                            }
                        }
                    } else {
                        add_activity_log_pro(&state.db, &format!("'{}' üçün Git çıxışından commit oxuna bilmədi.", app.name), "error", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                        Ok(Json(serde_json::json!({
                            "status": "error",
                            "message": "Git çıxışından commit oxuna bilmədi."
                        })))
                    }
                } else {
                    let err_str = crate::utils::mask_git_credentials(&String::from_utf8_lossy(&err_bytes));
                    add_activity_log_pro(&state.db, &format!("'{}' üçün git ls-remote uğursuz oldu: {}", app.name, err_str.trim()), "error", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                    Ok(Json(serde_json::json!({
                        "status": "error",
                        "message": format!("Git xətası: {}", err_str.trim())
                    })))
                }
            }
            Ok((Err(e), _, _)) => {
                add_activity_log_pro(&state.db, &format!("'{}' üçün Git yoxlanışı uğursuz oldu: {}", app.name, e), "error", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                Ok(Json(serde_json::json!({
                    "status": "error",
                    "message": format!("Git proses xətası: {}", e)
                })))
            }
            Err(_) => {
                crate::executor::terminate_process_tree(&mut child).await;
                add_activity_log_pro(&state.db, &format!("'{}' üçün Git sorğusu vaxt aşımına uğradı ({}s limit). Proses məcburi dayandırıldı.", app.name, timeout_secs), "error", Some("Auto-Deploy"), Some("manual"), Some(&app.id), None).await;
                Ok(Json(serde_json::json!({
                    "status": "timeout",
                    "message": format!("Git sorğusu vaxt aşımına uğradı ({}s limit).", timeout_secs)
                })))
            }
        };

        final_res
    }
}

pub async fn check_all_applications_deploy(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let apps = match fetch_applications_where(
        &state.db,
        "WHERE auto_deploy_enabled = 1 AND name NOT LIKE 'cf-tunnel-%' AND TRIM(name) != ''",
    )
    .await {
        Ok(a) => a,
        Err(e) => return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    };

    let total = apps.len();
    for app in apps {
        let state_clone = state.clone();
        tokio::spawn(async move {
            let _ = check_application_deploy(State(state_clone), AxumPath(app.id)).await;
        });
    }

    Ok(Json(serde_json::json!({
        "status": "success",
        "message": format!("{} ədəd aktiv layihə üçün yoxlanış başladıldı.", total),
        "total": total
    })))
}

pub async fn delete_application(State(state): State<AppState>, AxumPath(app_id): AxumPath<String>) -> Result<Json<bool>, (StatusCode, String)> {
    let mut tx = crate::db::ImmediateTx::begin(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let app = sqlx::query_as::<_, Application>("SELECT * FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Application not found".to_string()))?;

    let app_name_clean = app.name.trim().to_string();
    if !app_name_clean.is_empty() {
        crate::utils::validate_docker_name(&app_name_clean)
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("Təhlükəli tətbiq adı ilə əməliyyat rədd edildi: {}", e)))?;
    }

    let _ = sqlx::query("DELETE FROM deployments WHERE application_id = ?")
        .bind(&app_id)
        .execute(tx.conn())
        .await;

    sqlx::query("DELETE FROM applications WHERE id = ?")
        .bind(&app_id)
        .execute(tx.conn())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let server_opt = if !app_name_clean.is_empty()
        && app.server_id != "local-server-id"
        && app.server_id != "local"
        && !app.server_id.is_empty()
    {
        sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
            .bind(&app.server_id)
            .fetch_optional(tx.conn())
            .await
            .ok()
            .flatten()
    } else {
        None
    };

    tx.commit().await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    state.status_probe.remove_app(&app_id).await;
    let cancelled_dep_ids = state.deploy_queue.cancel_app(&app_id).await;
    for cid in cancelled_dep_ids {
        let _ = state.executor.signal_cancellation(&cid).await;
    }

    if !app_name_clean.is_empty() {
        if app.server_id == "local-server-id" || app.server_id == "local" || app.server_id.is_empty() {
            let container_name = app_name_clean.clone();
            tokio::spawn(async move {
                let _ = tokio::process::Command::new("docker")
                    .args(&["rm", "-f", &container_name])
                    .output()
                    .await;
            });
        } else if let Some(server) = server_opt {
            let cleanup_cmd = format!("sudo docker rm -f {} || true", crate::utils::shell_escape(&app_name_clean));
            let db_clone = state.db.clone();
            let exec_clone = state.executor.clone();
            tokio::spawn(async move {
                let _ = run_ssh_command_with_executor(&db_clone, &exec_clone, &server, &cleanup_cmd).await;
            });
        }
    }

    let display_name = if app.name.trim().is_empty() { "Adsız Layihə" } else { &app.name };
    add_activity_log_pro(&state.db, &format!("Tətbiq silindi: '{}'", display_name), "warning", Some("System"), Some("admin"), Some(&app_id), None).await;

    Ok(Json(true))
}

pub async fn stop_application(
    State(state): State<AppState>,
    AxumPath(app_id): AxumPath<String>,
) -> Result<Json<bool>, (StatusCode, String)> {
    let app = sqlx::query_as::<_, Application>("SELECT * FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Application not found".to_string()))?;

    crate::utils::validate_docker_name(&app.name)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Təhlükəli tətbiq adı ilə əməliyyat rədd edildi: {}", e)))?;

    let is_local = app.server_id == "local-server-id" || app.server_id == "local" || app.server_id.is_empty();
    let res = if is_local {
        let app_name = app.name.clone();
        tokio::process::Command::new("docker")
            .args(&["stop", &app_name])
            .output()
            .await
            .map(|out| out.status.success())
            .map_err(|e| e.to_string())
    } else {
        let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
            .bind(&app.server_id)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or((StatusCode::NOT_FOUND, "Server not found".to_string()))?;

        let cmd = format!("sudo docker stop {}", crate::utils::shell_escape(&app.name));
        run_ssh_command_with_executor(&state.db, &state.executor, &server, &cmd).await.map(|_| true)
    };

    let _ = sqlx::query("UPDATE applications SET status = 'stopped' WHERE id = ?")
        .bind(&app_id)
        .execute(&state.db)
        .await;

    match res {
        Ok(_) => {
            add_activity_log_pro(&state.db, &format!("Tətbiq dayandırıldı: '{}'", app.name), "warning", Some("Apps"), Some("admin"), Some(&app_id), None).await;
            Ok(Json(true))
        },
        Err(err) => {
            add_activity_log_pro(&state.db, &format!("Tətbiq dayandırılarkən xəta: '{}' ({})", app.name, err), "error", Some("Apps"), Some("admin"), Some(&app_id), None).await;
            Err((StatusCode::BAD_REQUEST, format!("Dayandırma xətası: {}", err)))
        },
    }
}

pub async fn restart_application(
    State(state): State<AppState>,
    AxumPath(app_id): AxumPath<String>,
) -> Result<Json<bool>, (StatusCode, String)> {
    let app = sqlx::query_as::<_, Application>("SELECT * FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Application not found".to_string()))?;

    crate::utils::validate_docker_name(&app.name)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Təhlükəli tətbiq adı ilə əməliyyat rədd edildi: {}", e)))?;

    let is_local = app.server_id == "local-server-id" || app.server_id == "local" || app.server_id.is_empty();
    let res = if is_local {
        let app_name = app.name.clone();
        tokio::process::Command::new("docker")
            .args(&["restart", &app_name])
            .output()
            .await
            .map(|out| out.status.success())
            .map_err(|e| e.to_string())
    } else {
        let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
            .bind(&app.server_id)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or((StatusCode::NOT_FOUND, "Server not found".to_string()))?;

        let cmd = format!("sudo docker restart {}", crate::utils::shell_escape(&app.name));
        run_ssh_command_with_executor(&state.db, &state.executor, &server, &cmd).await.map(|_| true)
    };

    let new_status = if res.is_ok() { "running" } else { "stopped" };
    if res.is_ok() {
        let _ = sqlx::query("UPDATE applications SET status = 'running', runtime_status = 'running', runtime_checked_at = CURRENT_TIMESTAMP, runtime_error = NULL WHERE id = ?")
            .bind(&app_id)
            .execute(&state.db)
            .await;
    } else {
        let _ = sqlx::query("UPDATE applications SET status = ? WHERE id = ?")
            .bind(new_status)
            .bind(&app_id)
            .execute(&state.db)
            .await;
    }

    match res {
        Ok(_) => {
            add_activity_log_pro(&state.db, &format!("Tətbiq yenidən başladıldı: '{}'", app.name), "success", Some("Apps"), Some("admin"), Some(&app_id), None).await;
            Ok(Json(true))
        },
        Err(err) => {
            add_activity_log_pro(&state.db, &format!("Tətbiq restart xətası: '{}' ({})", app.name, err), "error", Some("Apps"), Some("admin"), Some(&app_id), None).await;
            Err((StatusCode::BAD_REQUEST, format!("Restart xətası: {}", err)))
        },
    }
}

pub async fn get_runtime_logs(
    State(state): State<AppState>,
    AxumPath(app_id): AxumPath<String>,
) -> Result<Json<String>, (StatusCode, String)> {
    let app = sqlx::query_as::<_, Application>("SELECT * FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Application not found".to_string()))?;

    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&app.server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Server not found".to_string()))?;

    crate::utils::validate_docker_name(&app.name)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Etibarsız tətbiq adı: {}", e)))?;

    let cmd = format!("sudo docker logs --tail 200 {}", crate::utils::shell_escape(&app.name));
    let output = match crate::ssh::execute_server_command(
        &state.db,
        &state.executor,
        &server,
        &cmd,
        std::time::Duration::from_secs(15),
    )
    .await
    {
        Ok((_code, mut logs, stderr)) => {
            if !stderr.is_empty() {
                if !logs.is_empty() {
                    logs.push('\n');
                }
                logs.push_str(&stderr);
            }
            logs
        }
        Err(e) => format!("SSH Error: {}", e),
    };

    Ok(Json(output))
}

pub async fn run_ssh_command(db: &SqlitePool, server: &Server, cmd: &str) -> Result<String, String> {
    let executor: std::sync::Arc<dyn crate::executor::CommandExecutor> =
        std::sync::Arc::new(crate::executor::RealCommandExecutor::new());
    run_ssh_command_with_executor(db, &executor, server, cmd).await
}

pub async fn run_ssh_command_with_executor(
    db: &SqlitePool,
    executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
    server: &Server,
    cmd: &str,
) -> Result<String, String> {
    match crate::ssh::execute_server_command(db, executor, server, cmd, std::time::Duration::from_secs(15)).await {
        Ok((0, stdout, _stderr)) => Ok(stdout),
        Ok((_code, _stdout, stderr)) => Err(format!("Command failed: {}", stderr)),
        Err(e) => Err(e),
    }
}

pub async fn run_ssh_command_impl(db: &SqlitePool, server: &Server, cmd: &str) -> Result<String, String> {
    run_ssh_command(db, server, cmd).await
}
