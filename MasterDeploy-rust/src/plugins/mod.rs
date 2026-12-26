pub mod postgres;
pub mod wireguard;

use axum::{
    routing::{get, post},
    Router,
    Json,
    extract::{State, Path as AxumPath},
    http::StatusCode,
};
use serde::{Serialize, Deserialize};
use crate::AppState;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub installed: bool,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port_conflicts: Option<Vec<u16>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress_step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub funnel_login_url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct GatewayProvisionRequest {
    pub mode: String,
    #[serde(default)]
    pub suffix: Option<String>,
}

pub fn validate_provision_request(req: &GatewayProvisionRequest) -> Result<(String, Option<String>), &'static str> {
    let mode = req.mode.trim().to_ascii_lowercase();
    if mode != "funnel" && mode != "direct" {
        return Err("Yolverilməz rejim (yalnız funnel və ya direct).");
    }
    let suffix = match req.suffix.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(raw) => {
            let clean = raw.to_ascii_lowercase();
            let valid_chars = clean
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
            if !valid_chars || !clean.contains('.') || clean.starts_with('.') || clean.ends_with('.') || clean.contains("..") || clean.len() > 200 {
                return Err("Yolverilməz suffix formatı (məs: example.sslip.io).");
            }
            Some(clean)
        }
    };
    Ok((mode, suffix))
}

async fn query_host_gateway_status() -> serde_json::Value {
    let sock = crate::system::HOST_UPDATER_SOCKET;
    if !std::path::Path::new(sock).exists() {
        return serde_json::json!({
            "state": "missing_helper",
            "runtime_state": "missing_helper",
            "step": "missing_helper",
            "message": "Host köməkçisi (mdupdate.service) quraşdırılmayıb. Təmiz VM-də install.sh icra edin (web konteynerə raw docker.sock verilmir).",
            "port_conflicts": [],
            "funnel_login_url": serde_json::Value::Null,
            "checks": { "host_helper": false }
        });
    }
    let secret = std::env::var("MD_UPDATE_SECRET").unwrap_or_default();
    if secret.trim().is_empty() {
        return serde_json::json!({
            "state": "missing_helper",
            "runtime_state": "missing_helper",
            "step": "missing_secret",
            "message": "MD_UPDATE_SECRET təyin edilməyib.",
            "port_conflicts": [],
            "checks": { "host_helper": false }
        });
    }
    let req = serde_json::json!({ "action": "gateway_status", "auth": secret.trim() });
    match crate::system::send_host_updater_request(sock, &req).await {
        Ok((200, body)) => body,
        Ok((_code, body)) => serde_json::json!({
            "state": "failed",
            "runtime_state": "failed",
            "step": "error",
            "message": body["error"].as_str().unwrap_or("Host köməkçi xətası."),
            "port_conflicts": [],
            "checks": { "host_helper": false }
        }),
        Err(err) => serde_json::json!({
            "state": "missing_helper",
            "runtime_state": "missing_helper",
            "step": "unreachable",
            "message": err,
            "port_conflicts": [],
            "checks": { "host_helper": false }
        }),
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .merge(wireguard::router())
        .route("/api/plugins", get(list_plugins))
        .route("/api/plugins/mastergateway/status", get(get_mastergateway_status))
        .route("/api/plugins/mastergateway/provision", post(provision_mastergateway))
        .route("/api/plugins/mastergateway/funnel-login", post(start_mastergateway_funnel_login))
        .route("/api/plugins/:id/servers", get(get_plugin_servers))
        .route("/api/plugins/:id/install", post(install_plugin))
        .route("/api/plugins/:id/uninstall", post(uninstall_plugin))
        .nest("/api/plugins/postgres", postgres::postgres_router())
}

async fn get_mastergateway_status() -> Json<serde_json::Value> {
    Json(query_host_gateway_status().await)
}

async fn provision_mastergateway(
    State(state): State<AppState>,
    Json(payload): Json<GatewayProvisionRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, String)> {
    let (mode, suffix) = validate_provision_request(&payload)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let sock = crate::system::HOST_UPDATER_SOCKET;
    if !std::path::Path::new(sock).exists() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Host köməkçisi (mdupdate.service) mövcud deyil. VM-də install.sh bootstrap icra edin.".to_string(),
        ));
    }
    let secret = std::env::var("MD_UPDATE_SECRET").unwrap_or_default();
    if secret.trim().is_empty() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "MD_UPDATE_SECRET təyin edilməyib.".to_string(),
        ));
    }
    let _ = crate::gateway::set_enabled(&state.db, true).await;
    let mut req = serde_json::json!({
        "action": "gateway_install",
        "mode": mode,
        "auth": secret.trim(),
    });
    if let Some(s) = suffix {
        req["suffix"] = serde_json::json!(s);
    }
    let (code, body) = crate::system::send_host_updater_request(sock, &req)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
    if status.is_success() {
        Ok((status, Json(body)))
    } else {
        let msg = body["error"]
            .as_str()
            .or_else(|| body["message"].as_str())
            .unwrap_or("Provisioning sorğusu rədd edildi.")
            .to_string();
        Err((status, msg))
    }
}

