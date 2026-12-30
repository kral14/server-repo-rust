use axum::{
    extract::{Query, State},
    http::StatusCode,
    Json, Router,
    routing::{get, post},
};
use crate::models::{ActivityLog, CreateActivityLogInput};
use crate::utils::add_activity_log_pro;

use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/version", get(get_version))
        .route("/changelog", get(get_changelog))
        .route("/docs", get(get_docs))
        .route("/update", post(trigger_system_update))
        .route("/update/status", get(get_system_update_status))
        .route("/local-ssh-key", get(get_local_ssh_key))
        .route("/backups", get(crate::backups::list).post(crate::backups::create))
}

pub fn settings_router() -> Router<AppState> {
    Router::new()
        .route("/github-profiles",get(crate::github::profiles).post(crate::github::add))
        .route("/github-profiles/:id",axum::routing::delete(crate::github::remove))
        .route("/github-profiles/:id/repos",get(crate::github::repos))
        .route("/github-token", get(get_github_token).post(save_github_token).delete(delete_github_token))
        .route("/background-services", get(get_background_services_settings).post(save_background_services_settings))
        .route("/background-services/clean-now", post(trigger_clean_now))
}


pub fn activity_logs_router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_activity_logs).post(create_activity_log).delete(clear_activity_logs))
        .route("/dates", get(list_activity_log_dates))
}

#[derive(serde::Deserialize)]
pub struct GithubTokenInput {
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub clear: Option<bool>,
}

#[derive(serde::Deserialize)]
pub struct UpdatePayload {
    pub version: String,
}

pub async fn get_version() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "name": "DeployMaster"
    }))
}

pub async fn get_changelog(State(_state): State<AppState>) -> axum::response::Response {
    let local_content = tokio::fs::read_to_string("static/changelog.json")
        .await
        .unwrap_or_else(|_| "[]".to_string());

    let url = "https://raw.githubusercontent.com/kral14/server-repo-rust/main/MasterDeploy-rust/static/changelog.json";
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(2000))
        .build()
        .unwrap_or_default();

    let text = match client.get(url).send().await {
        Ok(res) if res.status().is_success() => {
            let remote_text = res.text().await.unwrap_or_default();
            if remote_text.trim().starts_with('[') {
                remote_text
            } else {
                local_content
            }
        }
        _ => local_content,
    };

    axum::response::Response::builder()
        .header("Content-Type", "application/json")
        .header("Cache-Control", "no-cache")
        .body(axum::body::Body::from(text))
        .unwrap()
}

pub async fn get_docs() -> axum::response::Response {
    let url = "https://raw.githubusercontent.com/kral14/server-repo-rust/main/MasterDeploy-rust/static/docs.json";
    let local_content = std::fs::read_to_string("MasterDeploy-rust/static/docs.json")
        .unwrap_or_else(|_| "{}".to_string());

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(2000))
        .build()
        .unwrap_or_default();

    let text = match client.get(url).send().await {
        Ok(res) if res.status().is_success() => {
            let remote_text = res.text().await.unwrap_or_default();
            if remote_text.trim().starts_with('{') {
                remote_text
            } else {
                local_content
            }
        }
        _ => local_content,
    };

    axum::response::Response::builder()
        .header("Content-Type", "application/json")
        .header("Cache-Control", "no-cache")
        .body(axum::body::Body::from(text))
        .unwrap()
}

pub async fn get_local_ssh_key() -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let pub_key = crate::ssh::get_local_ssh_key_content_async()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(serde_json::json!({
        "public_key": pub_key
    })))
}

pub async fn get_github_token(State(state): State<AppState>) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let row: Option<(String,)> = sqlx::query_as("SELECT value FROM settings WHERE key = 'github_token'")
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let token = row.map(|r| r.0).unwrap_or_default();
    let trimmed = token.trim();
    let configured = !trimmed.is_empty();
    let masked_token = if configured {
        Some(crate::utils::mask_github_token(trimmed))
    } else {
        None
    };
    Ok(Json(serde_json::json!({
        "configured": configured,
        "masked_token": masked_token
    })))
}

