pub(crate) mod mfa;
use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
#[allow(deprecated)]
use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier},
    Argon2,
};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{watch, Mutex, RwLock};
use tokio::time::{Duration, Instant};
use uuid::Uuid;

use crate::AppState;

pub trait AuthClock: Send + Sync {
    fn now_instant(&self) -> Instant;
    fn now_unix_secs(&self) -> i64;
}

pub struct SystemAuthClock;

impl AuthClock for SystemAuthClock {
    fn now_instant(&self) -> Instant {
        Instant::now()
    }

    fn now_unix_secs(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
    }
}

#[derive(Clone)]
pub struct AuthConfig {
    pub bootstrap_token: Arc<RwLock<Option<String>>>,
    pub trust_proxy: bool,
    pub trusted_proxies: Vec<std::net::IpAddr>,
    pub allowed_origins: Vec<String>,
    pub cookie_secure_override: Option<bool>,
    pub default_secure: bool,
    pub rate_limiter: Arc<Mutex<HashMap<String, (u32, Instant)>>>,
    pub clock: Arc<dyn AuthClock>,
    pub rate_limit_window_secs: u64,
    pub rate_limit_max_attempts: u32,
    pub rate_limiter_max_entries: usize,
    pub session_ttl_secs: i64,
}

impl AuthConfig {
    pub fn new() -> Self {
        let env_bootstrap = std::env::var("MASTERDEPLOY_BOOTSTRAP_TOKEN").ok();
        let trust_proxy = std::env::var("MASTERDEPLOY_TRUST_PROXY")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);
        let default_secure = std::env::var("MASTERDEPLOY_COOKIE_SECURE")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);

        let trusted_proxies = std::env::var("MASTERDEPLOY_TRUSTED_PROXIES")
            .unwrap_or_default()
            .split(',')
            .filter_map(|s| s.trim().parse::<std::net::IpAddr>().ok())
            .collect();

        let allowed_origins = std::env::var("MASTERDEPLOY_ALLOWED_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let rate_limit_window_secs = std::env::var("MASTERDEPLOY_RATE_LIMIT_WINDOW_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(300);

        let rate_limiter_max_entries = std::env::var("MASTERDEPLOY_RATE_LIMIT_MAX_ENTRIES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(4096);

        let session_ttl_secs = std::env::var("MASTERDEPLOY_SESSION_TTL_SECS")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(7 * 24 * 3600);

        Self {
            bootstrap_token: Arc::new(RwLock::new(env_bootstrap)),
            trust_proxy,
            trusted_proxies,
            allowed_origins,
            cookie_secure_override: None,
            default_secure,
            rate_limiter: Arc::new(Mutex::new(HashMap::new())),
            clock: Arc::new(SystemAuthClock),
            rate_limit_window_secs,
            rate_limit_max_attempts: 5,
            rate_limiter_max_entries,
            session_ttl_secs,
        }
    }

    pub fn with_clock(mut self, clock: Arc<dyn AuthClock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_rate_limit_bounds(mut self, window_secs: u64, max_attempts: u32, max_entries: usize) -> Self {
        self.rate_limit_window_secs = window_secs.max(1);
        self.rate_limit_max_attempts = max_attempts.max(1);
        self.rate_limiter_max_entries = max_entries.max(1);
        self
    }

    pub fn new_with_token(token: Option<String>) -> Self {
        let mut cfg = Self::new();
        cfg.bootstrap_token = Arc::new(RwLock::new(token));
        cfg
    }

    pub fn with_trusted_proxies(mut self, proxies: Vec<std::net::IpAddr>) -> Self {
        self.trusted_proxies = proxies;
        self
    }

    pub fn with_allowed_origins(mut self, origins: Vec<String>) -> Self {
        self.allowed_origins = origins;
        self
    }

    pub fn is_cookie_secure(&self, headers: &HeaderMap, peer_ip: Option<std::net::IpAddr>) -> bool {
        if let Some(sec) = self.cookie_secure_override {
            return sec;
        }
        let is_trusted_peer = peer_ip
            .map(|ip| self.trusted_proxies.contains(&ip))
            .unwrap_or(false);
        if self.trust_proxy && is_trusted_peer {
            if let Some(proto) = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) {
                return proto.eq_ignore_ascii_case("https");
            }
        }
        self.default_secure
    }

    pub async fn check_rate_limit(&self, client_key: &str) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
        let now = self.clock.now_instant();
        let mut limiter = self.rate_limiter.lock().await;
        if let Some(&(count, last_time)) = limiter.get(client_key) {
            let elapsed = now.saturating_duration_since(last_time).as_secs();
            if elapsed > self.rate_limit_window_secs {
                // Müddəti bitmiş qeydi yaddaşdan dərhal təmizləyirik
                limiter.remove(client_key);
            } else if count >= self.rate_limit_max_attempts {
                let wait_sec = self.rate_limit_window_secs.saturating_sub(elapsed);
                return Err((
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({
                        "error": format!("Çox sayda uğursuz giriş cəhdi. Zəhmət olmasa {} saniyə gözləyin.", wait_sec)
                    })),
                ));
            }
        }
        // When all slots hold active blocks, reject untracked clients rather than
        // forgetting an existing block or allowing unlimited untracked attempts.
        if !limiter.contains_key(client_key) && limiter.len() >= self.rate_limiter_max_entries {
            let all_blocked = limiter.values().all(|(count, ts)| {
                *count >= self.rate_limit_max_attempts
                    && now.saturating_duration_since(*ts).as_secs() <= self.rate_limit_window_secs
            });
            if all_blocked {
                return Err((StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({"error": "Login rate-limit capacity reached. Try again later."}))));
            }
        }
        Ok(())
    }

    pub async fn record_failed_attempt(&self, client_key: &str) {
        let now = self.clock.now_instant();
        let mut limiter = self.rate_limiter.lock().await;

        if let Some((count, last_time)) = limiter.get_mut(client_key) {
            let elapsed = now.saturating_duration_since(*last_time).as_secs();
            if elapsed > self.rate_limit_window_secs {
                *count = 1;
            } else {
                *count = count.saturating_add(1);
            }
            *last_time = now;
            return;
        }

        // Yeni qeyd əlavə edilməzdən əvvəl tutum həddini qoruyuruq
        if limiter.len() >= self.rate_limiter_max_entries {
            let window = self.rate_limit_window_secs;
            limiter.retain(|_, (_, ts)| now.saturating_duration_since(*ts).as_secs() <= window);

            let max_attempts = self.rate_limit_max_attempts;
            while limiter.len() >= self.rate_limiter_max_entries {
                // Əvvəl aktiv bloklanmamış ən köhnə qeydi çıxar; qüvvədə olan bloklamaları qoru
                let candidate = limiter
                    .iter()
                    .filter(|(_, (c, _))| *c < max_attempts)
                    .min_by_key(|(_, (_, ts))| *ts)
                    .map(|(k, _)| k.clone());
                match candidate {
                    Some(k) => {
                        limiter.remove(&k);
                    }
                    None => return,
                }
            }
        }

        limiter.insert(client_key.to_string(), (1, now));
    }

    pub async fn clear_failed_attempts(&self, client_key: &str) {
        let mut limiter = self.rate_limiter.lock().await;
        limiter.remove(client_key);
    }

    /// Vaxtı bitmiş rate-limit qeydlərini təmizləyir; qüvvədə olan aktiv bloklamaları qoruyur.
    pub async fn cleanup_expired_rate_limits(&self) -> usize {
        let now = self.clock.now_instant();
        let window = self.rate_limit_window_secs;
        let mut limiter = self.rate_limiter.lock().await;
        let before = limiter.len();
        limiter.retain(|_, (_, last_time)| now.saturating_duration_since(*last_time).as_secs() <= window);
        before.saturating_sub(limiter.len())
    }

    pub async fn rate_limiter_len(&self) -> usize {
        self.rate_limiter.lock().await.len()
    }
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Parol Heşləmə və Doğrulama (Argon2id + Spawn Blocking)
// ---------------------------------------------------------------------------

