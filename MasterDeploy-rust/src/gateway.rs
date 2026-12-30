pub mod public;
pub mod demo;
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Mutex, Semaphore},
    task::{JoinHandle, JoinSet},
};

#[derive(Serialize, Deserialize, sqlx::FromRow, Clone)]
struct Route {
    app_id: String,
    port: u16,
    fallback: Option<String>,
}

type Error = (StatusCode, &'static str);

fn db_error(error: sqlx::Error) -> Error {
    eprintln!("Gateway storage: {error}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Gateway bazası əlçatan deyil",
    )
}

static LISTENERS: std::sync::LazyLock<Mutex<HashMap<u16, JoinHandle<()>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list).post(add))
        .route("/replicas/:id", get(replicas))
        .route("/public",get(public::list).post(public::publish))
        .route("/public/:slug",axum::routing::delete(public::stop))
        .route("/public/:slug/manage", axum::routing::post(public::manage))
        .route("/public/:slug/check",axum::routing::post(public::check_now))
        .route("/demo", get(demo::status).post(demo::change))
        .route("/:port", axum::routing::delete(remove))
}

// The host bridge and the web process must use the same eligibility rule.
// Compute on read so changing a deployment cannot silently redirect traffic.
const REPLICA_VIEW: &str = r#"
CREATE VIEW IF NOT EXISTS gateway_replicas AS
SELECT a.id AS primary_id, b.id AS backup_id
FROM applications a JOIN applications b ON a.server_id <> b.server_id
JOIN servers sa ON sa.id = a.server_id
JOIN servers sb ON sb.id = b.server_id
WHERE (CASE WHEN sa.ip IN ('localhost','local','::1') THEN '127.0.0.1' ELSE sa.ip END)
   <> (CASE WHEN sb.ip IN ('localhost','local','::1') THEN '127.0.0.1' ELSE sb.ip END)
  AND b.port BETWEEN 1 AND 65535
  AND coalesce(a.deploy_type,'git') = coalesce(b.deploy_type,'git')
  AND coalesce(a.work_dir,'') = coalesce(b.work_dir,'')
  AND coalesce(a.entrypoint,'') = coalesce(b.entrypoint,'')
  AND coalesce(a.command,'') = coalesce(b.command,'')
  AND coalesce(a.run_command,'') = coalesce(b.run_command,'')
  AND (
    (coalesce(a.deploy_type,'git') = 'git'
     AND trim(a.repo_url) <> '' AND a.repo_url = b.repo_url
     AND trim(a.branch) <> '' AND a.branch = b.branch
     AND coalesce(a.build_pack_type,'dockerfile') = coalesce(b.build_pack_type,'dockerfile')
     AND coalesce(a.build_command,'') = coalesce(b.build_command,'')
     AND coalesce(a.dockerfile_path,'') = coalesce(b.dockerfile_path,'')
     AND coalesce(a.target,'') = coalesce(b.target,''))
    OR (a.deploy_type = 'image' AND trim(a.registry_image) <> ''
        AND a.registry_image = b.registry_image)
  )
"#;

async fn replicas(State(s): State<AppState>, Path(id): Path<String>) -> Result<Json<Vec<(String, String)>>, Error> {
    require_enabled(&s.db).await?;
    // Include the primary label for existing local routes. Never send source or ENV data.
    let rows = sqlx::query_as(
        "SELECT a.id, CASE WHEN a.id = ?1 THEN a.name ELSE a.name || ' · ' || s.name END
         FROM applications a JOIN servers s ON s.id=a.server_id
         WHERE a.id = ?1 OR a.id IN (SELECT backup_id FROM gateway_replicas WHERE primary_id = ?1)
         ORDER BY a.name,s.name",
    )
    .bind(id)
    .fetch_all(&s.db)
    .await
    .map_err(db_error)?;
    Ok(Json(rows))
}

async fn require_replica(pool: &SqlitePool, primary: &str, backup: &str) -> Result<(), Error> {
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM gateway_replicas WHERE primary_id=? AND backup_id=?)",
    )
    .bind(primary)
    .bind(backup)
    .fetch_one(pool)
    .await
    .map_err(db_error)?;
    if !valid {
        return Err((StatusCode::BAD_REQUEST, "Yalnız eyni layihənin başqa serverdəki nüsxəsini seçin."));
    }
    Ok(())
}

