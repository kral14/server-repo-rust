use axum::{
    extract::{Path as AxumPath, State},
    http::StatusCode,
    routing::{get, post, put},
    Json, Router,
};
use uuid::Uuid;
use crate::models::{
    CreateServerInput, CreateSshKeyInput, Server, ServerHostKeyRecord, ServerResponse,
    SshKeyResponse, TrustHostKeyInput, UpdateServerInput, UpdateSshKeyInput,
    SERVER_RESPONSE_COLUMNS,
};
use crate::utils::add_activity_log_pro;
use crate::ssh;
use crate::AppState;

pub fn servers_router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_servers).post(create_server))
        .route("/:server_id", get(get_server).put(update_server).delete(delete_server))
        .route("/:server_id/stats", get(get_server_stats))
        .route("/:server_id/used-ports", get(get_server_used_ports))
        .route("/:server_id/setup", post(setup_server))
        .route("/:server_id/check", get(check_server_connection))
        .route("/:server_id/volumes", get(list_server_volumes))
        .route("/:server_id/volumes/:volume_name", post(delete_server_volume))
        .route("/:server_id/clean", post(clean_server))
        .route("/:server_id/host-key", get(get_server_host_key))
        .route("/:server_id/host-key/probe", post(probe_server_host_key_handler))
        .route("/:server_id/host-key/trust", post(trust_server_host_key_handler))
        .route("/:server_id/host-key/retrust", post(retrust_server_host_key_handler))
}

pub fn ssh_keys_router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_ssh_keys).post(create_ssh_key))
        .route("/:key_id", put(update_ssh_key).delete(delete_ssh_key))
        .route("/generate-rsa", post(generate_rsa_keypair))
}

pub async fn list_servers(State(state): State<AppState>) -> Result<Json<Vec<ServerResponse>>, (StatusCode, String)> {
    let has_hk = ssh::servers_has_host_key_columns(&state.db).await;
    let query = if has_hk {
        format!(
            "SELECT {} FROM servers ORDER BY created_at DESC",
            SERVER_RESPONSE_COLUMNS
        )
    } else {
        "SELECT id, name, ip, ssh_user, ssh_key_id, CAST(created_at AS TEXT) as created_at, CAST(updated_at AS TEXT) as updated_at FROM servers ORDER BY created_at DESC".to_string()
    };
    let mut servers = sqlx::query_as::<_, ServerResponse>(&query)
        .fetch_all(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !has_hk {
        for s in &mut servers {
            if s.host_key_status.is_empty() {
                s.host_key_status = if ssh::is_local_ip(&s.ip) { "local".to_string() } else { "unverified".to_string() };
            }
        }
    }
    Ok(Json(servers))
}

pub async fn create_server(State(state): State<AppState>, Json(input): Json<CreateServerInput>) -> Result<(StatusCode, Json<ServerResponse>), (StatusCode, String)> {
    let exists: Option<(String,)> = sqlx::query_as("SELECT id FROM servers WHERE ip = ?")
        .bind(&input.ip)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        
    if exists.is_some() {
        return Err((StatusCode::BAD_REQUEST, "Bu IP ünvanına malik server artıq mövcuddur!".to_string()));
    }

    let id = Uuid::new_v4().to_string();
    let ssh_key_content = if let Some(ref key_id) = input.ssh_key_id {
        if key_id.trim().is_empty() {
            input.ssh_key.clone()
        } else {
            let key_row: Option<(String,)> = sqlx::query_as("SELECT private_key FROM ssh_keys WHERE id = ?")
                .bind(key_id)
                .fetch_optional(&state.db)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            key_row.map(|(k,)| k).unwrap_or(input.ssh_key.clone())
        }
    } else {
        input.ssh_key.clone()
    };

    let host_key_status = if ssh::is_local_ip(&input.ip) {
        "local".to_string()
    } else {
        "unverified".to_string()
    };

    if ssh::servers_has_host_key_columns(&state.db).await {
        sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key, ssh_key_id, host_key_status) VALUES (?, ?, ?, ?, ?, ?, ?)")
            .bind(&id)
            .bind(&input.name)
            .bind(&input.ip)
            .bind(&input.ssh_user)
            .bind(&ssh_key_content)
            .bind(&input.ssh_key_id)
            .bind(&host_key_status)
            .execute(&state.db)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    } else {
        sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key, ssh_key_id) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(&id)
            .bind(&input.name)
            .bind(&input.ip)
            .bind(&input.ssh_user)
            .bind(&ssh_key_content)
            .bind(&input.ssh_key_id)
            .execute(&state.db)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    
    let server = ServerResponse {
        id,
        name: input.name,
        ip: input.ip,
        ssh_user: input.ssh_user,
        ssh_key_id: input.ssh_key_id,
        created_at: String::new(),
        updated_at: String::new(),
        host_key_status,
        host_key_algorithm: None,
        host_key_fingerprint: None,
        host_key_trusted_at: None,
        host_key_last_seen_at: None,
        host_key_mismatch_fingerprint: None,
        host_key_mismatch_algorithm: None,
    };
    Ok((StatusCode::CREATED, Json(server)))
}