pub fn hash_password_sync(password: &str) -> Result<String, String> {
    let argon2 = Argon2::default();
    let hash = argon2
        .hash_password(password.as_bytes())
        .map_err(|e| format!("Argon2 hash xətası: {}", e))?;
    Ok(hash.to_string())
}

#[allow(deprecated)]
pub fn verify_password_sync(password: &str, hash_str: &str) -> bool {
    let parsed_hash = match PasswordHash::new(hash_str) {
        Ok(h) => h,
        Err(_) => return false,
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed_hash)
        .is_ok()
}

pub async fn hash_password(password: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || hash_password_sync(&password))
        .await
        .map_err(|e| format!("Spawn blocking xətası: {}", e))?
}

pub async fn verify_password(password: String, stored_hash: String) -> bool {
    tokio::task::spawn_blocking(move || verify_password_sync(&password, &stored_hash))
        .await
        .unwrap_or(false)
}

pub fn hash_token(raw_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw_token.as_bytes());
    hex::encode(hasher.finalize())
}

// ---------------------------------------------------------------------------
// Verilənlər Bazası Cədvəllərinin Yaradılması (Startup mərhələsində)
// ---------------------------------------------------------------------------

pub async fn init_auth_tables(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS users (
            id TEXT PRIMARY KEY,
            username TEXT UNIQUE NOT NULL,
            password_hash TEXT NOT NULL,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );"
    ).execute(pool).await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS sessions (
            token_hash TEXT PRIMARY KEY,
            username TEXT NOT NULL,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );"
    ).execute(pool).await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_sessions_created_at ON sessions(created_at);"
    ).execute(pool).await?;

    mfa::init(pool).await
}