async fn routes(pool: &SqlitePool) -> Result<Vec<Route>, Error> {
    sqlx::query_as("SELECT app_id,port,fallback FROM gateway_routes ORDER BY port")
        .fetch_all(pool)
        .await
        .map_err(db_error)
}

async fn list(State(state): State<AppState>) -> Result<Json<serde_json::Value>, Error> {
    require_enabled(&state.db).await?;
    let report = tokio::fs::read("/run/mdpublic/status.json").await.ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let bridge = report.as_ref().filter(|s| s["local_ports"].is_array());
    let listeners = LISTENERS.lock().await;
    let mut result = Vec::new();
    for route in routes(&state.db).await? {
        let active = listeners
            .get(&route.port)
            .is_some_and(|task| !task.is_finished());
        let (host, listening) = match bridge {
            Some(s) => {
                let fresh = s["time"].as_i64().is_some_and(|ts| (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64).abs_diff(ts) < 40);
                let ready = s["local_ports"].as_array().is_some_and(|ports| ports.iter().any(|p| p.as_u64() == Some(route.port as u64)));
                ("127.0.0.1", fresh && ready)
            }
            None => ("127.0.0.2", active),
        };
        result.push(serde_json::json!({"route":route,"listening":listening,"host":host}));
    }
    Ok(Json(serde_json::json!(result)))
}

async fn address(pool: &SqlitePool, id: &str) -> Result<SocketAddr, Error> {
    let invalid = (
        StatusCode::BAD_REQUEST,
        "Layihənin server IP-si və portunu yoxlayın",
    );
    let (host, port): (String, i64) = sqlx::query_as(
        "SELECT s.ip,a.port FROM applications a JOIN servers s ON s.id=a.server_id WHERE a.id=?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(db_error)?
    .ok_or(invalid)?;
    let ip = match host.as_str() {
        "localhost" | "local" => IpAddr::from([127, 0, 0, 1]),
        _ => host.parse::<IpAddr>().map_err(|_| invalid)?,
    };
    let port = u16::try_from(port).map_err(|_| invalid)?;
    if port == 0
        || ip.is_unspecified()
        || ip.is_multicast()
        || (ip.is_loopback() && (18000..=18999).contains(&port))
    {
        return Err(invalid);
    }
    Ok(SocketAddr::new(ip, port))
}

async fn bind(port: u16) -> Result<TcpListener, Error> {
    if !(18000..=18999).contains(&port) {
        return Err((StatusCode::BAD_REQUEST, "18000–18999 aralığında port seçin"));
    }
    TcpListener::bind(("127.0.0.2", port))
        .await
        .map_err(|_| (StatusCode::CONFLICT, "Gateway portu məşğuldur"))
}

async fn add(State(state): State<AppState>, Json(route): Json<Route>) -> Result<StatusCode, Error> {
    let mut listeners = LISTENERS.lock().await;
    require_enabled(&state.db).await?;
    let primary = address(&state.db, &route.app_id).await?;
    if let Some(id) = &route.fallback {
        require_replica(&state.db, &route.app_id, id).await?;
        if address(&state.db, id).await? == primary {
            return Err((StatusCode::BAD_REQUEST, "Ehtiyat ünvan fərqli olmalıdır"));
        }
    }
    let listener = bind(route.port).await?;
    let saved =
        sqlx::query("INSERT OR IGNORE INTO gateway_routes(port,app_id,fallback) VALUES(?,?,?)")
            .bind(route.port)
            .bind(&route.app_id)
            .bind(&route.fallback)
            .execute(&state.db)
            .await
            .map_err(db_error)?;
    if saved.rows_affected() != 1 {
        return Err((StatusCode::CONFLICT, "Port artıq qeydiyyatdadır"));
    }
    listeners.insert(route.port, tokio::spawn(serve(listener, state.db, route)));
    Ok(StatusCode::CREATED)
}

async fn remove(State(state): State<AppState>, Path(port): Path<u16>) -> Result<StatusCode, Error> {
    let mut listeners = LISTENERS.lock().await;
    require_enabled(&state.db).await?;
    sqlx::query("DELETE FROM gateway_routes WHERE port=?")
        .bind(port)
        .execute(&state.db)
        .await
        .map_err(db_error)?;
    if let Some(task) = listeners.remove(&port) {
        task.abort();
        let _ = task.await;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn connect(pool: &SqlitePool, id: &str) -> Option<TcpStream> {
    let destination = address(pool, id).await.ok()?;
    tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(destination))
        .await
        .ok()?
        .ok()
}

async fn serve(listener: TcpListener, pool: SqlitePool, route: Route) {
    let capacity = Arc::new(Semaphore::new(64));
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = connections.join_next(), if !connections.is_empty()=>{},
            accepted=listener.accept()=>{
                let Ok((mut client,_))=accepted else {tokio::time::sleep(Duration::from_millis(250)).await;continue};
                let Ok(permit)=capacity.clone().try_acquire_owned() else {continue};
                let route=route.clone();
                let pool=pool.clone();
                connections.spawn(async move {
                    let _permit=permit;
                    let mut upstream=connect(&pool,&route.app_id).await;
                    // Fail over only before any request bytes have been sent.
                    if upstream.is_none(){
                        if let Some(id) = route.fallback {
                            if require_replica(&pool, &route.app_id, &id).await.is_ok() {
                                upstream = connect(&pool, &id).await;
                            }
                        }
                    }
                    if let Some(mut target)=upstream{
                        let _=tokio::io::copy_bidirectional(&mut client,&mut target).await;
                    }
                });
            }
        }
    }
}