pub async fn get_server(State(state): State<AppState>, AxumPath(server_id): AxumPath<String>) -> Result<Json<ServerResponse>, (StatusCode, String)> {
    let has_hk = ssh::servers_has_host_key_columns(&state.db).await;
    let query = if has_hk {
        format!("SELECT {} FROM servers WHERE id = ?", SERVER_RESPONSE_COLUMNS)
    } else {
        "SELECT id, name, ip, ssh_user, ssh_key_id, CAST(created_at AS TEXT) as created_at, CAST(updated_at AS TEXT) as updated_at FROM servers WHERE id = ?".to_string()
    };
    let mut server = sqlx::query_as::<_, ServerResponse>(&query)
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Server not found".to_string()))?;
    if !has_hk && server.host_key_status.is_empty() {
        server.host_key_status = if ssh::is_local_ip(&server.ip) { "local".to_string() } else { "unverified".to_string() };
    }
    Ok(Json(server))
}

pub async fn update_server(
    State(state): State<AppState>,
    AxumPath(server_id): AxumPath<String>,
    Json(input): Json<UpdateServerInput>,
) -> Result<Json<bool>, (StatusCode, String)> {
    let exists: Option<(String,)> = sqlx::query_as("SELECT id FROM servers WHERE ip = ? AND id != ?")
        .bind(&input.ip)
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        
    if exists.is_some() {
        return Err((StatusCode::BAD_REQUEST, "Bu IP ünvanına malik server artıq mövcuddur!".to_string()));
    }

    let existing: Option<(String, String)> = sqlx::query_as("SELECT ssh_key, ip FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let (old_key, old_ip) = existing.ok_or((StatusCode::NOT_FOUND, "Server tapılmadı".to_string()))?;

    let ssh_key_content = if let Some(ref key_id) = input.ssh_key_id {
        if key_id.trim().is_empty() {
            if input.ssh_key.trim().is_empty() { old_key } else { input.ssh_key.clone() }
        } else {
            let key_row: Option<(String,)> = sqlx::query_as("SELECT private_key FROM ssh_keys WHERE id = ?")
                .bind(key_id)
                .fetch_optional(&state.db)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            key_row.map(|(k,)| k).unwrap_or_else(|| if input.ssh_key.trim().is_empty() { old_key } else { input.ssh_key.clone() })
        }
    } else if input.ssh_key.trim().is_empty() {
        old_key
    } else {
        input.ssh_key.clone()
    };

    if old_ip.trim() != input.ip.trim() && ssh::servers_has_host_key_columns(&state.db).await {
        let new_hk_status = if ssh::is_local_ip(&input.ip) { "local" } else { "unverified" };
        sqlx::query(
            "UPDATE servers SET name = ?, ip = ?, ssh_user = ?, ssh_key = ?, ssh_key_id = ?, \
             host_key_status = ?, host_key_algorithm = NULL, host_key_fingerprint = NULL, host_key_public = NULL, \
             host_key_trusted_at = NULL, host_key_mismatch_fingerprint = NULL, host_key_mismatch_algorithm = NULL, host_key_mismatch_public = NULL, \
             updated_at = CURRENT_TIMESTAMP WHERE id = ?"
        )
        .bind(&input.name)
        .bind(&input.ip)
        .bind(&input.ssh_user)
        .bind(&ssh_key_content)
        .bind(&input.ssh_key_id)
        .bind(new_hk_status)
        .bind(&server_id)
        .execute(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    } else {
        sqlx::query("UPDATE servers SET name = ?, ip = ?, ssh_user = ?, ssh_key = ?, ssh_key_id = ?, updated_at = CURRENT_TIMESTAMP WHERE id = ?")
            .bind(&input.name)
            .bind(&input.ip)
            .bind(&input.ssh_user)
            .bind(&ssh_key_content)
            .bind(&input.ssh_key_id)
            .bind(&server_id)
            .execute(&state.db)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    Ok(Json(true))
}

// UpdateSshKeyInput is imported from crate::models

pub async fn update_ssh_key(
    State(state): State<AppState>,
    AxumPath(key_id): AxumPath<String>,
    Json(input): Json<UpdateSshKeyInput>,
) -> Result<Json<bool>, (StatusCode, String)> {
    if let Some(ref pk) = input.private_key {
        if !pk.trim().is_empty() {
            sqlx::query("UPDATE ssh_keys SET name = ?, description = ?, private_key = ? WHERE id = ?")
                .bind(&input.name)
                .bind(&input.description)
                .bind(pk)
                .bind(&key_id)
                .execute(&state.db)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            return Ok(Json(true));
        }
    }

    sqlx::query("UPDATE ssh_keys SET name = ?, description = ? WHERE id = ?")
        .bind(&input.name)
        .bind(&input.description)
        .bind(&key_id)
        .execute(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(true))
}

pub async fn list_ssh_keys(State(state): State<AppState>) -> Result<Json<Vec<SshKeyResponse>>, (StatusCode, String)> {
    let keys = sqlx::query_as::<_, SshKeyResponse>(
        "SELECT k.id, k.name, k.description, CAST(k.created_at AS TEXT) as created_at, \
         (SELECT GROUP_CONCAT(s.name || ' (' || s.ip || ')', ', ') FROM servers s WHERE s.ssh_key_id = k.id) as used_servers \
         FROM ssh_keys k ORDER BY k.created_at DESC"
    )
    .fetch_all(&state.db)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(keys))
}

pub async fn create_ssh_key(
    State(state): State<AppState>,
    Json(input): Json<CreateSshKeyInput>,
) -> Result<(StatusCode, Json<SshKeyResponse>), (StatusCode, String)> {
    let id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO ssh_keys (id, name, description, private_key) VALUES (?, ?, ?, ?)")
        .bind(&id)
        .bind(&input.name)
        .bind(&input.description)
        .bind(&input.private_key)
        .execute(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let key = SshKeyResponse {
        id,
        name: input.name,
        description: input.description,
        created_at: String::new(),
        used_servers: None,
    };

    Ok((StatusCode::CREATED, Json(key)))
}

pub async fn delete_ssh_key(
    State(state): State<AppState>,
    AxumPath(key_id): AxumPath<String>,
) -> Result<Json<bool>, (StatusCode, String)> {
    let in_use: Option<(String, String)> = sqlx::query_as("SELECT name, ip FROM servers WHERE ssh_key_id = ? LIMIT 1")
        .bind(&key_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if let Some((server_name, server_ip)) = in_use {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Bu açar silinə bilməz, çünki '{}' ({}) serveri tərəfindən istifadə olunur!", server_name, server_ip)
        ));
    }

    sqlx::query("DELETE FROM ssh_keys WHERE id = ?")
        .bind(&key_id)
        .execute(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(true))
}

pub async fn delete_server(State(state): State<AppState>, AxumPath(server_id): AxumPath<String>) -> Result<Json<bool>, (StatusCode, String)> {
    let mut tx = crate::db::ImmediateTx::begin(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let server_name = sqlx::query_scalar::<_, String>("SELECT name FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(tx.conn())
        .await
        .unwrap_or_default()
        .unwrap_or_else(|| "Naməlum".to_string());

    sqlx::query("DELETE FROM deployments WHERE application_id IN (SELECT id FROM applications WHERE server_id = ?)")
        .bind(&server_id)
        .execute(tx.conn())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    sqlx::query("DELETE FROM applications WHERE server_id = ?")
        .bind(&server_id)
        .execute(tx.conn())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    sqlx::query("DELETE FROM servers WHERE id = ?")
        .bind(&server_id)
        .execute(tx.conn())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    tx.commit().await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    state.status_probe.remove_server(&server_id).await;
    let cancelled_dep_ids = state.deploy_queue.cancel_server(&server_id).await;
    for cid in cancelled_dep_ids {
        let _ = state.executor.signal_cancellation(&cid).await;
    }

    add_activity_log_pro(&state.db, &format!("Server silindi: '{}'", server_name), "warning", Some("Servers"), Some("admin"), Some(&server_id), None).await;
    Ok(Json(true))
}

pub async fn get_server_stats(
    State(state): State<AppState>,
    AxumPath(server_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let server = match sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
    {
        Ok(Some(s)) => s,
        _ => {
            return Ok(Json(serde_json::json!({
                "total_ram_mb": 0, "used_ram_mb": 0, "ram_percent": 0,
                "total_swap_mb": 0, "used_swap_mb": 0, "swap_percent": 0,
                "cores": 0, "cpu_percent": 0,
                "disk_total": "--", "disk_used": "--", "disk_free": "--", "disk_percent": 0,
                "containers": {}
            })));
        }
    };

    let cmd = "free -m | awk '/Mem:/{print $2,$3} /Swap:/{print $2,$3}'; nproc; df -h / | awk 'NR==2{print $2,$3,$4,$5}'; top -bn1 2>/dev/null | grep 'Cpu(s)' | awk '{print $2+$4}' || echo '0'; echo '---'; sudo docker stats --no-stream --format '{{.Name}} {{.CPUPerc}} {{.MemUsage}}' 2>/dev/null || true";

    let mut result_str = String::new();
    let mut cmd_ok = false;
    for attempt in 0..2 {
        match ssh::execute_server_command(
            &state.db,
            &state.executor,
            &server,
            cmd,
            std::time::Duration::from_secs(6),
        )
        .await
        {
            Ok((0, stdout, _)) => {
                result_str = stdout;
                cmd_ok = true;
                break;
            }
            Err(e) if e.contains("SSH_HOST_KEY_") => {
                break;
            }
            _ => {
                if attempt == 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                }
            }
        }
    }

    if !cmd_ok {
        return Ok(Json(serde_json::json!({
            "total_ram_mb": 0, "used_ram_mb": 0, "ram_percent": 0,
            "total_swap_mb": 0, "used_swap_mb": 0, "swap_percent": 0,
            "cores": 0, "cpu_percent": 0,
            "disk_total": "--", "disk_used": "--", "disk_free": "--", "disk_percent": 0,
            "containers": {}
        })));
    }
    let sections: Vec<&str> = result_str.split("---").collect();

    let mut total_ram_mb: u64 = 0;
    let mut used_ram_mb: u64 = 0;
    let mut ram_percent: f64 = 0.0;

    let mut total_swap_mb: u64 = 0;
    let mut used_swap_mb: u64 = 0;
    let mut swap_percent: f64 = 0.0;

    let mut cores: u64 = 1;
    let mut cpu_percent: f64 = 0.0;

    let mut disk_total = String::from("--");
    let mut disk_used = String::from("--");
    let mut disk_free = String::from("--");
    let mut disk_percent: f64 = 0.0;

    let mut containers = serde_json::json!({});

    if let Some(sys_section) = sections.get(0) {
        let lines: Vec<&str> = sys_section.trim().lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
        
        if let Some(mem_line) = lines.get(0) {
            let parts: Vec<&str> = mem_line.split_whitespace().collect();
            if parts.len() >= 2 {
                total_ram_mb = parts[0].parse::<u64>().unwrap_or(0);
                used_ram_mb = parts[1].parse::<u64>().unwrap_or(0);
                if total_ram_mb > 0 {
                    ram_percent = ((used_ram_mb as f64) / (total_ram_mb as f64) * 100.0).round();
                }
            }
        }

        if let Some(swap_line) = lines.get(1) {
            let parts: Vec<&str> = swap_line.split_whitespace().collect();
            if parts.len() >= 2 {
                total_swap_mb = parts[0].parse::<u64>().unwrap_or(0);
                used_swap_mb = parts[1].parse::<u64>().unwrap_or(0);
                if total_swap_mb > 0 {
                    swap_percent = ((used_swap_mb as f64) / (total_swap_mb as f64) * 100.0).round();
                }
            }
        }

        if let Some(cores_line) = lines.get(2) {
            cores = cores_line.parse::<u64>().unwrap_or(1);
        }

        if let Some(df_line) = lines.get(3) {
            let parts: Vec<&str> = df_line.split_whitespace().collect();
            if parts.len() >= 4 {
                disk_total = parts[0].to_string();
                disk_used = parts[1].to_string();
                disk_free = parts[2].to_string();
                let pct_str = parts[3].trim_end_matches('%');
                disk_percent = pct_str.parse::<f64>().unwrap_or(0.0);
            }
        }

        if let Some(cpu_line) = lines.get(4) {
            cpu_percent = cpu_line.parse::<f64>().unwrap_or(0.0);
        }
    }

    if let Some(docker_section) = sections.get(1) {
        let mut container_map = serde_json::Map::new();
        for line in docker_section.trim().lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 {
                let name = parts[0].to_string();
                let cpu = parts[1].to_string();
                let mem = parts[2].to_string();
                container_map.insert(name, serde_json::json!({
                    "cpu": cpu,
                    "memory": mem
                }));
            }
        }
        containers = serde_json::Value::Object(container_map);
    }

    let stats = serde_json::json!({
        "total_ram_mb": total_ram_mb,
        "used_ram_mb": used_ram_mb,
        "ram_percent": ram_percent,
        "total_swap_mb": total_swap_mb,
        "used_swap_mb": used_swap_mb,
        "swap_percent": swap_percent,
        "cores": cores,
        "cpu_percent": cpu_percent,
        "disk_total": disk_total,
        "disk_used": disk_used,
        "disk_free": disk_free,
        "disk_percent": disk_percent,
        "containers": containers
    });
    Ok(Json(stats))
}

pub async fn check_server_connection(
    State(state): State<AppState>,
    AxumPath(server_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Server not found".to_string()))?;

    let cmd = "echo 'OK'";
    match ssh::execute_server_command(
        &state.db,
        &state.executor,
        &server,
        cmd,
        std::time::Duration::from_secs(5),
    )
    .await
    {
        Ok((0, _, _)) => {
            if !ssh::is_local_server(&server) {
                let _ = sqlx::query("UPDATE servers SET host_key_last_seen_at = CURRENT_TIMESTAMP WHERE id = ?")
                    .bind(&server_id)
                    .execute(&state.db)
                    .await;
            }
            Ok(Json(serde_json::json!({
                "success": true,
                "message": "Connection successful!"
            })))
        }
        Ok((_code, out_msg, err_msg)) => {
            let full_err = format!("{}\n{}", out_msg, err_msg).trim().to_string();
            Ok(Json(serde_json::json!({
                "success": false,
                "error": if full_err.is_empty() { "SSH connection failed without stdout/stderr".to_string() } else { full_err }
            })))
        }
        Err(e) => {
            let host_key_error_code = if e.contains("SSH_HOST_KEY_MISMATCH") {
                Some("SSH_HOST_KEY_MISMATCH")
            } else if e.contains("SSH_HOST_KEY_UNVERIFIED") {
                Some("SSH_HOST_KEY_UNVERIFIED")
            } else {
                None
            };
            Ok(Json(serde_json::json!({
                "success": false,
                "error": e,
                "host_key_error_code": host_key_error_code
            })))
        }
    }
}

pub async fn list_server_volumes(
    State(state): State<AppState>,
    AxumPath(server_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Server not found".to_string()))?;

    let unix_cmd = "sudo docker volume ls --format '{{.Name}} {{.Driver}}' && echo '---' && \
               sudo docker ps -a --format '{{.Names}}' | xargs -I {} sh -c 'echo -n \"{} \"; sudo docker inspect --format \"{{range .Mounts}}{{.Name}} {{end}}\" {}' && echo '---' && \
               sudo docker system df -v | awk '/VOLUME NAME/{flag=1;next}/^$/{flag=0}flag{print $1,$3}' && echo '---' && \
               df -h / | awk 'NR==2 {print $2,$4,$5}' && echo '---' && \
               sudo docker ps -a --size --format '{{.Names}}:::{{.Size}}'";

    let cmd = if ssh::is_local_server(&server) && cfg!(target_os = "windows") {
        "docker volume ls --format '{{.Name}} {{.Driver}}'; echo '---'; docker ps -a --format '{{.Names}}' | foreach { $name = $_; $mounts = (docker inspect --format '{{range .Mounts}}{{.Name}} {{end}}' $name); echo \"$name mounted: $mounts\" }; echo '---'; docker volume ls --format '{{.Name}}' | foreach { echo \"$_ 0B\" }"
    } else {
        unix_cmd
    };

    let (code, result_str, err) = ssh::execute_server_command(
        &state.db,
        &state.executor,
        &server,
        cmd,
        std::time::Duration::from_secs(25),
    )
    .await
    .map_err(|e| (StatusCode::GATEWAY_TIMEOUT, e))?;

    if code != 0 {
        return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("Docker volumları oxunarkən xəta: {}\n{}", result_str, err)));
    }

    let sections: Vec<&str> = result_str.split("---").collect();

    let mut volumes_map = std::collections::HashMap::new();
    if let Some(vol_section) = sections.get(0) {
        for line in vol_section.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 1 {
                let name = parts[0].to_string();
                let driver = parts.get(1).unwrap_or(&"local").to_string();
                volumes_map.insert(name.clone(), serde_json::json!({
                    "name": name,
                    "driver": driver,
                    "size": "0B",
                    "containers": Vec::<String>::new()
                }));
            }
        }
    }

    if let Some(mount_section) = sections.get(1) {
        for line in mount_section.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 {
                let container_name = parts[0].to_string();
                for vol_name in &parts[1..] {
                    if let Some(vol_val) = volumes_map.get_mut(*vol_name) {
                        if let Some(arr) = vol_val.get_mut("containers").and_then(|c| c.as_array_mut()) {
                            arr.push(serde_json::json!(container_name));
                        }
                    }
                }
            }
        }
    }

    if let Some(size_section) = sections.get(2) {
        for line in size_section.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 {
                let name = parts[0];
                let size = parts[1];
                if let Some(vol_val) = volumes_map.get_mut(name) {
                    if let Some(obj) = vol_val.as_object_mut() {
                        obj.insert("size".to_string(), serde_json::json!(size));
                    }
                }
            }
        }
    }

    let mut total_disk = "Unknown".to_string();
    let mut free_disk = "Unknown".to_string();
    let mut used_percent = "Unknown".to_string();

    if let Some(disk_section) = sections.get(3) {
        let parts: Vec<&str> = disk_section.trim().split_whitespace().collect();
        if parts.len() >= 3 {
            total_disk = parts[0].to_string();
            free_disk = parts[1].to_string();
            used_percent = parts[2].to_string();
        }
    }

    let mut containers_list = Vec::new();
    if let Some(containers_section) = sections.get(4) {
        for line in containers_section.lines() {
            let parts: Vec<&str> = line.split(":::").collect();
            if parts.len() >= 2 {
                let name = parts[0].to_string();
                let size = parts[1].to_string();
                containers_list.push(serde_json::json!({
                    "name": name,
                    "size": size
                }));
            }
        }
    }

    let volumes_list: Vec<serde_json::Value> = volumes_map.into_values().collect();
    Ok(Json(serde_json::json!({
        "volumes": volumes_list,
        "containers": containers_list,
        "disk": {
            "total": total_disk,
            "free": free_disk,
            "used_percent": used_percent
        }
    })))
}