pub async fn save_github_token(
    State(state): State<AppState>,
    Json(input): Json<GithubTokenInput>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if input.clear == Some(true) {
        return delete_github_token(State(state)).await;
    }

    let trimmed = input.token.as_deref().map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        let existing: Option<(String,)> = sqlx::query_as("SELECT value FROM settings WHERE key = 'github_token'")
            .fetch_optional(&state.db)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let existing_val = existing.map(|r| r.0).unwrap_or_default();
        let configured = !existing_val.trim().is_empty();
        let masked_token = if configured {
            Some(crate::utils::mask_github_token(existing_val.trim()))
        } else {
            None
        };
        return Ok(Json(serde_json::json!({
            "success": true,
            "unchanged": true,
            "configured": configured,
            "masked_token": masked_token
        })));
    }

    sqlx::query(
        "INSERT INTO settings (key, value) VALUES ('github_token', ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value"
    )
    .bind(trimmed)
    .execute(&state.db)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Perform docker login via stdin
    crate::perform_docker_login(trimmed).await;

    add_activity_log_pro(&state.db, "Qlobal GitHub Personal Access Token (PAT) yeniləndi.", "info", Some("Settings"), Some("admin"), None, None).await;

    Ok(Json(serde_json::json!({
        "success": true,
        "unchanged": false,
        "configured": true,
        "masked_token": crate::utils::mask_github_token(trimmed)
    })))
}