pub async fn ensure_bootstrap_token(pool: &SqlitePool, auth_config: &AuthConfig) -> Result<Option<String>, sqlx::Error> {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(pool)
        .await?;

    if count == 0 {
        let mut lock = auth_config.bootstrap_token.write().await;
        if lock.is_none() {
            let token = format!("md_boot_{}", Uuid::new_v4().to_string().replace('-', ""));
            *lock = Some(token.clone());
            eprintln!("[SECURITY] ==========================================================");
            eprintln!("[SECURITY] MasterDeploy İlkin Quraşdırma Bootstrap Tokeni:");
            eprintln!("[SECURITY] {}", token);
            eprintln!("[SECURITY] ==========================================================");
            return Ok(Some(token));
        }
        return Ok(lock.clone());
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Auth Marşrutları və Handlerlər
// ---------------------------------------------------------------------------

pub fn auth_router() -> Router<AppState> {
    Router::new()
        .route("/status", get(get_auth_status))
        .route("/setup", post(setup_admin))
        .route("/login", post(login_user))
        .route("/mfa", post(mfa::enroll))
        .route("/logout", post(logout_user))
}

pub(crate) async fn serve_frontend(
    state: State<AppState>,
    headers: HeaderMap,
) -> Response {
    let mut response = match get_auth_status(state, headers).await {
        Ok(Json(status)) if status["authenticated"].as_bool() == Some(true) => {
            frontend_document("dashboard", include_str!("../templates/dashboard.html"))
        }
        Ok(_) => frontend_document("auth", include_str!("../templates/auth.html")),
        Err(error) => error.into_response(),
    };
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

fn frontend_document(_name: &str, embedded: &'static str) -> Response {
    #[cfg(debug_assertions)]
    if crate::dev::enabled() {
        return crate::dev::document(_name);
    }
    axum::response::Html(embedded).into_response()
}

async fn get_auth_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let user_count: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&state.db)
        .await
        .map_err(|e| {
            eprintln!("[ERROR] Users cədvəli oxunarkən DB xətası: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "Verilənlər bazası xətası" })),
            )
        })?;

    if user_count == 0 {
        return Ok(Json(serde_json::json!({
            "setup_required": true,
            "authenticated": false,
        })));
    }

    let token_opt = extract_token_from_cookie(&headers)
        .or_else(|| extract_token_from_bearer(&headers));

    if let Some(raw_token) = token_opt {
        let token_hash = hash_token(&raw_token);
        let session_row: Option<(String,)> = sqlx::query_as(
            "SELECT username FROM sessions WHERE token_hash = ? AND datetime(created_at, '+7 days') > datetime('now')"
        )
        .bind(&token_hash)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| {
            eprintln!("[ERROR] Sessiya statusu oxunarkən DB xətası: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "Verilənlər bazası xətası" })),
            )
        })?;

        if let Some((username,)) = session_row {
            return Ok(Json(serde_json::json!({
                "setup_required": false,
                "authenticated": true,
                "username": username,
            })));
        }
    }

    Ok(Json(serde_json::json!({
        "setup_required": false,
        "authenticated": false,
    })))
}