pub async fn restore(pool: &SqlitePool) {
    if let Err(error)=sqlx::query("CREATE TABLE IF NOT EXISTS gateway_routes(port INTEGER PRIMARY KEY,app_id TEXT NOT NULL,fallback TEXT)").execute(pool).await {
        db_error(error);
        return;
    }
    if let Err(err) = initialize(pool).await {
        eprintln!("MasterGateway initialization failed: {:?}", err);
    }
}

async fn initialize(pool: &SqlitePool) -> Result<(), Error> {
    sqlx::query(REPLICA_VIEW).execute(pool).await.map_err(db_error)?;
    public::init(pool).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS plugins (id TEXT PRIMARY KEY, name TEXT, description TEXT, installed INTEGER, version TEXT)")
        .execute(pool).await.map_err(db_error)?;
    sqlx::query("INSERT OR IGNORE INTO plugins(id,name,description,installed,version) VALUES ('mastergateway','MasterGateway','Yerli portu əsas və ehtiyat layihəyə yönləndirir.',EXISTS(SELECT 1 FROM gateway_routes),'1.0')")
        .execute(pool).await.map_err(db_error)?;
    if enabled(pool).await? {
        set_enabled(pool, true).await?;
    }
    Ok(())
}

async fn enabled(pool: &SqlitePool) -> Result<bool, Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM plugins WHERE id='mastergateway' AND installed=1)",
    )
    .fetch_one(pool)
    .await
    .map_err(db_error)
}

async fn require_enabled(pool: &SqlitePool) -> Result<(), Error> {
    if enabled(pool).await? {
        Ok(())
    } else {
        Err((StatusCode::FORBIDDEN, "MasterGateway aktiv deyil"))
    }
}

pub async fn set_enabled(pool: &SqlitePool, active: bool) -> Result<(), Error> {
    let mut listeners = LISTENERS.lock().await;
    let saved = if active {
        routes(pool).await?
    } else {
        Vec::new()
    };
    let result = sqlx::query("UPDATE plugins SET installed=? WHERE id='mastergateway'")
        .bind(active)
        .execute(pool)
        .await
        .map_err(db_error)?;
    if result.rows_affected() == 0 {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "Modul hazır deyil"));
    }
    if !active {
        for (_, task) in listeners.drain() {
            task.abort();
            let _ = task.await;
        }
    }
    for route in saved {
        if listeners.get(&route.port).is_some_and(|t| !t.is_finished()) {
            continue;
        }
        match bind(route.port).await {
            Ok(listener) => {
                listeners.insert(
                    route.port,
                    tokio::spawn(serve(listener, pool.clone(), route)),
                );
            }
            Err(_) => eprintln!("Gateway port {} unavailable", route.port),
        }
    }
    Ok(())
}