pub async fn delete_github_token(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    sqlx::query("DELETE FROM settings WHERE key = 'github_token'")
        .execute(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    add_activity_log_pro(&state.db, "Qlobal GitHub Personal Access Token (PAT) silindi.", "warning", Some("Settings"), Some("admin"), None, None).await;

    Ok(Json(serde_json::json!({
        "success": true,
        "configured": false,
        "masked_token": serde_json::Value::Null
    })))
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct BackgroundServicesSettings {
    pub autodeploy_enabled: bool,
    pub autoclean_enabled: bool,
    pub autoclean_days: i32,
}

pub async fn get_background_services_settings(
    State(state): State<AppState>,
) -> Result<Json<BackgroundServicesSettings>, (StatusCode, String)> {
    let autodeploy_enabled: String = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'bg_autodeploy_enabled'")
        .fetch_optional(&state.db).await.unwrap_or_default().unwrap_or_else(|| "1".to_string());

    let autoclean_enabled: String = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'bg_autoclean_enabled'")
        .fetch_optional(&state.db).await.unwrap_or_default().unwrap_or_else(|| "1".to_string());

    let autoclean_days_str: String = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'bg_autoclean_days'")
        .fetch_optional(&state.db).await.unwrap_or_default().unwrap_or_else(|| "30".to_string());

    Ok(Json(BackgroundServicesSettings {
        autodeploy_enabled: autodeploy_enabled == "1" || autodeploy_enabled == "true",
        autoclean_enabled: autoclean_enabled == "1" || autoclean_enabled == "true",
        autoclean_days: autoclean_days_str.parse().unwrap_or(30),
    }))
}

pub async fn save_background_services_settings(
    State(state): State<AppState>,
    Json(payload): Json<BackgroundServicesSettings>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let autoclean_days_str = payload.autoclean_days.to_string();

    let items = vec![
        ("bg_autodeploy_enabled", if payload.autodeploy_enabled { "1" } else { "0" }),
        ("bg_autoclean_enabled", if payload.autoclean_enabled { "1" } else { "0" }),
        ("bg_autoclean_days", autoclean_days_str.as_str()),
    ];

    for (k, v) in items {

        let _ = sqlx::query(
            "INSERT INTO settings (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value"
        )
        .bind(k)
        .bind(v)
        .execute(&state.db)
        .await;
    }

    add_activity_log_pro(
        &state.db,
        "Arxa plan xidmətləri və Tunel Nəzarətçisi tənzimləmələri yeniləndi.",
        "info",
        Some("Settings"),
        Some("admin"),
        None,
        None
    ).await;

    Ok(Json(serde_json::json!({ "success": true })))
}

pub async fn trigger_clean_now(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let autoclean_days_str: String = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'bg_autoclean_days'")
        .fetch_optional(&state.db).await.unwrap_or_default().unwrap_or_else(|| "30".to_string());
    let days: i32 = autoclean_days_str.parse().unwrap_or(30);

    let query_str = format!("DELETE FROM deployments WHERE created_at < datetime('now', '-{} days')", days);
    let res = sqlx::query(&query_str)
        .execute(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let affected = res.rows_affected();
    add_activity_log_pro(
        &state.db,
        &format!("Əl ilə təmizləmə icra edildi: {} köhnə deployment qeydi silindi (Hədd: {} gün).", affected, days),
        "info",
        Some("System"),
        Some("admin"),
        None,
        None
    ).await;

    Ok(Json(serde_json::json!({ "success": true, "deleted_count": affected })))
}


#[derive(serde::Deserialize, Default)]
pub struct ListActivityLogsQuery {
    pub limit: Option<i64>,
    pub date: Option<String>,
}

#[derive(serde::Deserialize, Default)]
pub struct DeleteActivityLogsQuery {
    pub date: Option<String>,
}

pub async fn list_activity_logs(
    State(state): State<AppState>,
    Query(query): Query<ListActivityLogsQuery>,
) -> Result<Json<Vec<ActivityLog>>, (StatusCode, String)> {
    let limit = query.limit.unwrap_or(1000);
    let logs = if let Some(ref d) = query.date {
        let clean_date = d.trim();
        if clean_date.is_empty() || clean_date == "all" {
            sqlx::query_as::<_, ActivityLog>(
                "SELECT id, message, log_type, module, operator_name, target_id, ip_address, CAST(created_at AS TEXT) as created_at \
                 FROM activity_logs ORDER BY created_at DESC LIMIT ?"
            )
            .bind(limit)
            .fetch_all(&state.db)
            .await
        } else {
            sqlx::query_as::<_, ActivityLog>(
                "SELECT id, message, log_type, module, operator_name, target_id, ip_address, CAST(created_at AS TEXT) as created_at \
                 FROM activity_logs WHERE date(created_at) = date(?) ORDER BY created_at DESC LIMIT ?"
            )
            .bind(clean_date)
            .bind(limit)
            .fetch_all(&state.db)
            .await
        }
    } else {
        sqlx::query_as::<_, ActivityLog>(
            "SELECT id, message, log_type, module, operator_name, target_id, ip_address, CAST(created_at AS TEXT) as created_at \
             FROM activity_logs ORDER BY created_at DESC LIMIT ?"
        )
        .bind(limit)
        .fetch_all(&state.db)
        .await
    }
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(logs))
}

pub async fn list_activity_log_dates(
    State(state): State<AppState>,
) -> Result<Json<Vec<String>>, (StatusCode, String)> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT date(created_at) as log_date FROM activity_logs \
         WHERE created_at IS NOT NULL \
         ORDER BY log_date DESC LIMIT 60"
    )
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();

    let dates = rows.into_iter().map(|r| r.0).collect();
    Ok(Json(dates))
}

pub async fn create_activity_log(
    State(state): State<AppState>,
    Json(input): Json<CreateActivityLogInput>,
) -> Result<Json<bool>, (StatusCode, String)> {
    add_activity_log_pro(
        &state.db,
        &input.message,
        &input.log_type,
        input.module.as_deref(),
        input.operator_name.as_deref(),
        input.target_id.as_deref(),
        input.ip_address.as_deref()
    ).await;
    Ok(Json(true))
}