#[derive(serde::Deserialize)]
pub struct SetupInput {
    pub username: String,
    pub password: String,
    pub bootstrap_token: String,
}

async fn setup_admin(
    State(state): State<AppState>,
    parts: axum::http::request::Parts,
    Json(input): Json<SetupInput>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    // 1. Bootstrap token yoxlanması
    let current_token = state.auth_config.bootstrap_token.read().await.clone();
    match current_token {
        Some(ref expected) if !expected.is_empty() && expected == input.bootstrap_token.trim() => {}
        _ => {
            return Err((
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "Yanlış və ya etibarsız bootstrap token" })),
            ));
        }
    }

    if input.username.trim().is_empty() || input.password.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "İstifadəçi adı və şifrə boş ola bilməz" })),
        ));
    }

    // 2. Parolu heşlə (Argon2id, Tokio blocking spawn, trim etmədən)
    let hashed = hash_password(input.password)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Şifrə heşlənə bilmədi: {}", e) })),
            )
        })?;

    // 3. Atomik Tranzaksiya: Yalnız 0 istifadəçi olduqda ilk admin yazıla bilər
    let mut tx = state.db.begin().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Tranzaksiya başlana bilmədi: {}", e) })),
        )
    })?;

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("İstifadəçi sayı yoxlanıla bilmədi: {}", e) })),
            )
        })?;

    if count > 0 {
        let _ = tx.rollback().await;
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "İlkin inzibatçı artıq yaradılıb" })),
        ));
    }

    let user_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO users (id, username, password_hash) VALUES (?, ?, ?)")
        .bind(&user_id)
        .bind(input.username.trim())
        .bind(&hashed)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("İstifadəçi yazıla bilmədi: {}", e) })),
            )
        })?;

    // 4. Avtomatik sessiya yaradılması
    let raw_token = Uuid::new_v4().to_string();
    let token_hash = hash_token(&raw_token);

    sqlx::query("INSERT INTO sessions (token_hash, username) VALUES (?, ?)")
        .bind(&token_hash)
        .bind(input.username.trim())
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Sessiya yazıla bilmədi: {}", e) })),
            )
        })?;

    tx.commit().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Tranzaksiya tamamlana bilmədi: {}", e) })),
        )
    })?;

    // 5. Birdəfəlik bootstrap tokeni etibarsızlaşdır
    {
        let mut lock = state.auth_config.bootstrap_token.write().await;
        *lock = None;
    }

    // 6. HttpOnly Cookie qurulması (JSON-da token ifşa edilmir!)
    let peer_ip = parts
        .extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0.ip());
    let is_secure = state.auth_config.is_cookie_secure(&parts.headers, peer_ip);
    let cookie = format!(
        "md_session={}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{}",
        raw_token,
        7 * 24 * 3600,
        if is_secure { "; Secure" } else { "" }
    );

    let mut response = Json(serde_json::json!({
        "success": true,
        "user": { "username": input.username.trim() }
    })).into_response();

    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).unwrap(),
    );

    Ok(response)
}

