use axum::{
    http::{header, StatusCode, Uri},
    response::{Html, IntoResponse, Response},
    Json, Router,
};
use masterdeploy_rust::db;
use sqlx::SqlitePool;
use std::{net::SocketAddr, time::Duration};

async fn waiting(uri: Uri) -> Response {
    let body = if uri.path().starts_with("/api/") {
        Json(serde_json::json!({"error": "starting"})).into_response()
    } else {
        Html(include_str!("../static/startup.html")).into_response()
    };
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONNECTION, "close"),
            (header::RETRY_AFTER, "2"),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CONTENT_SECURITY_POLICY, "default-src 'none'; connect-src 'self'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'"),
        ],
        body,
    )
        .into_response()
}

// Only the opt-in, already configured profile uses this isolated router.
// No auth, setup or mutation handler is mounted while the volume is missing.
pub async fn configured_pool(addr: SocketAddr) -> SqlitePool {
    if let Ok(pool) = db::open_configured_db().await {
        return pool;
    }
    eprintln!("[startup] Waiting for the configured database");
    let listener = tokio::net::TcpListener::bind(addr).await.expect("startup listener");
    let pending = Router::new().fallback(waiting);
    let mut server = tokio::spawn(async move { axum::serve(listener, pending).await });
    let mut delay = 2;
    loop {
        tokio::select! {
            result = &mut server => panic!("startup listener stopped: {result:?}"),
            _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
        }
        if let Ok(pool) = db::open_configured_db().await {
            server.abort();
            let _ = server.await;
            return pool;
        }
        delay = (delay * 2).min(15);
    }
}