pub async fn clear_activity_logs(
    State(state): State<AppState>,
    Query(query): Query<DeleteActivityLogsQuery>,
) -> Result<Json<bool>, (StatusCode, String)> {
    if let Some(ref d) = query.date {
        let clean_date = d.trim();
        if !clean_date.is_empty() && clean_date != "all" {
            sqlx::query("DELETE FROM activity_logs WHERE date(created_at) = date(?)")
                .bind(clean_date)
                .execute(&state.db)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            return Ok(Json(true));
        }
    }
    sqlx::query("DELETE FROM activity_logs")
        .execute(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(true))
}

pub const MANIFEST_ACCEPT_HEADER: &str = "application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json";

pub async fn check_ghcr_manifest_exists(
    client: &reqwest::Client,
    registry_base: &str,
    repo: &str,
    version: &str,
    github_token: &str,
) -> Result<bool, String> {
    #[derive(serde::Deserialize)]
    struct GhcrToken {
        token: String,
    }

    let base = registry_base.trim_end_matches('/');
    let token_url = format!("{}/token?scope=repository:{}:pull", base, repo);
    let trimmed_token = github_token.trim();

    let mut bearer: Option<String> = None;
    if !trimmed_token.is_empty() {
        if let Ok(res) = client
            .get(&token_url)
            .header("User-Agent", "DeployMaster")
            .basic_auth("kral14", Some(trimmed_token))
            .send()
            .await
        {
            if res.status().is_success() {
                if let Ok(token_obj) = res.json::<GhcrToken>().await {
                    if !token_obj.token.trim().is_empty() {
                        bearer = Some(token_obj.token);
                    }
                }
            }
        }
    }

    if bearer.is_none() {
        match client
            .get(&token_url)
            .header("User-Agent", "DeployMaster")
            .send()
            .await
        {
            Ok(res) if res.status().is_success() => {
                if let Ok(token_obj) = res.json::<GhcrToken>().await {
                    if !token_obj.token.trim().is_empty() {
                        bearer = Some(token_obj.token);
                    }
                }
            }
            Ok(res) => {
                return Err(format!("GHCR token cavabı: HTTP {}", res.status().as_u16()));
            }
            Err(e) => {
                return Err(crate::utils::mask_secrets(
                    &format!("GHCR token əlaqə xətası: {}", e),
                    &[trimmed_token],
                ));
            }
        }
    }

    let Some(token) = bearer else {
        return Err("GHCR token cavabı boş oldu.".to_string());
    };

    let manifest_url = format!("{}/v2/{}/manifests/{}", base, repo, version);
    let manifest_res = client
        .head(&manifest_url)
        .header("User-Agent", "DeployMaster")
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", MANIFEST_ACCEPT_HEADER)
        .send()
        .await
        .map_err(|e| {
            crate::utils::mask_secrets(
                &format!("GHCR manifest sorğu xətası: {}", e),
                &[trimmed_token],
            )
        })?;

    if manifest_res.status().is_success() {
        Ok(true)
    } else if manifest_res.status() == reqwest::StatusCode::NOT_FOUND {
        Ok(false)
    } else {
        Err(format!(
            "GHCR manifest cavabı: HTTP {}",
            manifest_res.status().as_u16()
        ))
    }
}

pub fn format_docker_error(prefix: &str, stderr: &str, stdout: &str, secret: &str) -> String {
    let raw = if !stderr.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    let masked = crate::utils::mask_secrets(raw, &[secret]);
    let compact = masked.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" | ");
    let snippet: String = compact.chars().take(300).collect();
    if snippet.is_empty() {
        prefix.to_string()
    } else {
        format!("{}: {}", prefix, snippet)
    }
}

pub fn build_updater_inspect_format() -> &'static str {
    "--format={{.Image}} {{range $p, $conf := .HostConfig.PortBindings}}{{(index $conf 0).HostPort}}{{end}}"
}