async fn start_mastergateway_funnel_login() -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let sock = crate::system::HOST_UPDATER_SOCKET;
    if !std::path::Path::new(sock).exists() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Host köməkçisi (mdupdate.service) mövcud deyil.".to_string(),
        ));
    }
    let secret = std::env::var("MD_UPDATE_SECRET").unwrap_or_default();
    if secret.trim().is_empty() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "MD_UPDATE_SECRET təyin edilməyib.".to_string(),
        ));
    }
    let req = serde_json::json!({ "action": "gateway_funnel_login", "auth": secret.trim() });
    let (code, body) = crate::system::send_host_updater_request(sock, &req)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
    if status.is_success() {
        Ok(Json(body))
    } else {
        Err((status, body["error"].as_str().unwrap_or("Tailscale girişi başlamadı.").to_string()))
    }
}

// Hansı serverlərdə bu pluginin quraşdırıldığını qaytarır
async fn get_plugin_servers(
    State(state): State<AppState>,
    AxumPath(plugin_id): AxumPath<String>,
) -> Result<Json<Vec<serde_json::Value>>, (StatusCode, String)> {
    let servers = sqlx::query_as::<_, (String, String, String)>(
        "SELECT s.id, s.name, s.ip FROM servers s"
    )
    .fetch_all(&state.db)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let installed_server_ids = sqlx::query_scalar::<_, String>(
        "SELECT server_id FROM server_plugins WHERE plugin_name = ? AND status = 'installed'"
    )
    .bind(&plugin_id)
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();

    let result = servers.into_iter().map(|(id, name, ip)| {
        let is_installed = installed_server_ids.contains(&id);
        serde_json::json!({
            "server_id": id,
            "server_name": name,
            "server_ip": ip,
            "installed": is_installed
        })
    }).collect();

    Ok(Json(result))
}