pub async fn delete_server_volume(
    State(state): State<AppState>,
    AxumPath((server_id, volume_name)): AxumPath<(String, String)>,
) -> Result<Json<bool>, (StatusCode, String)> {
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Server not found".to_string()))?;

    let cmd = format!("sudo docker volume rm {}", crate::utils::shell_escape(&volume_name));
    let (code, _out, err) = ssh::execute_server_command(
        &state.db,
        &state.executor,
        &server,
        &cmd,
        std::time::Duration::from_secs(25),
    )
    .await
    .map_err(|e| (StatusCode::GATEWAY_TIMEOUT, e))?;

    if code != 0 {
        return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("Volumu silmək mümkün olmadı (Bəlkə hansısa konteyner hələ də istifadə edir?): {}", err)));
    }

    Ok(Json(true))
}

#[derive(serde::Deserialize)]
pub struct CleanServerOptions {
    pub clean_docker_cache: Option<bool>,
    pub clean_apt_logs: Option<bool>,
    pub clean_db_deployments: Option<bool>,
    pub autoclean_days: Option<i32>,
}

pub async fn clean_server(
    State(state): State<AppState>,
    AxumPath(server_id): AxumPath<String>,
    Json(options): Json<CleanServerOptions>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Server tapılmadı".to_string()))?;

    let clean_docker = options.clean_docker_cache.unwrap_or(true);
    let clean_system = options.clean_apt_logs.unwrap_or(true);
    let clean_db = options.clean_db_deployments.unwrap_or(true);
    let days = options.autoclean_days.unwrap_or(30);

    // 1. Verilənlər bazasındakı köhnə deployment qeydlərini təmizləyirik (əgər seçilibsə)
    let mut db_deleted: u64 = 0;
    if clean_db {
        let q = format!("DELETE FROM deployments WHERE server_id = ? AND created_at < datetime('now', '-{} days')", days);
        if let Ok(res) = sqlx::query(&q).bind(&server_id).execute(&state.db).await {
            db_deleted = res.rows_affected();
        }
    }

    // 2. Serverdə icra olunacaq təmizləmə skriptini formalaşdırırıq
    let mut commands: Vec<String> = Vec::new();
    commands.push("echo '[BAŞLADI] Serverin dərindən təmizlənməsi prosesi başladıldı...'".to_string());
    commands.push("echo '========================================'".to_string());

    if clean_docker {
        commands.push("echo '[1/4] 🐳 İstifadə olunmayan Docker obyektləri, konteynerlər və şəbəkələr silinir...'".to_string());
        commands.push("sudo docker system prune -af --volumes 2>&1 || true".to_string());
        commands.push("echo '[2/4] 📦 Docker Buildx və Builder keşləri təmizlənir...'".to_string());
        commands.push("sudo docker builder prune -af 2>&1 || true".to_string());
    }

    if clean_system {
        commands.push("echo '[3/4] 📜 Sistem jurnalları (journalctl) və köhnə sistem loqları təmizlənir...'".to_string());
        commands.push("sudo journalctl --vacuum-time=2d 2>&1 || true".to_string());
        commands.push("sudo find /var/log -type f -name '*.gz' -o -name '*.1' -delete 2>&1 || true".to_string());
        commands.push("echo '[4/4] 🧹 Apt/paket keşi və istifadə olunmayan asılılıqlar təmizlənir...'".to_string());
        commands.push("sudo apt-get clean 2>&1 || true".to_string());
        commands.push("sudo apt-get autoremove -y 2>&1 || true".to_string());
        commands.push("sudo rm -rf /tmp/* /var/tmp/* 2>&1 || true".to_string());
    }

    commands.push("echo '========================================'".to_string());
    commands.push("echo '[TAMAMLANDI] Bütün lazımsız fayllar və keşlər uğurla təmizləndi! ✅'".to_string());

    let final_script = commands.join("\n");

    let logs = match ssh::execute_server_command(
        &state.db,
        &state.executor,
        &server,
        &final_script,
        std::time::Duration::from_secs(60),
    )
    .await
    {
        Ok((_code, stdout, stderr)) => {
            if stderr.is_empty() { stdout } else { format!("{}\n{}", stdout, stderr) }
        }
        Err(e) => format!("[XƏTA] Təmizləmə əməliyyatı xətası: {}", e),
    };

    add_activity_log_pro(
        &state.db,
        &format!("'{}' serverində əl ilə dərindən təmizləmə icra edildi ({} DB qeydi silindi).", server.name, db_deleted),
        "info",
        Some("Servers"),
        Some("admin"),
        Some(&server.id),
        None
    ).await;

    Ok(Json(serde_json::json!({
        "success": true,
        "logs": logs,
        "db_deleted": db_deleted
    })))
}

