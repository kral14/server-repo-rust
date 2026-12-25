use super::{db_error, enabled, require_enabled, Error};
use crate::AppState;
use axum::{
    extract::{ConnectInfo, State},
    http::StatusCode,
    Json,
};
use serde_json::{json, Value};
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

static ACCEPTED: AtomicU64 = AtomicU64::new(0);

fn domain() -> Option<String> {
    std::env::var("MD_DEMO_HOST").ok().filter(|v| {
        !v.is_empty()
            && v.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c))
    })
}

async fn published(s: &AppState) -> Result<bool, Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE key='md_demo_enabled' AND value='1')",
    )
    .fetch_one(&s.db)
    .await
    .map_err(db_error)
}

// Internal Nginx subrequest. Do not rely on X-Forwarded-For for proxy identity.
pub async fn gate(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> StatusCode {
    if domain().is_some()
        && s.auth_config.trusted_proxies.contains(&peer.ip())
        && enabled(&s.db).await.unwrap_or(false)
        && published(&s).await.unwrap_or(false)
    {
        ACCEPTED.fetch_add(1, Ordering::Relaxed);
        StatusCode::NO_CONTENT
    } else {
        StatusCode::FORBIDDEN
    }
}

pub async fn change(
    State(s): State<AppState>,
    Json(active): Json<bool>,
) -> Result<Json<bool>, Error> {
    if domain().is_none() {
        return Err((StatusCode::NOT_FOUND, "HTTPS sazlanmayıb"));
    }
    require_enabled(&s.db).await?;
    sqlx::query("INSERT OR REPLACE INTO settings(key,value) VALUES('md_demo_enabled',?)")
        .bind(if active { "1" } else { "0" })
        .execute(&s.db)
        .await
        .map_err(db_error)?;
    Ok(Json(active))
}

async fn probe(name: &str) -> bool {
    let Ok(addr) = std::env::var(name)
        .unwrap_or_default()
        .parse::<SocketAddr>()
    else {
        return false;
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
    else {
        return false;
    };
    matches!(client.get(format!("http://{addr}/health")).send().await,Ok(r) if r.status().is_success())
}

pub async fn status(State(s): State<AppState>) -> Result<Json<Value>, Error> {
    require_enabled(&s.db).await?;
    let Some(host) = domain() else {
        return Ok(Json(Value::Null));
    };
    let (primary, backup) = tokio::join!(probe("MD_DEMO_PRIMARY"), probe("MD_DEMO_BACKUP"));
    Ok(Json(
        json!({"url":format!("https://{host}/"),"published":published(&s).await?,"primary":primary,"backup":backup,"accepted":ACCEPTED.load(Ordering::Relaxed)}),
    ))
}