pub fn build_updater_script(current_image_id: &str, host_port: &str, image: &str) -> String {
    if !current_image_id.is_empty() {
        format!(
            "sleep 3 && docker stop masterdeploy && docker rm masterdeploy && (docker rmi -f {} || true) && docker run -d --name masterdeploy --restart always -p {}:3000 -v /data/masterdeploy:/app/data -v ~/.ssh:/root/.ssh -e PORT=3000 '{}' && docker image prune -f",
            current_image_id, host_port, image
        )
    } else {
        format!(
            "sleep 3 && docker stop masterdeploy && docker rm masterdeploy && docker run -d --name masterdeploy --restart always -p {}:3000 -v /data/masterdeploy:/app/data -v ~/.ssh:/root/.ssh -e PORT=3000 '{}' && docker image prune -f",
            host_port, image
        )
    }
}

pub const HOST_UPDATER_SOCKET: &str = "/run/mdupdate/control.sock";
pub const HOST_UPDATER_STATUS: &str = "/run/mdupdate/status.json";

pub fn is_strict_semver_tag(version: &str) -> bool {
    let Some(rest) = version.strip_prefix('v') else {
        return false;
    };
    let mut parts = rest.split('.');
    let (Some(a), Some(b), Some(c), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !a.is_empty()
        && !b.is_empty()
        && !c.is_empty()
        && a.bytes().all(|x| x.is_ascii_digit())
        && b.bytes().all(|x| x.is_ascii_digit())
        && c.bytes().all(|x| x.is_ascii_digit())
}

#[cfg(unix)]
pub async fn send_host_updater_request(
    sock_path: &str,
    payload: &serde_json::Value,
) -> Result<(u16, serde_json::Value), String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let stream = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        UnixStream::connect(sock_path),
    )
    .await
    .map_err(|_| "Host updater socket bağlantısı timeout verdi.".to_string())?
    .map_err(|e| format!("Host updater socket bağlantısı qurulmadı: {}", e))?;

    let (reader, mut writer) = stream.into_split();
    let line = serde_json::to_string(payload).map_err(|e| e.to_string())? + "\n";
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("Host updater yazma xətası: {}", e))?;
    writer.flush().await.map_err(|e| e.to_string())?;

    let mut buf = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        BufReader::new(reader).read_line(&mut buf),
    )
    .await
    .map_err(|_| "Host updater cavabı timeout verdi.".to_string())?
    .map_err(|e| format!("Host updater oxuma xətası: {}", e))?;

    let parsed: serde_json::Value =
        serde_json::from_str(buf.trim()).map_err(|e| format!("Host updater JSON xətası: {}", e))?;
    let code = parsed["http_status"].as_u64().unwrap_or(502) as u16;
    Ok((code, parsed["body"].clone()))
}

#[cfg(not(unix))]
pub async fn send_host_updater_request(
    _sock_path: &str,
    _payload: &serde_json::Value,
) -> Result<(u16, serde_json::Value), String> {
    Err("Host updater Unix socket yalnız Linux üzərində dəstəklənir.".to_string())
}