#[derive(serde::Deserialize)]
pub struct LoginInput {
    #[serde(default)]
    pub code: String,
    pub username: String,
    pub password: String,
}

pub fn extract_client_ip(
    headers: &HeaderMap,
    peer_addr: Option<std::net::SocketAddr>,
    auth_config: &AuthConfig,
) -> String {
    let peer_ip_opt = peer_addr.map(|a| a.ip());
    let is_trusted = peer_ip_opt
        .map(|ip| auth_config.trusted_proxies.contains(&ip))
        .unwrap_or(false);

    if is_trusted {
        if let Some(forwarded) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            if let Some(first_ip) = forwarded.split(',').next() {
                let trimmed = first_ip.trim();
                if trimmed.parse::<std::net::IpAddr>().is_ok() {
                    return trimmed.to_string();
                }
            }
        }
        if let Some(real_ip) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
            let trimmed = real_ip.trim();
            if trimmed.parse::<std::net::IpAddr>().is_ok() {
                return trimmed.to_string();
            }
        }
    }

    peer_ip_opt
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "unknown-peer".to_string())
}

async fn login_user(
    State(state): State<AppState>,
    parts: axum::http::request::Parts,
    Json(input): Json<LoginInput>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let peer_addr = parts.extensions.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0);
    let client_ip = extract_client_ip(&parts.headers, peer_addr, &state.auth_config);

    // 1. Rate limiting yoxlanması
    state.auth_config.check_rate_limit(&client_ip).await?;

    let row = sqlx::query_as::<_, (String, String)>(
        "SELECT id, password_hash FROM users WHERE username = ?"
    )
    .bind(input.username.trim())
    .fetch_optional(&state.db)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("DB xətası: {}", e) })),
        )
    })?;

    let (uid, stored_hash) = match row {
        Some(r) => r,
        None => {
            state.auth_config.record_failed_attempt(&client_ip).await;
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": "İstifadəçi adı və ya şifrə yanlışdır" })),
            ));
        }
    };

    // 2. Parolun Argon2id ilə yoxlanması (trim edilmədən)
    let ok = verify_password(input.password, stored_hash).await;
    if !ok {
        state.auth_config.record_failed_attempt(&client_ip).await;
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "İstifadəçi adı və ya şifrə yanlışdır" })),
        ));
    }

    let raw_token = Uuid::new_v4().to_string();
    if !mfa::issue(&state.db,&uid,input.username.trim(),&hash_token(&raw_token),input.code.trim()).await? {
        if !input.code.trim().is_empty() {
            state.auth_config.record_failed_attempt(&client_ip).await;
        }
        return Err((StatusCode::UNAUTHORIZED,Json(serde_json::json!({"mfa":true,"error":"Yeni 2FA kodunu və ya bərpa kodunu daxil edin."}))));
    }
    state.auth_config.clear_failed_attempts(&client_ip).await;

    // 4. HttpOnly cookie (Token JSON-da ifşa edilmir)
    let peer_ip = peer_addr.map(|a| a.ip());
    let is_secure = state.auth_config.is_cookie_secure(&parts.headers, peer_ip);
    let cookie = format!(
        "md_session={}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{}",
        raw_token,
        7 * 24 * 3600,
        if is_secure { "; Secure" } else { "" }
    );

    let mut response = Json(serde_json::json!({
        "success": true,
        "user": { "username": input.username.trim() }
    })).into_response();

    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).unwrap(),
    );

    Ok(response)
}

async fn logout_user(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let token_opt = extract_token_from_cookie(&headers)
        .or_else(|| extract_token_from_bearer(&headers));

    if let Some(raw_token) = token_opt {
        let token_hash = hash_token(&raw_token);
        let _ = sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
            .bind(&token_hash)
            .execute(&state.db)
            .await;
    }

    let cookie = "md_session=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0";
    let mut response = Json(serde_json::json!({ "success": true, "message": "Çıxış edildi" })).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static(cookie),
    );
    Ok(response)
}

