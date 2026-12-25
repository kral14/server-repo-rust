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
        .route("/local-ssh-key", get(get_local_ssh_key))
        .route("/backups", get(crate::backups::list).post(crate::backups::create))
}

pub fn settings_router() -> Router<AppState> {
    Router::new()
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

pub async fn trigger_system_update(
    State(state): State<AppState>,
    Json(payload): Json<UpdatePayload>
) -> Result<StatusCode, (StatusCode, String)> {
    let version = payload.version.trim().to_string();
    if let Err(e) = crate::utils::validate_version_tag(&version) {
        return Err((StatusCode::BAD_REQUEST, format!("Yolverilməz versiya formatı: {}", e)));
    }
    let image = format!("ghcr.io/kral14/server-repo-rust:{}", version);
    
    let token_row: Option<(String,)> = sqlx::query_as("SELECT value FROM settings WHERE key = 'github_token'")
        .fetch_optional(&state.db)
        .await
        .unwrap_or_default();
    
    let github_token = token_row.map(|r| r.0).unwrap_or_default();

    let mut check_success = false;
    
    if !github_token.is_empty() {
        let client = reqwest::Client::new();
        let token_url = "https://ghcr.io/token?scope=repository:kral14/server-repo-rust:pull";
        let token_res = client.get(token_url)
            .header("User-Agent", "DeployMaster")
            .send()
            .await;
            
        if let Ok(res) = token_res {
            #[derive(serde::Deserialize)]
            struct GhcrToken { token: String }
            if let Ok(token_obj) = res.json::<GhcrToken>().await {
                let manifest_url = format!("https://ghcr.io/v2/kral14/server-repo-rust/manifests/{}", version);
                let manifest_res = client.head(&manifest_url)
                    .header("User-Agent", "DeployMaster")
                    .header("Authorization", format!("Bearer {}", token_obj.token))
                    .send()
                    .await;
                    
                if let Ok(m_res) = manifest_res {
                    if m_res.status().is_success() {
                        check_success = true;
                    }
                }
            }
        }
    }
    
    if !check_success {
        let output = tokio::process::Command::new("docker")
            .args(["manifest", "inspect", &image])
            .output()
            .await;
            
        if let Ok(out) = output {
            if out.status.success() {
                check_success = true;
            }
        }
    }

    if !check_success {
        return Err((StatusCode::BAD_REQUEST, format!("'{}' versiyasına aid Docker imici GHCR reyestrində tapılmadı və ya hələ build olunur. Zəhmət olmasa 1-2 dəqiqə sonra yenidən cəhd edin.", version)));
    }

    let pull_res = tokio::process::Command::new("docker")
        .args(["pull", &image])
        .status()
        .await;

    match pull_res {
        Ok(status) if status.success() => {
            let inspect_output = tokio::process::Command::new("docker")
                .args(["inspect", "--format={{.Id}} {{range $p, $conf := .HostConfig.PortBindings}}{{(index $conf 0).HostPort}}{{end}}", "masterdeploy"])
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

            let script = if !current_image_id.is_empty() {
                format!(
                    "sleep 3 && docker stop masterdeploy && docker rm masterdeploy && (docker rmi -f {} || true) && docker run -d --name masterdeploy --restart always -p {}:3000 -v /data/masterdeploy:/app/data -v /var/run/docker.sock:/var/run/docker.sock -v ~/.ssh:/root/.ssh -e PORT=3000 '{}' && docker image prune -f",
                    current_image_id, host_port, image
                )
            } else {
                format!(
                    "sleep 3 && docker stop masterdeploy && docker rm masterdeploy && docker run -d --name masterdeploy --restart always -p {}:3000 -v /data/masterdeploy:/app/data -v /var/run/docker.sock:/var/run/docker.sock -v ~/.ssh:/root/.ssh -e PORT=3000 '{}' && docker image prune -f",
                    host_port, image
                )
            };

            let _ = std::process::Command::new("docker")
                .args(["run", "-d", "--rm", "--name", "masterdeploy-updater", "-v", "/var/run/docker.sock:/var/run/docker.sock", &image, "sh", "-c", &script])
                .spawn();

            Ok(StatusCode::OK)
        }
        _ => {
            Err((StatusCode::BAD_REQUEST, "Docker pull xətası baş verdi. Yenidən cəhd edin.".to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_version_format() {
        let Json(val) = get_version().await;
        assert_eq!(val["name"], "DeployMaster");
        assert!(!val["version"].as_str().unwrap().is_empty());
    }
}
