use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use masterdeploy_rust::auth::{
    init_auth_tables, start_auth_cleanup_loop, AuthClock, AuthConfig,
};
use masterdeploy_rust::{create_app, AppState};
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tokio::sync::{watch};
use tokio::time::{Duration, Instant};
use tower::ServiceExt;
use uuid::Uuid;

struct MockAuthClock {
    base_instant: Instant,
    base_unix: i64,
    offset_secs: AtomicI64,
}

impl MockAuthClock {
    fn new(base_unix: i64) -> Self {
        Self {
            base_instant: Instant::now(),
            base_unix,
            offset_secs: AtomicI64::new(0),
        }
    }

    fn advance(&self, secs: i64) {
        self.offset_secs.fetch_add(secs, Ordering::SeqCst);
    }
}

impl AuthClock for MockAuthClock {
    fn now_instant(&self) -> Instant {
        let off = self.offset_secs.load(Ordering::SeqCst).max(0) as u64;
        self.base_instant + Duration::from_secs(off)
    }

    fn now_unix_secs(&self) -> i64 {
        self.base_unix + self.offset_secs.load(Ordering::SeqCst)
    }
}

async fn setup_isolated_db() -> (SqlitePool, PathBuf) {
    let dir = std::env::temp_dir().join(format!("md_pcb4_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");

    let pool = masterdeploy_rust::db::init_db_at(&db_path).await.unwrap();
    init_auth_tables(&pool).await.unwrap();
    (pool, dir)
}

#[tokio::test]
async fn test_c4_1_auth_rate_limit_cleanup_eviction_and_active_block_protection() {
    let clock = Arc::new(MockAuthClock::new(1_765_000_000));
    let auth = AuthConfig::new()
        .with_clock(clock.clone())
        .with_rate_limit_bounds(300, 5, 50);

    // 1. Aktiv bloklanmış IP (5 uğursuz cəhd) + qismən xəbərdarlıqlı 49 IP
    for _ in 0..5 {
        auth.record_failed_attempt("10.0.0.1").await;
    }
    assert!(
        auth.check_rate_limit("10.0.0.1").await.is_err(),
        "Active block must return 429"
    );

    for i in 2..=50 {
        auth.record_failed_attempt(&format!("10.0.0.{}", i)).await;
    }
    assert_eq!(auth.rate_limiter_len().await, 50);

    // 2. 100s keçdikdə cleanup HEÇ BİR aktiv qeydi silməməlidir
    clock.advance(100);
    let removed_early = auth.cleanup_expired_rate_limits().await;
    assert_eq!(removed_early, 0);
    assert!(auth.check_rate_limit("10.0.0.1").await.is_err());

    // 3. Yeni 60 fərqli IP gəldikdə tutum (50) qorunur, amma aktiv bloklama ("10.0.0.1") QORUNUR
    for i in 100..160 {
        auth.record_failed_attempt(&format!("10.1.0.{}", i)).await;
    }
    assert!(
        auth.rate_limiter_len().await <= 50,
        "rate_limiter map must remain bounded <= max_entries"
    );
    assert!(
        auth.check_rate_limit("10.0.0.1").await.is_err(),
        "Active block MUST be preserved during non-blocked eviction"
    );

    // 4. Pəncərə (300s) bitdikdən sonra cleanup bütün köhnə qeydləri təmizləyir
    clock.advance(301);
    let cleaned = auth.cleanup_expired_rate_limits().await;
    assert!(cleaned > 0);
    assert_eq!(auth.rate_limiter_len().await, 0);
    assert!(
        auth.check_rate_limit("10.0.0.1").await.is_ok(),
        "Expired block must allow attempts after window expires"
    );
}

#[tokio::test]
async fn test_c4_2_expired_sessions_periodic_cleanup_preserves_active_sessions() {
    let (pool, dir) = setup_isolated_db().await;
    let base_unix: i64 = 1_765_000_000;
    let clock = Arc::new(MockAuthClock::new(base_unix));
    let auth_cfg = Arc::new(AuthConfig::new().with_clock(clock.clone()));

    sqlx::query("INSERT INTO users (id, username, password_hash) VALUES ('u1', 'admin', 'hash')")
        .execute(&pool)
        .await
        .unwrap();

    // 200 vaxtı bitmiş sessiya (8 gün əvvəl) + 25 aktiv sessiya (1 gün əvvəl)
    let mut expired_tokens = Vec::new();
    for i in 0..200 {
        let raw = format!("expired-tok-{}", i);
        let hash = masterdeploy_rust::auth::hash_token(&raw);
        sqlx::query("INSERT INTO sessions (token_hash, username, created_at) VALUES (?, 'admin', datetime(?, 'unixepoch'))")
            .bind(&hash)
            .bind(base_unix - 8 * 86400)
            .execute(&pool)
            .await
            .unwrap();
        if i == 0 {
            expired_tokens.push(raw);
        }
    }

    let mut active_tokens = Vec::new();
    for i in 0..25 {
        let raw = format!("active-tok-{}", i);
        let hash = masterdeploy_rust::auth::hash_token(&raw);
        // SQLite datetime('now') middleware yoxlaması üçün aktiv tokeni hazırkı zamana yaxın qoyuruq
        sqlx::query("INSERT INTO sessions (token_hash, username, created_at) VALUES (?, 'admin', datetime('now', '-1 day'))")
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();
        if i == 0 {
            active_tokens.push(raw);
        }
    }

    // Dövri cleanup loop-u işə salıb 1 dövrədən sonra shutdown edirik
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let loop_handle = tokio::spawn(start_auth_cleanup_loop(
        pool.clone(),
        auth_cfg.clone(),
        Duration::from_millis(60),
        shutdown_rx,
    ));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
            .fetch_one(&pool)
            .await
            .unwrap();
        if cnt == 25 {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "Periodic cleanup did not prune expired sessions (left: {})", cnt);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let _ = shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(1), loop_handle)
        .await
        .expect("Auth cleanup loop must stop promptly on shutdown")
        .unwrap();

    // Aktiv sessiya hələ də işləməlidir, vaxtı bitmiş sessiya 401 qaytarmalıdır
    let app = create_app(AppState::new_with_probe_manager(
        pool.clone(),
        Arc::new(masterdeploy_rust::executor::MockCommandExecutor::new()),
        auth_cfg,
        Arc::new(masterdeploy_rust::status_probe::StatusProbeManager::new()),
    ));

    let ok_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/applications")
                .header(header::COOKIE, format!("md_session={}", active_tokens[0]))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);

    let unauth_resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/applications")
                .header(header::COOKIE, format!("md_session={}", expired_tokens[0]))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c4_7_saturated_blocks_survive_ip_churn_and_expire() {
    let clock = Arc::new(MockAuthClock::new(1_765_000_000));
    let auth = AuthConfig::new().with_clock(clock.clone()).with_rate_limit_bounds(300, 2, 2);
    for ip in ["blocked-a", "blocked-b"] {
        auth.record_failed_attempt(ip).await;
        auth.record_failed_attempt(ip).await;
    }
    for n in 0..100 {
        let ip = format!("new-{n}");
        assert!(auth.check_rate_limit(&ip).await.is_err());
        // Simulate an already-admitted request finishing after saturation.
        auth.record_failed_attempt(&ip).await;
        assert_eq!(auth.rate_limiter_len().await, 2);
        assert!(auth.check_rate_limit("blocked-a").await.is_err());
        assert!(auth.check_rate_limit("blocked-b").await.is_err());
    }
    clock.advance(301);
    assert!(auth.check_rate_limit("new-client").await.is_ok());
    auth.record_failed_attempt("new-client").await;
    assert_eq!(auth.rate_limiter_len().await, 1);
}