// ---------------------------------------------------------------------------
// Köməkçi Metodlar
// ---------------------------------------------------------------------------

fn extract_token_from_cookie(headers: &HeaderMap) -> Option<String> {
    headers.get(header::COOKIE).and_then(|v| v.to_str().ok()).and_then(|cookies| {
        for cookie in cookies.split(';') {
            let parts: Vec<&str> = cookie.trim().split('=').collect();
            if parts.len() == 2 && parts[0] == "md_session" {
                return Some(parts[1].to_string());
            }
        }
        None
    })
}

fn extract_token_from_bearer(headers: &HeaderMap) -> Option<String> {
    headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|h| {
        if h.starts_with("Bearer ") {
            Some(h[7..].trim().to_string())
        } else {
            None
        }
    })
}

pub fn validate_csrf(headers: &HeaderMap, method: &Method, auth_config: &AuthConfig) -> Result<(), &'static str> {
    if *method == Method::GET || *method == Method::HEAD || *method == Method::OPTIONS {
        return Ok(());
    }

    // 1. X-MD-CSRF başlığı yoxlanışı
    let csrf_header = headers.get("x-md-csrf").and_then(|v| v.to_str().ok());
    if csrf_header.is_none() || csrf_header.unwrap().trim().is_empty() {
        return Err("X-MD-CSRF başlığı çatışmır");
    }

    // 2. Origin / Referer uyğunluğu (əgər mövcuddursa)
    if let Some(origin_val) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let origin_url = reqwest::Url::parse(origin_val)
            .map_err(|_| "Etibarsız Origin URL formatı")?;

        let origin_host = origin_url.host_str().unwrap_or("");
        let origin_port = origin_url.port_or_known_default();
        let origin_scheme = origin_url.scheme();

        let mut matched = false;
        if let Some(host_val) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
            let (req_host, req_port) = match host_val.split_once(':') {
                Some((h, p)) => (h, p.parse::<u16>().ok()),
                None => (host_val, None),
            };

            if origin_host.eq_ignore_ascii_case(req_host) {
                if let Some(expected_p) = req_port {
                    if origin_port == Some(expected_p) {
                        matched = true;
                    }
                } else {
                    if origin_scheme == "http" && origin_port == Some(80) {
                        matched = true;
                    } else if origin_scheme == "https" && origin_port == Some(443) {
                        matched = true;
                    } else if origin_port.is_none() {
                        matched = true;
                    }
                }
            }
        }

        if !matched {
            for allowed in &auth_config.allowed_origins {
                if let Ok(allowed_url) = reqwest::Url::parse(allowed) {
                    if allowed_url.scheme() == origin_scheme
                        && allowed_url.host_str() == Some(origin_host)
                        && allowed_url.port_or_known_default() == origin_port
                    {
                        matched = true;
                        break;
                    }
                }
            }
        }

        if !matched {
            return Err("Origin sorğu ünvanı ilə uyğun gəlmir (CSRF rədd edildi)");
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Require Auth Middleware
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct VerifiedSession(pub String);

pub async fn require_auth_middleware(
    State(state): State<AppState>,
    mut req: Request<Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    let path = req.uri().path().to_string();
    let method = req.method().clone();

    // 1. İctimai statik fayllar
    if !path.starts_with("/api/") {
        return Ok(next.run(req).await);
    }

    // 2. Dəqiq ictimai auth istisnaları (yalnız müəyyən edilmiş metodlarla)
    let is_public_auth = (path == "/api/auth/status" && method == Method::GET)
        || (path == "/api/auth/setup" && method == Method::POST)
        || (path == "/api/auth/login" && method == Method::POST);

    if is_public_auth {
        // İctimai POST sorğularında belə CSRF başlığı tələb olunur
        if method == Method::POST {
            if let Err(e) = validate_csrf(req.headers(), &method, &state.auth_config) {
                eprintln!("[SECURITY] Auth CSRF rədd edildi: {} ({})", e, path);
                return Err(StatusCode::FORBIDDEN);
            }
        }
        return Ok(next.run(req).await);
    }

    // 3. Mutasiya edən qorunan sorğularda mütləq CSRF yoxlanışı
    if let Err(e) = validate_csrf(req.headers(), &method, &state.auth_config) {
        eprintln!("[SECURITY] CSRF rədd edildi: {} ({})", e, path);
        return Err(StatusCode::FORBIDDEN);
    }

    // 4. Setup tamamlanıbmı?
    let count_res: Result<i64, _> = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&state.db)
        .await;

    match count_res {
        Ok(0) => {
            // Setup hələ aparılmayıb
            let mut res = Json(serde_json::json!({ "error": "setup_required", "setup_required": true })).into_response();
            *res.status_mut() = StatusCode::UNAUTHORIZED;
            return Ok(res);
        }
        Err(e) => {
            eprintln!("[ERROR] require_auth_middleware DB xətası: {}", e);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        _ => {}
    }

    // 5. Tokenin çıxarılması (HttpOnly cookie və ya Bearer)
    let token_opt = extract_token_from_cookie(req.headers())
        .or_else(|| extract_token_from_bearer(req.headers()));

    let raw_token = match token_opt {
        Some(t) => t,
        None => return Err(StatusCode::UNAUTHORIZED),
    };

    let token_hash = hash_token(&raw_token);

    // 6. Sessiyanın yoxlanması (və 7 günlük müddət yoxlanışı)
    let session_row: Result<Option<(String,)>, _> = sqlx::query_as(
        "SELECT username FROM sessions WHERE token_hash = ? AND datetime(created_at, '+7 days') > datetime('now')"
    )
    .bind(&token_hash)
    .fetch_optional(&state.db)
    .await;

    match session_row {
        Ok(Some(_)) => {
            req.extensions_mut().insert(VerifiedSession(token_hash));
            Ok(next.run(req).await)
        },
        Ok(None) => {
            // Vaxtı bitmiş və ya tapılmayan sessiyanı təmizlə
            let _ = sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
                .bind(&token_hash)
                .execute(&state.db)
                .await;
            Err(StatusCode::UNAUTHORIZED)
        }
        Err(e) => {
            eprintln!("[ERROR] Sessiya axtarılarkən DB xətası: {}", e);
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

/// Vaxtı bitmiş sessiyaları SQLite-dan təmizləyir; aktiv sessiyaları qoruyur.
pub async fn cleanup_expired_sessions(
    pool: &SqlitePool,
    now_unix_secs: i64,
    session_ttl_secs: i64,
) -> Result<u64, sqlx::Error> {
    let cutoff_unix = now_unix_secs.saturating_sub(session_ttl_secs);
    let res = sqlx::query("DELETE FROM sessions WHERE datetime(created_at) <= datetime(?, 'unixepoch')")
        .bind(cutoff_unix)
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
}

/// Dövri auth təmizliyi: rate-limit yaddaş qeydlərini və vaxtı bitmiş sessiyaları təmizləyir.
pub async fn start_auth_cleanup_loop(
    pool: SqlitePool,
    auth_config: Arc<AuthConfig>,
    interval: Duration,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let tick_dur = interval.max(Duration::from_millis(50));
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            biased;
            _ = async {
                while !*shutdown_rx.borrow() {
                    if shutdown_rx.changed().await.is_err() {
                        break;
                    }
                }
            } => {
                break;
            }
            _ = tokio::time::sleep(tick_dur) => {
                let _ = auth_config.cleanup_expired_rate_limits().await;
                let now_unix = auth_config.clock.now_unix_secs();
                let _ = cleanup_expired_sessions(&pool, now_unix, auth_config.session_ttl_secs).await;
            }
        }
    }
}