async fn list_plugins(State(state): State<AppState>) -> Result<Json<Vec<PluginInfo>>, (StatusCode, String)> {
    // Verilənlər bazasından modulların statusunu yoxlayırıq. 
    // Yoxdursa db-yə ilkin olaraq əlavə edirik.
    let _ = sqlx::query("CREATE TABLE IF NOT EXISTS plugins (id TEXT PRIMARY KEY, name TEXT, description TEXT, installed INTEGER, version TEXT)")
        .execute(&state.db)
        .await;

    let plugins_in_db = sqlx::query_as::<_, (String, String, String, i32, String)>("SELECT id, name, description, installed, version FROM plugins")
        .fetch_all(&state.db)
        .await
        .unwrap_or_default();

    let mut list = Vec::new();
    let has_postgres = plugins_in_db.iter().any(|p| p.0 == "postgres");

    if !has_postgres {
        let _ = sqlx::query("INSERT INTO plugins (id, name, description, installed, version) VALUES ('postgres', 'PostgreSQL Database Engine', 'Multi-tenant layihələr üçün avtomatik baza və təhlükəsizlik generatoru', 0, '16-alpine')")
            .execute(&state.db)
            .await;
        list.push(PluginInfo {
            id: "postgres".to_string(),
            name: "PostgreSQL Database Engine".to_string(),
            description: "Multi-tenant layihələr üçün avtomatik baza və təhlükəsizlik generatoru".to_string(),
            installed: false,
            version: "16-alpine".to_string(),
            runtime_state: None,
            status_message: None,
            checks: None,
            port_conflicts: None,
            progress_step: None,
            funnel_login_url: None,
        });
    }

    let gw_status = if plugins_in_db.iter().any(|p| p.0 == "mastergateway") {
        Some(query_host_gateway_status().await)
    } else {
        None
    };

    for p in plugins_in_db.into_iter().filter(|p| p.0 != "cloudflare") {
        let is_gw = p.0 == "mastergateway";
        let gw = if is_gw { gw_status.as_ref() } else { None };
        let runtime_state = gw.and_then(|v| {
            v["runtime_state"]
                .as_str()
                .or_else(|| v["state"].as_str())
                .map(str::to_string)
        });
        let status_message = gw.and_then(|v| v["message"].as_str().map(str::to_string));
        let checks = gw.and_then(|v| {
            if v["checks"].is_object() {
                Some(v["checks"].clone())
            } else {
                None
            }
        });
        let port_conflicts = gw.and_then(|v| {
            v["port_conflicts"].as_array().map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_u64().and_then(|n| u16::try_from(n).ok()))
                    .collect()
            })
        });
        let progress_step = gw.and_then(|v| v["step"].as_str().map(str::to_string));
        let funnel_login_url = gw.and_then(|v| v["funnel_login_url"].as_str().map(str::to_string));

        list.push(PluginInfo {
            id: p.0,
            name: p.1,
            description: p.2,
            installed: p.3 == 1,
            version: p.4,
            runtime_state,
            status_message,
            checks,
            port_conflicts,
            progress_step,
            funnel_login_url,
        });
    }

    Ok(Json(list))
}

async fn install_plugin(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    payload: Option<Json<crate::models::InstallServerPluginInput>>,
) -> Result<Json<bool>, (StatusCode, String)> {
    if id == "mastergateway" {
        if payload.is_some() {
            return Err((StatusCode::BAD_REQUEST, "Yalnız yerli quraşdırma mümkündür".into()));
        }
        return crate::gateway::set_enabled(&state.db, true)
            .await.map(|_| Json(true)).map_err(|(code,msg)| (code,msg.into()));
    }
    if id != "postgres" { return Err((StatusCode::NOT_FOUND, "Unknown plugin".into())); }
    // 1. Qlobal statusu yeniləyirik
    let _ = sqlx::query("UPDATE plugins SET installed = 1 WHERE id = ?")
        .bind(&id)
        .execute(&state.db)
        .await;

    // 2. Server-scoped quraşdırma
    if let Some(Json(input)) = payload {
        if input.install_all.unwrap_or(false) {
            // Bütün serverlərdə quraşdırırıq
            let server_ids: Vec<String> = sqlx::query_scalar("SELECT id FROM servers")
                .fetch_all(&state.db)
                .await
                .unwrap_or_default();

            for s_id in server_ids {
                let rec_id = uuid::Uuid::new_v4().to_string();
                let _ = sqlx::query(
                    "INSERT INTO server_plugins (id, server_id, plugin_name, status, config_json) \
                     VALUES (?, ?, ?, 'installed', ?) \
                     ON CONFLICT(server_id, plugin_name) DO UPDATE SET status = 'installed', updated_at = CURRENT_TIMESTAMP"
                )
                .bind(&rec_id)
                .bind(&s_id)
                .bind(&id)
                .bind(&input.config_json)
                .execute(&state.db)
                .await;

            }
            println!("[PLUGIN] Modul '{}' BÜTÜN serverlərdə aktiv edildi.", id);
        } else if let Some(server_id) = input.server_id {
            // Yalnız seçilmiş fərdi serverdə quraşdırırıq
            let rec_id = uuid::Uuid::new_v4().to_string();
            let _ = sqlx::query(
                "INSERT INTO server_plugins (id, server_id, plugin_name, status, config_json) \
                 VALUES (?, ?, ?, 'installed', ?) \
                 ON CONFLICT(server_id, plugin_name) DO UPDATE SET status = 'installed', updated_at = CURRENT_TIMESTAMP"
            )
            .bind(&rec_id)
            .bind(&server_id)
            .bind(&id)
            .bind(&input.config_json)
            .execute(&state.db)
            .await;

            println!("[PLUGIN] Modul '{}' server '{}' üçün aktiv edildi.", id, server_id);
        }
    }

    Ok(Json(true))
}