pub async fn get_system_update_status() -> Json<serde_json::Value> {
    let helper_present = std::path::Path::new(HOST_UPDATER_SOCKET).exists();
    let has_secret = !std::env::var("MD_UPDATE_SECRET").unwrap_or_default().trim().is_empty();
    let recovery_hint = if !helper_present {
        Some("Host köməkçisi (/run/mdupdate/control.sock) əlçatmazdır. Təhlükəsiz yeniləmə və rollback üçün hostda 'sudo bash install.sh --migrate' icra edin (web konteynerinə docker.sock verilmir).")
    } else if !has_secret {
        Some("MD_UPDATE_SECRET mühit dəyişəni əksikdir. Konteyneri '--env-file /etc/mdupdate.env' ilə yenidən başladın.")
    } else {
        None
    };
    if let Ok(text) = tokio::fs::read_to_string(HOST_UPDATER_STATUS).await {
        if let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("mode".to_string(), serde_json::json!("host_updater"));
                obj.insert("host_helper_present".to_string(), serde_json::json!(helper_present));
                obj.insert("helper_available".to_string(), serde_json::json!(helper_present && has_secret));
                obj.insert("migration_required".to_string(), serde_json::json!(!helper_present || !has_secret));
                if let Some(hint) = recovery_hint {
                    obj.insert("recovery_hint".to_string(), serde_json::json!(hint));
                }
            }
            return Json(val);
        }
    }
    Json(serde_json::json!({
        "mode": if helper_present && has_secret { "host_updater" } else { "missing_helper" },
        "host_helper_present": helper_present,
        "helper_available": helper_present && has_secret,
        "migration_required": !helper_present || !has_secret,
        "recovery_hint": recovery_hint,
        "message": recovery_hint.unwrap_or("Yeniləmə gözlənilmir."),
        "state": if helper_present && has_secret { "idle" } else { "missing_helper" },
        "step": if helper_present && has_secret { "idle" } else { "missing_helper" }
    }))
}

pub async fn trigger_system_update(
    State(state): State<AppState>,
    Json(payload): Json<UpdatePayload>
) -> Result<StatusCode, (StatusCode, String)> {
    let version = payload.version.trim().to_string();
    if let Err(e) = crate::utils::validate_version_tag(&version) {
        return Err((StatusCode::BAD_REQUEST, format!("Yolverilməz versiya formatı: {}", e)));
    }

    if std::path::Path::new(HOST_UPDATER_SOCKET).exists() {
        if !is_strict_semver_tag(&version) {
            return Err((
                StatusCode::BAD_REQUEST,
                "Host updater yalnız vX.Y.Z versiya formatını qəbul edir.".to_string(),
            ));
        }
        let secret = std::env::var("MD_UPDATE_SECRET").unwrap_or_default();
        if secret.trim().is_empty() {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "Host updater autentikasiya açarı (MD_UPDATE_SECRET) təyin edilməyib.".to_string(),
            ));
        }
        let req = serde_json::json!({
            "action": "update",
            "version": version,
            "auth": secret.trim(),
        });
        let (code, body) = send_host_updater_request(HOST_UPDATER_SOCKET, &req)
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
        let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
        if status.is_success() {
            return Ok(status);
        }
        let err_msg = body["error"]
            .as_str()
            .or_else(|| body["message"].as_str())
            .unwrap_or("Host updater sorğunu rədd etdi.")
            .to_string();
        return Err((status, err_msg));
    }

    let _ = &state;
    Err((
        StatusCode::SERVICE_UNAVAILABLE,
        format!(
            "Host köməkçisi (mdupdate.service) quraşdırılmayıb. '{}' yeniləməsi üçün raw docker.sock istifadə olunmur; əvvəlcə install.sh və ya lokal setup_assistant ilə mdupdate.service qurun.",
            version
        ),
    ))
}