pub async fn generate_rsa_keypair() -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (private_key, public_key) = ssh::generate_rsa_keypair_content_async()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(serde_json::json!({
        "private_key": private_key,
        "public_key": public_key
    })))
}

pub async fn setup_server(
    State(state): State<AppState>,
    AxumPath(server_id): AxumPath<String>,
) -> Result<Json<bool>, (StatusCode, String)> {
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Server not found".to_string()))?;

    let cmd = "
        if [ ! -f /swapfile ]; then
            sudo fallocate -l 2G /swapfile || sudo dd if=/dev/zero of=/swapfile bs=1M count=2048;
            sudo chmod 600 /swapfile;
            sudo mkswap /swapfile;
            sudo swapon /swapfile;
            grep -q '/swapfile' /etc/fstab || echo '/swapfile none swap sw 0 0' | sudo tee -a /etc/fstab;
        fi;
        sudo sysctl vm.swappiness=10;
        grep -q 'vm.swappiness=10' /etc/sysctl.conf || echo 'vm.swappiness=10' | sudo tee -a /etc/sysctl.conf;
        if ! command -v docker > /dev/null 2>&1; then 
            curl -fsSL https://get.docker.com -o get-docker.sh; 
            sudo sh get-docker.sh; 
            sudo systemctl enable docker; 
            sudo systemctl start docker; 
        fi;
        if ! command -v git > /dev/null 2>&1; then
            sudo apt-get update && sudo apt-get install -y git;
        fi;
        if ! command -v node > /dev/null 2>&1; then
            sudo apt-get update && sudo apt-get install -y ca-certificates curl gnupg;
            sudo mkdir -p /etc/apt/keyrings;
            curl -fsSL https://deb.nodesource.com/gpgkey/nodesource-repo.gpg.key | sudo gpg --dearmor -o /etc/apt/keyrings/nodesource.gpg || true;
            echo \"deb [signed-by=/etc/apt/keyrings/nodesource.gpg] https://deb.nodesource.com/node_20.x nodistro main\" | sudo tee /etc/apt/sources.list.d/nodesource.list;
            sudo apt-get update && sudo apt-get install -y nodejs;
        fi;
        sudo mkdir -p /data/masterdeploy/apps;
        sudo chown -R $USER:$USER /data/masterdeploy;
        echo 'Setup Complete';
    ";

    let (code, _out, err) = ssh::execute_server_command(
        &state.db,
        &state.executor,
        &server,
        cmd,
        std::time::Duration::from_secs(120),
    )
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to execute setup: {}", e)))?;

    if code == 0 {
        Ok(Json(true))
    } else {
        Err((StatusCode::INTERNAL_SERVER_ERROR, format!("SSH command failed: {}", err)))
    }
}