async fn uninstall_plugin(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    payload: Option<Json<crate::models::InstallServerPluginInput>>,
) -> Result<Json<bool>, (StatusCode, String)> {
    if id == "mastergateway" {
        if payload.is_some() {
            return Err((StatusCode::BAD_REQUEST, "Yalnız yerli quraşdırma mümkündür".into()));
        }
        return crate::gateway::set_enabled(&state.db, false)
            .await.map(|_| Json(true)).map_err(|(code,msg)| (code,msg.into()));
    }
    if let Some(Json(input)) = payload {
        if let Some(server_id) = input.server_id {
            // Yalnız həmin serverdən silirik
            let _ = sqlx::query("DELETE FROM server_plugins WHERE server_id = ? AND plugin_name = ?")
                .bind(&server_id)
                .bind(&id)
                .execute(&state.db)
                .await;
            println!("[PLUGIN] Modul '{}' server '{}' üçün ləğv edildi.", id, server_id);
            return Ok(Json(true));
        }
    }

    // Əgər server göstərilməyibsə, qlobal ləğv edirik
    sqlx::query("UPDATE plugins SET installed = 0 WHERE id = ?")
        .bind(&id)
        .execute(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let _ = sqlx::query("DELETE FROM server_plugins WHERE plugin_name = ?")
        .bind(&id)
        .execute(&state.db)
        .await;

    Ok(Json(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_provision_request_accepts_valid_inputs() {
        let (mode, suffix) = validate_provision_request(&GatewayProvisionRequest {
            mode: " Funnel ".to_string(),
            suffix: Some("".to_string()),
        })
        .unwrap();
        assert_eq!(mode, "funnel");
        assert_eq!(suffix, None);

        let (mode, suffix) = validate_provision_request(&GatewayProvisionRequest {
            mode: "direct".to_string(),
            suffix: Some("Example.SSLIP.io".to_string()),
        })
        .unwrap();
        assert_eq!(mode, "direct");
        assert_eq!(suffix.as_deref(), Some("example.sslip.io"));
    }

    #[test]
    fn validate_provision_request_rejects_invalid_mode_and_suffix() {
        assert!(validate_provision_request(&GatewayProvisionRequest {
            mode: "shell".to_string(),
            suffix: None,
        })
        .is_err());

        for bad in ["localhost", ".example.com", "example.com.", "a..b.com", "bad/host.com", "a b.com"] {
            assert!(
                validate_provision_request(&GatewayProvisionRequest {
                    mode: "direct".to_string(),
                    suffix: Some(bad.to_string()),
                })
                .is_err(),
                "expected error for suffix={bad}"
            );
        }
    }

    #[tokio::test]
    async fn query_host_gateway_status_reports_missing_helper_without_socket() {
        let status = query_host_gateway_status().await;
        assert!(
            matches!(status["runtime_state"].as_str(), Some("missing_helper") | Some("failed")),
            "unexpected status: {status}"
        );
        assert_eq!(status["checks"]["host_helper"].as_bool(), Some(false));
    }
}