#[allow(dead_code)]
async fn _legacy_manifest_check_unused(
    state: AppState,
    version: String,
) -> Result<StatusCode, (StatusCode, String)> {
    // Təhlükəsizlik: web konteynerindən birbaşa docker.sock ilə yeniləmə icra edilmir.
    // Bütün yeniləmələr backup + digest + avtomatik rollback üçün host helper-dən keçməlidir.
    if !std::path::Path::new(HOST_UPDATER_SOCKET).exists() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Host köməkçisi (mdupdate.service) əlçatmazdır (/run/mdupdate/control.sock). Məlumatların qorunması və avtomatik rollback üçün hostda 'sudo bash install.sh --migrate' icra edin.".to_string(),
        ));
    }

    let image = format!("ghcr.io/kral14/server-repo-rust:{}", version);
    
    let token_row: Option<(String,)> = sqlx::query_as("SELECT value FROM settings WHERE key = 'github_token'")
        .fetch_optional(&state.db)
        .await
        .unwrap_or_default();
    
    let github_token = token_row.map(|r| r.0).unwrap_or_default();

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_default();

    let mut check_success = false;
    let mut check_detail = String::new();

    match check_ghcr_manifest_exists(
        &client,
        "https://ghcr.io",
        "kral14/server-repo-rust",
        &version,
        &github_token,
    )
    .await
    {
        Ok(true) => check_success = true,
        Ok(false) => {
            check_detail = format!("'{}' manifesti GHCR-da tapılmadı (HTTP 404).", version);
        }
        Err(err) => {
            check_detail = err;
        }
    }
    
    if !check_success {
        let output = tokio::process::Command::new("docker")
            .args(["manifest", "inspect", &image])
            .output()
            .await;
            
        match output {
            Ok(out) if out.status.success() => {
                check_success = true;
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let stdout = String::from_utf8_lossy(&out.stdout);
                check_detail = format_docker_error(
                    &format!("'{}' manifest yoxlaması uğursuz oldu", version),
                    &stderr,
                    &stdout,
                    &github_token,
                );
            }
            Err(e) => {
                check_detail = format_docker_error(
                    "docker manifest inspect icra edilə bilmədi",
                    &e.to_string(),
                    "",
                    &github_token,
                );
            }
        }
    }

    if !check_success {
        let detail = if check_detail.is_empty() {
            format!("'{}' versiyasına aid Docker imici GHCR reyestrində tapılmadı və ya hələ build olunur. Zəhmət olmasa 1-2 dəqiqə sonra yenidən cəhd edin.", version)
        } else {
            format!("'{}' versiyasına aid Docker imici GHCR reyestrində təsdiqlənmədi. {}", version, check_detail)
        };
        return Err((StatusCode::BAD_REQUEST, detail));
    }

    let pull_res = tokio::process::Command::new("docker")
        .args(["pull", &image])
        .output()
        .await;

    match pull_res {
        Ok(out) if out.status.success() => {
            let inspect_output = tokio::process::Command::new("docker")
                .args(["inspect", build_updater_inspect_format(), "masterdeploy"])
                .output()
                .await;
            
            let mut current_image_id = String::new();
            let mut host_port = "3000".to_string();

            if let Ok(out) = inspect_output {
                if out.status.success() {
                    let out_str = String::from_utf8_lossy(&out.stdout);
                    let parts: Vec<&str> = out_str.trim().split_whitespace().collect();
                    if !parts.is_empty() {
                        current_image_id = parts[0].to_string();
                    }
                    if parts.len() > 1 && !parts[1].is_empty() {
                        host_port = parts[1].to_string();
                    }
                }
            }

            let _ = (current_image_id, host_port);
            Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "Raw docker.sock yeniləyici deaktiv edilib. mdupdate.service istifadə edin.".to_string(),
            ))
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            Err((
                StatusCode::BAD_REQUEST,
                format_docker_error("Docker pull xətası baş verdi", &stderr, &stdout, &github_token),
            ))
        }
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            format_docker_error("docker pull icra edilə bilmədi", &e.to_string(), "", &github_token),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, StatusCode as HttpStatus};
    use axum::routing::{get, head};

    #[tokio::test]
    async fn test_version_format() {
        let Json(val) = get_version().await;
        assert_eq!(val["name"], "DeployMaster");
        assert!(!val["version"].as_str().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_check_ghcr_manifest_sends_accept_and_falls_back_to_anonymous() {
        let app = Router::new()
            .route(
                "/token",
                get(|headers: HeaderMap| async move {
                    if headers.get("authorization").is_some() {
                        return (HttpStatus::UNAUTHORIZED, Json(serde_json::json!({"errors": []})));
                    }
                    (HttpStatus::OK, Json(serde_json::json!({"token": "anon-tok"})))
                }),
            )
            .route(
                "/v2/kral14/server-repo-rust/manifests/v1.0.188",
                head(|headers: HeaderMap| async move {
                    let accept = headers
                        .get("accept")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if !accept.contains("application/vnd.oci.image.manifest.v1+json")
                        || !accept.contains("application/vnd.oci.image.index.v1+json")
                    {
                        return HttpStatus::NOT_FOUND;
                    }
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer anon-tok" {
                        HttpStatus::OK
                    } else {
                        HttpStatus::UNAUTHORIZED
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{}", addr);
        let client = reqwest::Client::new();

        let ok_anon = check_ghcr_manifest_exists(
            &client,
            &base,
            "kral14/server-repo-rust",
            "v1.0.188",
            "",
        )
        .await
        .unwrap();
        assert!(ok_anon);

        let stale_tok = format!("{}{}", "ghp_", "MockStaleTokenForUnitTest123456");
        let ok_stale_fallback = check_ghcr_manifest_exists(
            &client,
            &base,
            "kral14/server-repo-rust",
            "v1.0.188",
            &stale_tok,
        )
        .await
        .unwrap();
        assert!(ok_stale_fallback);

        let missing = check_ghcr_manifest_exists(
            &client,
            &base,
            "kral14/server-repo-rust",
            "v9.9.9",
            "",
        )
        .await
        .unwrap();
        assert!(!missing);

        handle.abort();
    }

    #[test]
    fn test_format_docker_error_masks_secret_and_preserves_stderr() {
        let secret = format!("{}{}", "ghp_", "SecretTokenForMaskTest12345");
        let raw_stderr = format!("Error response from daemon: denied with {}", secret);
        let msg = format_docker_error(
            "Docker pull xətası baş verdi",
            &raw_stderr,
            "",
            &secret,
        );
        assert!(msg.contains("Docker pull xətası baş verdi"));
        assert!(msg.contains("denied with"));
        assert!(!msg.contains(&secret));
    }

    #[test]
    fn test_updater_inspect_uses_image_and_preserves_locked_volume() {
        assert!(build_updater_inspect_format().contains("{{.Image}}"));
        assert!(!build_updater_inspect_format().contains("{{.Id}}"));
        let script = build_updater_script("sha256:abc", "3000", "ghcr.io/kral14/server-repo-rust:v1.0.188");
        assert!(script.contains("-v /data/masterdeploy:/app/data"));
        assert!(!script.contains("docker.sock"));
        assert!(script.contains("docker rmi -f sha256:abc"));
    }

    #[test]
    fn test_strict_semver_tag_validation() {
        assert!(is_strict_semver_tag("v1.0.192"));
        assert!(!is_strict_semver_tag("latest"));
        assert!(!is_strict_semver_tag("1.0.192"));
        assert!(!is_strict_semver_tag("v1.0.192-beta"));
        assert!(!is_strict_semver_tag("v1.0.192;id"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_host_updater_unix_socket_roundtrip() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        let sock_path = format!("/tmp/md_test_upd_{}.sock", uuid::Uuid::new_v4());
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (r, mut w) = stream.into_split();
            let mut line = String::new();
            BufReader::new(r).read_line(&mut line).await.unwrap();
            let v: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            let code = if v["auth"] == "ok-secret" && v["version"] == "v1.0.192" { 202 } else { 401 };
            let resp = serde_json::json!({"http_status": code, "body": {"accepted": code == 202}});
            w.write_all((resp.to_string() + "\n").as_bytes()).await.unwrap();
            w.flush().await.unwrap();
        });

        let (code, body) = send_host_updater_request(
            &sock_path,
            &serde_json::json!({"action": "update", "version": "v1.0.192", "auth": "ok-secret"}),
        )
        .await
        .unwrap();
        assert_eq!(code, 202);
        assert_eq!(body["accepted"], true);

        let _ = srv.await;
        let _ = std::fs::remove_file(&sock_path);
    }
}