#[derive(serde::Serialize)]
pub struct PortInfo {
    pub port: u16,
    pub name: String,
}

#[derive(serde::Serialize)]
pub struct UsedPortsResponse {
    pub ports: Vec<PortInfo>,
    pub suggested_port: u16,
}

pub async fn get_server_used_ports(
    State(state): State<AppState>,
    AxumPath(server_id): AxumPath<String>,
) -> Result<Json<UsedPortsResponse>, (StatusCode, String)> {
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Server tapılmadı".to_string()))?;

    let cmd = "sudo docker ps --format '{{.Names}}\t{{.Ports}}' 2>/dev/null || docker ps --format '{{.Names}}\t{{.Ports}}'";
    let output_res = ssh::execute_server_command(
        &state.db,
        &state.executor,
        &server,
        cmd,
        std::time::Duration::from_secs(10),
    )
    .await;

    let mut ports: Vec<PortInfo> = Vec::new();
    let mut occupied_set = std::collections::HashSet::new();

    if let Ok((0, text, _err)) = output_res {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let parts: Vec<&str> = trimmed.split('\t').collect();
            let container_name = parts[0].trim();
            let ports_str = if parts.len() > 1 { parts[1] } else { "" };

            for segment in ports_str.split(',') {
                if let Some(arrow_idx) = segment.find("->") {
                    let host_part = &segment[..arrow_idx];
                    if let Some(colon_idx) = host_part.rfind(':') {
                        let port_str = &host_part[colon_idx + 1..].trim();
                        if let Ok(port_num) = port_str.parse::<u16>() {
                            if !occupied_set.contains(&port_num) {
                                occupied_set.insert(port_num);
                                ports.push(PortInfo {
                                    port: port_num,
                                    name: container_name.to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    let mut candidate: u16 = 8080;
    while candidate < 9999 {
        if !occupied_set.contains(&candidate) {
            break;
        }
        candidate += 1;
    }

    Ok(Json(UsedPortsResponse {
        ports,
        suggested_port: candidate,
    }))
}

pub async fn get_server_host_key(
    State(state): State<AppState>,
    AxumPath(server_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Server tapılmadı".to_string()))?;

    let rec = sqlx::query_as::<_, ServerHostKeyRecord>(
        "SELECT COALESCE(host_key_status, 'unverified') as host_key_status, \
         host_key_algorithm, host_key_fingerprint, host_key_public, \
         CAST(host_key_trusted_at AS TEXT) as host_key_trusted_at, \
         CAST(host_key_last_seen_at AS TEXT) as host_key_last_seen_at, \
         host_key_mismatch_fingerprint, host_key_mismatch_algorithm, host_key_mismatch_public \
         FROM servers WHERE id = ?"
    )
    .bind(&server_id)
    .fetch_one(&state.db)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(serde_json::json!({
        "server_id": server.id,
        "ip": server.ip,
        "is_local": ssh::is_local_server(&server),
        "host_key_status": rec.host_key_status,
        "algorithm": rec.host_key_algorithm,
        "fingerprint": rec.host_key_fingerprint,
        "trusted_at": rec.host_key_trusted_at,
        "last_seen_at": rec.host_key_last_seen_at,
        "mismatch_fingerprint": rec.host_key_mismatch_fingerprint,
        "mismatch_algorithm": rec.host_key_mismatch_algorithm
    })))
}

pub async fn probe_server_host_key_handler(
    State(state): State<AppState>,
    AxumPath(server_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Server tapılmadı".to_string()))?;

    if ssh::is_local_server(&server) {
        return Ok(Json(serde_json::json!({
            "is_local": true,
            "host_key_status": "local",
            "message": "Yerli server (local) üçün SSH host açarı tələb olunmur."
        })));
    }

    let rec = sqlx::query_as::<_, ServerHostKeyRecord>(
        "SELECT COALESCE(host_key_status, 'unverified') as host_key_status, \
         host_key_algorithm, host_key_fingerprint, host_key_public, \
         CAST(host_key_trusted_at AS TEXT) as host_key_trusted_at, \
         CAST(host_key_last_seen_at AS TEXT) as host_key_last_seen_at, \
         host_key_mismatch_fingerprint, host_key_mismatch_algorithm, host_key_mismatch_public \
         FROM servers WHERE id = ?"
    )
    .bind(&server_id)
    .fetch_one(&state.db)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let probed = ssh::probe_server_host_key(&server.ip, std::time::Duration::from_secs(8))
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;

    // QAYDA: ssh-keyscan TƏKBAŞINA heç vaxt serveri 'trusted' ETMİR!
    let (effective_status, changed) = if rec.host_key_status == "trusted" {
        if let Some(ref saved_fp) = rec.host_key_fingerprint {
            if saved_fp != &probed.fingerprint {
                let _ = sqlx::query(
                    "UPDATE servers SET host_key_status = 'mismatch', host_key_mismatch_fingerprint = ?, host_key_mismatch_algorithm = ?, host_key_mismatch_public = ?, updated_at = CURRENT_TIMESTAMP WHERE id = ?"
                )
                .bind(&probed.fingerprint)
                .bind(&probed.algorithm)
                .bind(&probed.public_key)
                .bind(&server_id)
                .execute(&state.db)
                .await;
                add_activity_log_pro(
                    &state.db,
                    &format!(
                        "TƏHLÜKƏSİZLİK: '{}' ({}) serverinin açarı dəyişib! Köhnə: {}, Yeni: {}",
                        server.name, server.ip, saved_fp, probed.fingerprint
                    ),
                    "error",
                    Some("Security"),
                    Some(&server.ip),
                    None,
                    None,
                )
                .await;
                ("mismatch".to_string(), true)
            } else {
                ("trusted".to_string(), false)
            }
        } else {
            (rec.host_key_status.clone(), false)
        }
    } else if rec.host_key_status == "mismatch" {
        let _ = sqlx::query(
            "UPDATE servers SET host_key_mismatch_fingerprint = ?, host_key_mismatch_algorithm = ?, host_key_mismatch_public = ?, updated_at = CURRENT_TIMESTAMP WHERE id = ?"
        )
        .bind(&probed.fingerprint)
        .bind(&probed.algorithm)
        .bind(&probed.public_key)
        .bind(&server_id)
        .execute(&state.db)
        .await;
        ("mismatch".to_string(), true)
    } else {
        ("unverified".to_string(), false)
    };

    Ok(Json(serde_json::json!({
        "server_id": server.id,
        "ip": server.ip,
        "host_key_status": effective_status,
        "key_changed": changed,
        "probed": probed,
        "saved_fingerprint": rec.host_key_fingerprint,
        "requires_user_confirmation": effective_status != "trusted"
    })))
}

async fn save_trusted_host_key_internal(
    state: &AppState,
    server: &Server,
    input: TrustHostKeyInput,
    allow_retrust: bool,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if ssh::is_local_server(server) {
        return Err((StatusCode::BAD_REQUEST, "Lokal server üçün SSH host açarı təsdiqi tələb olunmur".to_string()));
    }

    let (alg, computed_fp, normalized_pub) = ssh::compute_openssh_sha256_fingerprint(&input.public_key)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    if computed_fp != input.fingerprint.trim() {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Fingerprint uyğun gəlmir (hesablanan: {}, göndərilən: {})", computed_fp, input.fingerprint.trim()),
        ));
    }

    let rec = sqlx::query_as::<_, ServerHostKeyRecord>(
        "SELECT COALESCE(host_key_status, 'unverified') as host_key_status, \
         host_key_algorithm, host_key_fingerprint, host_key_public, \
         CAST(host_key_trusted_at AS TEXT) as host_key_trusted_at, \
         CAST(host_key_last_seen_at AS TEXT) as host_key_last_seen_at, \
         host_key_mismatch_fingerprint, host_key_mismatch_algorithm, host_key_mismatch_public \
         FROM servers WHERE id = ?"
    )
    .bind(&server.id)
    .fetch_one(&state.db)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if !allow_retrust {
        if rec.host_key_status == "mismatch" {
            return Err((
                StatusCode::CONFLICT,
                "Serverin açarı dəyişib (mismatch). Yenidən etibara almaq üçün ayrıca re-trust əməliyyatı tələb olunur.".to_string(),
            ));
        }
        if rec.host_key_status == "trusted" {
            if let Some(ref existing_fp) = rec.host_key_fingerprint {
                if existing_fp != &computed_fp {
                    return Err((
                        StatusCode::CONFLICT,
                        format!("Serverdə artıq başqa etibarlı açar ({}) saxlanılıb. Dəyişdirmək üçün re-trust istifadə edin.", existing_fp),
                    ));
                }
            }
        }
    }

    sqlx::query(
        "UPDATE servers SET \
         host_key_status = 'trusted', \
         host_key_algorithm = ?, \
         host_key_fingerprint = ?, \
         host_key_public = ?, \
         host_key_trusted_at = CURRENT_TIMESTAMP, \
         host_key_last_seen_at = CURRENT_TIMESTAMP, \
         host_key_mismatch_fingerprint = NULL, \
         host_key_mismatch_algorithm = NULL, \
         host_key_mismatch_public = NULL, \
         updated_at = CURRENT_TIMESTAMP \
         WHERE id = ?"
    )
    .bind(&alg)
    .bind(&computed_fp)
    .bind(&normalized_pub)
    .bind(&server.id)
    .execute(&state.db)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let action_label = if allow_retrust { "yenidən etibara alındı (re-trust)" } else { "etibara alındı" };
    add_activity_log_pro(
        &state.db,
        &format!("'{}' ({}) serverinin SSH host açarı {} ({}: {}).", server.name, server.ip, action_label, alg, computed_fp),
        "success",
        Some("Security"),
        Some(&server.ip),
        None,
        None,
    )
    .await;

    Ok(Json(serde_json::json!({
        "success": true,
        "host_key_status": "trusted",
        "algorithm": alg,
        "fingerprint": computed_fp
    })))
}

pub async fn trust_server_host_key_handler(
    State(state): State<AppState>,
    AxumPath(server_id): AxumPath<String>,
    Json(input): Json<TrustHostKeyInput>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Server tapılmadı".to_string()))?;

    save_trusted_host_key_internal(&state, &server, input, false).await
}

pub async fn retrust_server_host_key_handler(
    State(state): State<AppState>,
    AxumPath(server_id): AxumPath<String>,
    Json(input): Json<TrustHostKeyInput>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&server_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Server tapılmadı".to_string()))?;

    save_trusted_host_key_internal(&state, &server, input, true).await
}

