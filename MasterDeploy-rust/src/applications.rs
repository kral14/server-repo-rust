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
        .route("/analyze", post(analyze_application_plan))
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
        Err(e) if e.to_string().contains("no such column:") => {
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
        Err(e) if e.to_string().contains("no such column:") => {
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

fn parse_github_owner_repo(url: &str) -> Option<(String, String)> {
    let s = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let rest = s
        .strip_prefix("https://github.com/")
        .or_else(|| s.strip_prefix("http://github.com/"))
        .or_else(|| s.strip_prefix("git@github.com:"))?;
    let rest = if let Some(idx) = rest.find("@github.com/") {
        &rest[idx + "@github.com/".len()..]
    } else {
        rest
    };
    let mut parts = rest.split('/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim();
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    if !owner.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || !repo.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

struct TempDirGuard(std::path::PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn analyze_application_plan(
    State(state): State<AppState>,
    Json(req): Json<crate::build_plan::PlanRequest>,
) -> Result<Json<crate::build_plan::BuildPlan>, (StatusCode, String)> {
    let deploy_type = req
        .deploy_type
        .as_deref()
        .unwrap_or("git")
        .trim()
        .to_ascii_lowercase();
    if deploy_type == "image" {
        let plan = crate::build_plan::analyze_local_repo(std::path::Path::new("."), &req)
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        return Ok(Json(plan));
    }
    let service_kind = crate::build_plan::ServiceKind::parse(req.service_kind.as_deref())
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let health_path = crate::build_plan::validate_health_path(req.health_path.as_deref().unwrap_or("/"))
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let health_expected = crate::build_plan::validate_expected_status(
        req.health_expected_status.as_deref().unwrap_or("2xx"),
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let ctx = crate::build_plan::validate_relative_repo_path(
        req.build_context.as_deref().unwrap_or("."),
        "build_context",
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let df = req
        .dockerfile_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| crate::build_plan::validate_relative_repo_path(s, "dockerfile_path"))
        .transpose()
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let req_mode = crate::build_plan::BuildMode::parse(
        req.build_mode.as_deref().or(req.build_pack_type.as_deref()),
        "git",
    );
    let mut missing = Vec::new();
    let repo_url = req.repo_url.as_deref().unwrap_or("").trim();
    if repo_url.is_empty() {
        missing.push("repo_url".to_string());
    } else if let Err(e) = crate::utils::validate_git_repo_url(repo_url) {
        return Err((StatusCode::BAD_REQUEST, format!("Yolverilməz Git URL: {}", e)));
    }

    // Read-only bounded GitHub inspection (no clone, no writes, no secret leaks)
    if let Some((owner, repo)) = parse_github_owner_repo(repo_url) {
        let branch = req
            .branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("main");
        let token = crate::github::for_profile(&state.db, req.github_profile.as_deref()).await;
        if let Ok(client) = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(6))
            .build()
        {
            // Resolve true COMMIT SHA first (never record tree SHA as commit SHA!)
            let commit_url = format!(
                "https://api.github.com/repos/{}/{}/commits/{}",
                owner, repo, branch
            );
            let mut cmr = client
                .get(&commit_url)
                .header("User-Agent", "MasterDeploy")
                .header("Accept", "application/vnd.github+json");
            if let Some(ref tok) = token {
                cmr = cmr.bearer_auth(tok.trim());
            }
            let (commit_sha_opt, tree_ref) = if let Ok(cresp) = cmr.send().await {
                if cresp.status().is_success() {
                    if let Ok(cv) = cresp.json::<serde_json::Value>().await {
                        let csha = cv["sha"].as_str().map(|s| s.to_string());
                        let tsha = cv["commit"]["tree"]["sha"].as_str().map(|s| s.to_string());
                        (csha, tsha.unwrap_or_else(|| branch.to_string()))
                    } else {
                        (None, branch.to_string())
                    }
                } else {
                    (None, branch.to_string())
                }
            } else {
                (None, branch.to_string())
            };
            let tree_url = format!(
                "https://api.github.com/repos/{}/{}/git/trees/{}?recursive=1",
                owner, repo, tree_ref
            );
            let mut tr = client
                .get(&tree_url)
                .header("User-Agent", "MasterDeploy")
                .header("Accept", "application/vnd.github+json");
            if let Some(ref tok) = token {
                tr = tr.bearer_auth(tok.trim());
            }
            if let Ok(resp) = tr.send().await {
                if resp.status().is_success() {
                    if let Ok(json_val) = resp.json::<serde_json::Value>().await {
                        let sha = commit_sha_opt;
                        let content_ref = sha.as_deref().unwrap_or(branch);
                        if let Some(items) = json_val["tree"].as_array() {
                            let tmp_dir = std::env::temp_dir()
                                .join(format!("md-analyze-{}", Uuid::new_v4()));
                            if std::fs::create_dir_all(&tmp_dir).is_ok() {
                                let _guard = TempDirGuard(tmp_dir.clone());
                                let mut fetched_manifests = 0usize;
                                for item in items.iter().take(400) {
                                    if item["type"].as_str() != Some("blob") {
                                        continue;
                                    }
                                    let Some(p) = item["path"].as_str() else { continue };
                                    if p.split('/').count() > 3 {
                                        continue;
                                    }
                                    if crate::build_plan::validate_relative_repo_path(p, "tree_path").is_err() {
                                        continue;
                                    }
                                    let base = std::path::Path::new(p)
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("");
                                    let is_marker = matches!(
                                        base,
                                        "Dockerfile"
                                            | "compose.yaml"
                                            | "compose.yml"
                                            | "docker-compose.yml"
                                            | "docker-compose.yaml"
                                            | "package.json"
                                            | "package-lock.json"
                                            | "pnpm-lock.yaml"
                                            | "yarn.lock"
                                            | "bun.lock"
                                            | "bun.lockb"
                                            | "requirements.txt"
                                            | "go.mod"
                                            | "Cargo.toml"
                                            | "index.html"
                                            | "main.py"
                                            | "app.py"
                                    ) || base.starts_with("Dockerfile.");
                                    if !is_marker {
                                        continue;
                                    }
                                    let dest = tmp_dir.join(p);
                                    if let Some(parent) = dest.parent() {
                                        let _ = std::fs::create_dir_all(parent);
                                    }
                                    let should_fetch = fetched_manifests < 10
                                        && matches!(
                                            base,
                                            "Dockerfile"
                                                | "compose.yaml"
                                                | "compose.yml"
                                                | "docker-compose.yml"
                                                | "docker-compose.yaml"
                                                | "package.json"
                                                | "Cargo.toml"
                                                | "requirements.txt"
                                        );
                                    let mut wrote = false;
                                    if should_fetch {
                                        fetched_manifests += 1;
                                        let content_url = format!(
                                            "https://api.github.com/repos/{}/{}/contents/{}?ref={}",
                                            owner, repo, p, content_ref
                                        );
                                        let mut cr = client
                                            .get(&content_url)
                                            .header("User-Agent", "MasterDeploy")
                                            .header("Accept", "application/vnd.github.raw+json");
                                        if let Some(ref tok) = token {
                                            cr = cr.bearer_auth(tok.trim());
                                        }
                                        if let Ok(cresp) = cr.send().await {
                                            if cresp.status().is_success() {
                                                if let Ok(bytes) = cresp.bytes().await {
                                                    if bytes.len() <= crate::build_plan::MAX_MANIFEST_BYTES as usize {
                                                        let _ = std::fs::write(&dest, &bytes);
                                                        wrote = true;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if !wrote {
                                        let _ = std::fs::write(&dest, b"");
                                    }
                                }
                                if let Ok(mut plan) = crate::build_plan::analyze_local_repo(&tmp_dir, &req) {
                                    plan.commit_sha = sha;
                                    return Ok(Json(plan));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut warnings = Vec::new();
    let mut reasons = Vec::new();
    warnings.push("Repozitoriyanın fayl ağacı uzaqdan oxuna bilmədi (özəl/qeyri-GitHub və ya limit); dəqiq plan yığım zamanı təsdiqlənəcək.".to_string());
    if req_mode == crate::build_plan::BuildMode::Auto {
        reasons.push("Avtomatik rejim seçildi: yığım zamanı əvvəl Dockerfile, sonra manifestlər yoxlanacaq (təxmin/sleep yoxdur).".to_string());
    } else if req_mode == crate::build_plan::BuildMode::Dockerfile {
        reasons.push(format!(
            "Açıq Dockerfile rejimi: '{}' (kontekst: '{}'). Fayl tapılmasa yığım uğursuz olacaq.",
            df.as_deref().unwrap_or("Dockerfile"),
            ctx
        ));
    } else {
        reasons.push(format!(
            "Açıq Buildpack rejimi (kontekst: '{}'). Repoda kök Dockerfile varsa ziddiyyət bildiriləcək.",
            ctx
        ));
    }
    if req.container_port.is_none() && service_kind == crate::build_plan::ServiceKind::Web {
        warnings.push("Konteyner portu təyin edilməyib — host portu ilə eyni götürüləcək (EXPOSE/PORT fərqlidirsə dəqiqləşdirin).".to_string());
    }
    Ok(Json(crate::build_plan::BuildPlan {
        deploy_type: "git".to_string(),
        requested_mode: req_mode.as_str().to_string(),
        resolved_mode: req_mode.as_str().to_string(),
        project_kind: "unknown".to_string(),
        service_kind: service_kind.as_str().to_string(),
        package_manager: "unknown".to_string(),
        dockerfile_path: df,
        build_context: ctx,
        work_dir: req.work_dir.filter(|s| !s.trim().is_empty()),
        build_command: req.build_command.filter(|s| !s.trim().is_empty()),
        start_command: req.run_command.filter(|s| !s.trim().is_empty()),
        target: req.target.filter(|s| !s.trim().is_empty()),
        host_port: req.host_port,
        container_port: req.container_port.or(req.host_port),
        expose_hint: None,
        port_env_hint: None,
        health_path,
        health_expected_status: health_expected,
        commit_sha: None,
        image_digest: None,
        compose_services: Vec::new(),
        candidates: Vec::new(),
        reasons,
        warnings,
        missing_fields: missing,
        legacy_conflict: false,
        recommended_mode: None,
        recommended_dockerfile: None,
        supports_https_link: service_kind == crate::build_plan::ServiceKind::Web,
    }))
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
    if let Some(cp) = input.container_port {
        if !(1..=65535).contains(&cp) {
            return Err((StatusCode::BAD_REQUEST, "Konteyner portu 1-65535 aralığında olmalıdır.".to_string()));
        }
    }
    let norm_ctx = input
        .build_context
        .as_deref()
        .map(|s| crate::build_plan::validate_relative_repo_path(s, "build_context"))
        .transpose()
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let norm_health = input
        .health_path
        .as_deref()
        .map(crate::build_plan::validate_health_path)
        .transpose()
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let norm_expected = input
        .health_expected_status
        .as_deref()
        .map(crate::build_plan::validate_expected_status)
        .transpose()
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let norm_service = crate::build_plan::ServiceKind::parse(input.service_kind.as_deref())
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?
        .as_str()
        .to_string();

    let id = Uuid::new_v4().to_string();
    let dep_type = input.deploy_type.clone().unwrap_or_else(|| "git".to_string());
    let norm_build_mode = crate::build_plan::BuildMode::parse(
        input.build_mode.as_deref().or(input.build_pack_type.as_deref()),
        &dep_type,
    )
    .as_str()
    .to_string();
    // Preserve explicit legacy choices; new Git apps default to 'auto' instead of diverging UI/API defaults
    let bp_type = input
        .build_pack_type
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if dep_type == "image" {
                "image".to_string()
            } else {
                norm_build_mode.clone()
            }
        });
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
            auto_deploy_enabled, auto_deploy_interval, auto_deploy_timeout, github_profile,
            container_port, build_context, health_path, health_expected_status, service_kind, build_mode, registry_username
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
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
    .bind(input.container_port)
    .bind(&norm_ctx)
    .bind(&norm_health)
    .bind(&norm_expected)
    .bind(&norm_service)
    .bind(&norm_build_mode)
    .bind(&input.registry_username)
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
        container_port: input.container_port,
        build_context: norm_ctx,
        health_path: norm_health,
        health_expected_status: norm_expected,
        service_kind: Some(norm_service),
        build_mode: Some(norm_build_mode),
        registry_username: input.registry_username,
        last_built_sha: None,
        last_built_image_id: None,
        last_deploy_status: None,
        last_deploy_error: None,
        running_version: None,
        app_ready: None,
        last_health_code: None,
        last_health_checked_at: None,
        active_container_name: None,
        active_host_port: None,
        active_container_port: None,
        active_health_path: None,
        active_health_expected: None,
        active_service_kind: None,
        active_image_id: None,
        active_built_sha: None,
        last_deploy_downtime_ms: None,
        deploy_strategy: None,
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
    let mut tx = state.db.begin().await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let existing = sqlx::query_as::<_, Application>(&format!(
        "SELECT {} FROM applications WHERE id = ?",
        crate::models::APPLICATION_SELECT_COLUMNS
    ))
    .bind(&app_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .ok_or((StatusCode::NOT_FOUND, "Application not found".to_string()))?;

    guard_deletion(&existing)?;
    let next_repo_url = match &input.repo_url {
        crate::models::PatchField::Missing => existing.repo_url.clone(),
        crate::models::PatchField::Null => return Err((StatusCode::BAD_REQUEST, "repo_url məcburi sahədir.".to_string())),
        crate::models::PatchField::Value(v) => v.clone(),
    };
    let next_branch = match &input.branch {
        crate::models::PatchField::Missing => existing.branch.clone(),
        crate::models::PatchField::Null => return Err((StatusCode::BAD_REQUEST, "branch məcburi sahədir.".to_string())),
        crate::models::PatchField::Value(v) => v.clone(),
    };
    let next_port = match &input.port {
        crate::models::PatchField::Missing => existing.port,
        crate::models::PatchField::Null => return Err((StatusCode::BAD_REQUEST, "port məcburi sahədir.".to_string())),
        crate::models::PatchField::Value(v) => *v,
    };
    let next_deploy_type = match &input.deploy_type {
        crate::models::PatchField::Missing => existing.deploy_type.clone(),
        crate::models::PatchField::Null => Some("git".to_string()),
        crate::models::PatchField::Value(v) => Some(v.clone()),
    };
    let next_env_vars = input.env_vars.clone().resolve_owned(existing.env_vars.clone());
    let next_build_pack_type = input.build_pack_type.clone().resolve_owned(existing.build_pack_type.clone());
    let next_build_command = input.build_command.clone().resolve_owned(existing.build_command.clone());
    let next_run_command = input.run_command.clone().resolve_owned(existing.run_command.clone());
    let next_dockerfile_path = input.dockerfile_path.clone().resolve_owned(existing.dockerfile_path.clone());
    let next_entrypoint = input.entrypoint.clone().resolve_owned(existing.entrypoint.clone());
    let next_command = input.command.clone().resolve_owned(existing.command.clone());
    let next_target = input.target.clone().resolve_owned(existing.target.clone());
    let next_work_dir = input.work_dir.clone().resolve_owned(existing.work_dir.clone());
    let next_privileged = input.privileged.clone().resolve_owned(existing.privileged);
    let next_memory_limit = input.memory_limit.clone().resolve_owned(existing.memory_limit.clone());
    let next_cpu_limit = input.cpu_limit.clone().resolve_owned(existing.cpu_limit);
    let next_registry_image = input.registry_image.clone().resolve_owned(existing.registry_image.clone());
    let next_auto_enabled = input.auto_deploy_enabled.clone().resolve_owned(existing.auto_deploy_enabled).unwrap_or(0);
    let next_auto_interval = input.auto_deploy_interval.clone().resolve_owned(existing.auto_deploy_interval).unwrap_or(15);
    let next_auto_timeout = input.auto_deploy_timeout.clone().resolve_owned(existing.auto_deploy_timeout).unwrap_or(10);

    if let Err(err) = crate::utils::validate_application_fields(
        "valid_placeholder",
        &next_repo_url,
        &next_branch,
        next_deploy_type.as_deref(),
        next_registry_image.as_deref(),
        next_dockerfile_path.as_deref(),
        next_target.as_deref(),
        next_work_dir.as_deref(),
        next_build_command.as_deref(),
        next_run_command.as_deref(),
        next_entrypoint.as_deref(),
        next_command.as_deref(),
        next_memory_limit.as_deref(),
        next_cpu_limit,
        next_env_vars.as_deref(),
    ) {
        return Err((StatusCode::BAD_REQUEST, format!("Yolverilməz tətbiq parametri: {}", err)));
    }
    let next_container_port = match input.container_port {
        crate::models::PatchField::Missing => existing.container_port,
        crate::models::PatchField::Null => None,
        crate::models::PatchField::Value(cp) => {
            if !(1..=65535).contains(&cp) {
                return Err((StatusCode::BAD_REQUEST, "Konteyner portu 1-65535 aralığında olmalıdır.".to_string()));
            }
            Some(cp)
        }
    };
    let next_build_context = match input.build_context {
        crate::models::PatchField::Missing => existing.build_context.clone(),
        crate::models::PatchField::Null => None,
        crate::models::PatchField::Value(ref s) => Some(
            crate::build_plan::validate_relative_repo_path(s, "build_context")
                .map_err(|e| (StatusCode::BAD_REQUEST, e))?,
        ),
    };
    let next_health_path = match input.health_path {
        crate::models::PatchField::Missing => existing.health_path.clone(),
        crate::models::PatchField::Null => None,
        crate::models::PatchField::Value(ref s) => Some(
            crate::build_plan::validate_health_path(s)
                .map_err(|e| (StatusCode::BAD_REQUEST, e))?,
        ),
    };
    let next_health_expected = match input.health_expected_status {
        crate::models::PatchField::Missing => existing.health_expected_status.clone(),
        crate::models::PatchField::Null => None,
        crate::models::PatchField::Value(ref s) => Some(
            crate::build_plan::validate_expected_status(s)
                .map_err(|e| (StatusCode::BAD_REQUEST, e))?,
        ),
    };
    let next_service_kind = match input.service_kind {
        crate::models::PatchField::Missing => existing.service_kind.clone(),
        crate::models::PatchField::Null => Some("web".to_string()),
        crate::models::PatchField::Value(ref s) => Some(
            crate::build_plan::ServiceKind::parse(Some(s))
                .map(|k| k.as_str().to_string())
                .map_err(|e| (StatusCode::BAD_REQUEST, e))?,
        ),
    };
    let next_build_mode = match input.build_mode {
        crate::models::PatchField::Missing => existing.build_mode.clone(),
        crate::models::PatchField::Null => None,
        crate::models::PatchField::Value(ref s) => Some(
            crate::build_plan::BuildMode::parse(
                Some(s),
                next_deploy_type.as_deref().unwrap_or("git"),
            )
            .as_str()
            .to_string(),
        ),
    };
    let next_reg_user = input.registry_username.clone().resolve_owned(existing.registry_username.clone());

    // Reset app_ready atomically ONLY when there is NO active serving V1 snapshot!
    // When V1 is actively running on active_*, editing next-deploy port/health/service_kind MUST preserve V1 readiness.
    let has_active_serving_v1 = existing.status == "running"
        && (existing.active_container_name.is_some() || existing.active_host_port.is_some());
    let readiness_invalidated = !has_active_serving_v1
        && (next_port != existing.port
            || next_container_port != existing.container_port
            || next_health_path != existing.health_path
            || next_health_expected != existing.health_expected_status
            || next_service_kind != existing.service_kind);
    let next_app_ready = if readiness_invalidated { Some(0i64) } else { existing.app_ready };

    sqlx::query(
        "UPDATE applications SET 
            repo_url = ?, branch = ?, port = ?, env_vars = ?, build_pack_type = ?, 
            build_command = ?, run_command = ?, dockerfile_path = ?, entrypoint = ?, 
            command = ?, target = ?, work_dir = ?, privileged = ?, memory_limit = ?, cpu_limit = ?,
            deploy_type = ?, registry_image = ?,
            auto_deploy_enabled = ?,
            auto_deploy_interval = ?,
            auto_deploy_timeout = ?,
            container_port = ?,
            build_context = ?,
            health_path = ?,
            health_expected_status = ?,
            service_kind = ?,
            build_mode = ?,
            registry_username = ?,
            app_ready = ?,
            updated_at = CURRENT_TIMESTAMP
        WHERE id = ?"
    )
    .bind(&next_repo_url)
    .bind(&next_branch)
    .bind(next_port)
    .bind(&next_env_vars)
    .bind(&next_build_pack_type)
    .bind(&next_build_command)
    .bind(&next_run_command)
    .bind(&next_dockerfile_path)
    .bind(&next_entrypoint)
    .bind(&next_command)
    .bind(&next_target)
    .bind(&next_work_dir)
    .bind(next_privileged)
    .bind(&next_memory_limit)
    .bind(next_cpu_limit)
    .bind(&next_deploy_type)
    .bind(&next_registry_image)
    .bind(next_auto_enabled)
    .bind(next_auto_interval)
    .bind(next_auto_timeout)
    .bind(next_container_port)
    .bind(&next_build_context)
    .bind(&next_health_path)
    .bind(&next_health_expected)
    .bind(&next_service_kind)
    .bind(&next_build_mode)
    .bind(&next_reg_user)
    .bind(next_app_ready)
    .bind(&app_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    tx.commit().await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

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

fn guard_deletion(app: &Application) -> Result<(), (StatusCode, String)> {
    if matches!(app.status.as_str(), "deleting" | "delete_failed") {
        return Err((StatusCode::CONFLICT, "Silmə tamamlanmayıb. Silmə əməliyyatını təkrarlayın.".into()));
    }
    Ok(())
}

async fn finish_delete(db: &SqlitePool, id: &str, generation: i64) -> Result<(), String> {
    let mut tx = crate::db::ImmediateTx::begin(db).await?;
    let result: Result<_, sqlx::Error> = async {
        sqlx::query("DELETE FROM deployments WHERE application_id = ?")
            .bind(id).execute(tx.conn()).await?;
        sqlx::query("DELETE FROM applications WHERE id = ? AND status = 'deleting' AND deploy_generation = ? AND delete_cleanup_done = 1")
            .bind(id).bind(generation).execute(tx.conn()).await
    }.await;
    match result {
        Ok(r) if r.rows_affected() == 1 => tx.commit().await,
        other => {
            tx.rollback().await?;
            Err(other.err().map(|e| e.to_string()).unwrap_or_else(|| "Silmə cəhdi dəyişdi.".into()))
        }
    }
}

// Keep the cleanup receipt outside the final transaction. A failed DELETE/COMMIT
// must never cause a retry to remove a replacement container with the same name.
async fn record_cleanup(db: &SqlitePool, id: &str, generation: i64, error: Option<&str>) -> bool {
    let mut delay = 100;
    loop {
        let result = sqlx::query("UPDATE applications SET
                status = CASE WHEN ? IS NULL THEN 'deleting' ELSE 'delete_failed' END,
                delete_cleanup_done = CASE WHEN ? IS NULL THEN 1 ELSE delete_cleanup_done END,
                runtime_error = ?, app_ready = 0 WHERE id = ? AND deploy_generation = ? AND status = 'deleting'")
            .bind(error).bind(error).bind(error).bind(id).bind(generation).execute(db).await;
        match result {
            Ok(r) => return r.rows_affected() == 1,
            Err(sqlx::Error::PoolClosed) => return false,
            Err(e) => {
                eprintln!("Delete receipt pending for {id}: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                delay = (delay * 2).min(5000);
            }
        }
    }
}

pub async fn delete_application(State(state): State<AppState>, AxumPath(app_id): AxumPath<String>) -> Result<(StatusCode, Json<bool>), (StatusCode, String)> {
    // Phase 1: Short atomic transaction to reserve deletion state & detach Gateway routes.
    // Never delete DB rows before Docker/SSH cleanup succeeds, and never hold a TX across I/O.
    let mut tx = crate::db::ImmediateTx::begin(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let app = sqlx::query_as::<_, Application>("SELECT * FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Application not found".to_string()))?;

    if app.status == "deleting" {
        let _ = tx.rollback().await;
        return Err((StatusCode::CONFLICT, "Bu layihənin silinməsi artıq icra olunur.".to_string()));
    }

    let app_name_clean = app.name.trim().to_string();
    let target_container = app.effective_container_name().to_string();
    if !app_name_clean.is_empty() {
        crate::utils::validate_docker_name(&app_name_clean)
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("Təhlükəli tətbiq adı ilə əməliyyat rədd edildi: {}", e)))?;
    }
    if !target_container.is_empty() {
        crate::utils::validate_docker_name(&target_container)
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("Təhlükəli aktiv konteyner adı ilə əməliyyat rədd edildi: {}", e)))?;
    }

    let generation = app.deploy_generation.unwrap_or_default() + 1;
    let cleaned: bool = sqlx::query_scalar("SELECT delete_cleanup_done FROM applications WHERE id = ?")
        .bind(&app_id).fetch_one(tx.conn()).await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    sqlx::query(
        "UPDATE applications
         SET status = 'deleting', app_ready = 0, runtime_error = NULL,
             deploy_generation = COALESCE(deploy_generation, 0) + 1
         WHERE id = ?"
    )
    .bind(&app_id)
    .execute(tx.conn())
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Detach Gateway routes safely so traffic stops hitting a deleting app (ignore missing table on minimal DBs).
    for tbl_sql in [
        "DELETE FROM gateway_public_checks WHERE slug IN (SELECT slug FROM gateway_public WHERE primary_id = ? OR backup_id = ?)",
        "DELETE FROM gateway_public WHERE primary_id = ? OR backup_id = ?",
        "DELETE FROM gateway_routes WHERE app_id = ? OR fallback = ?",
        "DELETE FROM gateway_paused WHERE primary_id = ? OR backup_id = ?",
    ] {
        let res = sqlx::query(tbl_sql)
            .bind(&app_id)
            .bind(&app_id)
            .execute(tx.conn())
            .await;
        if let Err(e) = res {
            if !e.to_string().contains("no such table") {
                let _ = tx.rollback().await;
                return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
            }
        }
    }

    let is_local = app.server_id == "local-server-id" || app.server_id == "local" || app.server_id.is_empty();
    let server_opt = if !target_container.is_empty() && !is_local {
        sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
            .bind(&app.server_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    } else {
        None
    };

    tx.commit().await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    // The job outlives an HTTP disconnect, including a local Docker timeout.
    let background = !is_local && !cleaned;
    let job = tokio::spawn(async move {
        state.status_probe.remove_app(&app_id).await;
        for cid in state.deploy_queue.cancel_app(&app_id).await {
            let _ = state.executor.signal_cancellation(&cid).await;
        }
        let lock = crate::deploy::get_app_container_lock(&app_id);
        let _guard = lock.lock().await;
        let db = &state.db;
        if !cleaned {
            let result = if target_container.is_empty() {
                Err("Konteynerin adı müəyyən edilmədi.".to_owned())
            } else if is_local {
                match tokio::process::Command::new("docker").args(["rm", "-f", &target_container]).output().await {
                    Ok(out) if out.status.success() => Ok(()),
                    Ok(out) => {
                        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        Err(if msg.is_empty() { format!("docker rm: {}", out.status) } else { msg })
                    }
                    Err(e) => Err(e.to_string()),
                }
            } else if let Some(server) = server_opt {
                let cmd = format!("sudo docker rm -f {}", crate::utils::shell_escape(&target_container));
                run_ssh_command_with_executor(db, &state.executor, &server, &cmd).await.map(|_| ())
            } else {
                Err("Hədəf server tapılmadı.".to_owned())
            };
            if let Err(e) = result {
                if !e.to_ascii_lowercase().contains("no such container") {
                    let err = format!("Konteyner silinmədi ({}): {}", target_container, e);
                    record_cleanup(db, &app_id, generation, Some(&err)).await;
                    add_activity_log_pro(db, &err, "error", Some("System"), Some("admin"), Some(&app_id), None).await;
                    return Err((StatusCode::BAD_GATEWAY, err));
                }
            }
            if !record_cleanup(db, &app_id, generation, None).await {
                return Err((StatusCode::CONFLICT, "Silmə cəhdi dəyişdi.".to_owned()));
            }
        }
        if let Err(e) = finish_delete(db, &app_id, generation).await {
            let err = format!("Konteyner təmizləndi. Baza qeydi silinmədi: {e}");
            record_cleanup(db, &app_id, generation, Some(&err)).await;
            add_activity_log_pro(db, &err, "error", Some("System"), Some("admin"), Some(&app_id), None).await;
            return Err((StatusCode::INTERNAL_SERVER_ERROR, err));
        }
        add_activity_log_pro(db, &format!("Tətbiq silindi: '{}' (konteyner: {})", app.name, target_container),
            "warning", Some("System"), Some("admin"), Some(&app_id), None).await;
        Ok((StatusCode::OK, Json(true)))
    });
    if background {
        return Ok((StatusCode::ACCEPTED, Json(false)));
    }
    job.await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

pub async fn stop_application(
    State(state): State<AppState>,
    AxumPath(app_id): AxumPath<String>,
) -> Result<Json<bool>, (StatusCode, String)> {
    let lock = crate::deploy::get_app_container_lock(&app_id);
    let _guard = lock.try_lock().map_err(|_| (StatusCode::CONFLICT, "Layihədə başqa əməliyyat gedir.".to_string()))?;
    let app = sqlx::query_as::<_, Application>("SELECT * FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Application not found".to_string()))?;

    guard_deletion(&app)?;
    let target_container = app.effective_container_name().to_string();
    crate::utils::validate_docker_name(&target_container)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Təhlükəli aktiv konteyner adı ilə əməliyyat rədd edildi: {}", e)))?;

    let is_local = app.server_id == "local-server-id" || app.server_id == "local" || app.server_id.is_empty();
    let res: Result<(), String> = if is_local {
        match tokio::process::Command::new("docker")
            .args(&["stop", &target_container])
            .output()
            .await
        {
            Ok(out) if out.status.success() => Ok(()),
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let detail = if !stderr.is_empty() { stderr } else if !stdout.is_empty() { stdout } else { format!("exit {:?}", out.status.code()) };
                Err(format!("docker stop uğursuz oldu ({}): {}", target_container, detail))
            }
            Err(e) => Err(e.to_string()),
        }
    } else {
        let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
            .bind(&app.server_id)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or((StatusCode::NOT_FOUND, "Server not found".to_string()))?;

        let cmd = format!("sudo docker stop {}", crate::utils::shell_escape(&target_container));
        run_ssh_command_with_executor(&state.db, &state.executor, &server, &cmd).await.map(|_| ())
    };

    match res {
        Ok(()) => {
            // Bump deploy_generation so any slower in-flight restart/status_probe cannot overwrite this Stop!
            let changed = sqlx::query("UPDATE applications SET status = 'stopped', app_ready = 0, runtime_status = 'stopped', runtime_checked_at = CURRENT_TIMESTAMP, deploy_generation = COALESCE(deploy_generation, 0) + 1 WHERE id = ? AND COALESCE(deploy_generation, 0) = ? AND status NOT IN ('deleting', 'delete_failed')")
                .bind(&app_id).bind(app.deploy_generation.unwrap_or_default())
                .execute(&state.db)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            if changed.rows_affected() != 1 { return Err((StatusCode::CONFLICT, "Layihənin vəziyyəti dəyişdi.".into())); }
            add_activity_log_pro(&state.db, &format!("Tətbiq dayandırıldı: '{}' (konteyner: {})", app.name, target_container), "warning", Some("Apps"), Some("admin"), Some(&app_id), None).await;
            Ok(Json(true))
        },
        Err(err) => {
            // Docker/SSH xətasında layihəni 'stopped' KİMİ YAZMA!
            add_activity_log_pro(&state.db, &format!("Tətbiq dayandırılarkən xəta: '{}' ({})", target_container, err), "error", Some("Apps"), Some("admin"), Some(&app_id), None).await;
            Err((StatusCode::BAD_GATEWAY, format!("Dayandırma xətası: {}", err)))
        },
    }
}

pub async fn restart_application(
    State(state): State<AppState>,
    AxumPath(app_id): AxumPath<String>,
) -> Result<Json<bool>, (StatusCode, String)> {
    let lock = crate::deploy::get_app_container_lock(&app_id);
    let _guard = lock.try_lock().map_err(|_| (StatusCode::CONFLICT, "Layihədə başqa əməliyyat gedir.".to_string()))?;
    let app = sqlx::query_as::<_, Application>("SELECT * FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Application not found".to_string()))?;

    guard_deletion(&app)?;
    let target_container = app.effective_container_name().to_string();
    crate::utils::validate_docker_name(&target_container)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Təhlükəli aktiv konteyner adı ilə əməliyyat rədd edildi: {}", e)))?;

    let captured_gen = app.deploy_generation.unwrap_or(0);
    let is_local = app.server_id == "local-server-id" || app.server_id == "local" || app.server_id.is_empty();
    let res: Result<(), String> = if is_local {
        match tokio::process::Command::new("docker")
            .args(&["restart", &target_container])
            .output()
            .await
        {
            Ok(out) if out.status.success() => Ok(()),
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let detail = if !stderr.is_empty() { stderr } else if !stdout.is_empty() { stdout } else { format!("exit {:?}", out.status.code()) };
                Err(format!("docker restart uğursuz oldu ({}): {}", target_container, detail))
            }
            Err(e) => Err(e.to_string()),
        }
    } else {
        let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
            .bind(&app.server_id)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or((StatusCode::NOT_FOUND, "Server not found".to_string()))?;

        let cmd = format!("sudo docker restart {}", crate::utils::shell_escape(&target_container));
        run_ssh_command_with_executor(&state.db, &state.executor, &server, &cmd).await.map(|_| ())
    };

    if let Err(err) = res {
        add_activity_log_pro(&state.db, &format!("Tətbiq restart xətası: '{}' ({})", target_container, err), "error", Some("Apps"), Some("admin"), Some(&app_id), None).await;
        return Err((StatusCode::BAD_GATEWAY, format!("Restart xətası: {}", err)));
    }

    // One-shot bounded HTTP readiness verification after restart (no background polling loop!).
    // Guarded strictly by deploy_generation (NOT status != 'stopped'!) so:
    //  1. A user CAN restart a previously stopped app ('stopped' -> 'running'), AND
    //  2. A later Stop (which bumps deploy_generation) is NEVER overwritten by a slower Restart!
    let eff_port = app.active_host_port.unwrap_or(app.port);
    let service_kind = app
        .active_service_kind
        .as_deref()
        .or(app.service_kind.as_deref())
        .unwrap_or("web")
        .trim()
        .to_ascii_lowercase();
    let updated_rows = if service_kind == "web" {
        let health_path = crate::build_plan::validate_health_path(
            app.active_health_path.as_deref().or(app.health_path.as_deref()).unwrap_or("/"),
        )
        .unwrap_or_else(|_| "/".to_string());
        let health_expected = crate::build_plan::validate_expected_status(
            app.active_health_expected.as_deref().or(app.health_expected_status.as_deref()).unwrap_or("2xx"),
        )
        .unwrap_or_else(|_| "2xx".to_string());
        let cmd = crate::deploy::build_http_readiness_cmd(eff_port, &health_path, &health_expected, &target_container);
        let check_out = if is_local {
            tokio::process::Command::new("sh")
                .args(["-c", &cmd])
                .output()
                .await
                .ok()
                .map(|o| (o.status.success(), String::from_utf8_lossy(&o.stdout).to_string()))
        } else if let Ok(Some(srv)) = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
            .bind(&app.server_id)
            .fetch_optional(&state.db)
            .await
        {
            run_ssh_command_with_executor(&state.db, &state.executor, &srv, &cmd)
                .await
                .ok()
                .map(|out| (true, out))
        } else {
            None
        };
        let (ready, code_opt) = match check_out {
            Some((ok, out)) if !out.contains("===DOCKER_UNHEALTHY===") && !out.contains("===DOCKER_STARTING_TIMEOUT===") => {
                let parsed = out
                    .lines()
                    .last()
                    .map(str::trim)
                    .filter(|s| ok && s.len() == 3)
                    .and_then(|s| s.parse::<u16>().ok());
                let matched = matches!(parsed, Some(c) if crate::build_plan::status_matches_expectation(c, &health_expected));
                (if matched { 1i64 } else { 0i64 }, parsed.map(|c| c as i64))
            }
            _ => (0i64, None),
        };
        let rt_status = if ready == 1 { "running" } else { "starting" };
        sqlx::query(
            "UPDATE applications SET status = 'running', runtime_status = ?, runtime_checked_at = CURRENT_TIMESTAMP, app_ready = ?, last_health_code = COALESCE(?, last_health_code), last_health_checked_at = CURRENT_TIMESTAMP, deploy_generation = COALESCE(deploy_generation, 0) + 1 WHERE id = ? AND COALESCE(deploy_generation, 0) = ? AND status NOT IN ('deleting', 'delete_failed')"
        )
        .bind(rt_status)
        .bind(ready)
        .bind(code_opt)
        .bind(&app_id)
        .bind(captured_gen)
        .execute(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .rows_affected()
    } else {
        sqlx::query(
            "UPDATE applications SET status = 'running', runtime_status = 'running', runtime_checked_at = CURRENT_TIMESTAMP, app_ready = 0, deploy_generation = COALESCE(deploy_generation, 0) + 1 WHERE id = ? AND COALESCE(deploy_generation, 0) = ? AND status NOT IN ('deleting', 'delete_failed')"
        )
        .bind(&app_id)
        .bind(captured_gen)
        .execute(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .rows_affected()
    };

    if updated_rows == 0 {
        return Err((StatusCode::CONFLICT, "Restart tamamlandı, lakin bu müddətdə daha yeni əməliyyat (Stop/Deploy) icra olunub.".to_string()));
    }

    add_activity_log_pro(&state.db, &format!("Tətbiq yenidən başladıldı: '{}' (konteyner: {})", app.name, target_container), "success", Some("Apps"), Some("admin"), Some(&app_id), None).await;
    Ok(Json(true))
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

    let target_container = app.effective_container_name();
    crate::utils::validate_docker_name(target_container)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Etibarsız aktiv konteyner adı: {}", e)))?;

    let cmd = format!("sudo docker logs --tail 200 {}", crate::utils::shell_escape(target_container));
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
