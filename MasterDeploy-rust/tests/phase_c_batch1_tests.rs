use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use masterdeploy_rust::{
    auth::{self, AuthConfig},
    create_app,
    deploy::{finalize_deploy, get_deployment_logs_with_hook, update_logs_helper, DeploymentLogsQuery},
    executor::MockCommandExecutor,
    AppState,
};
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex as AsyncMutex;
use tower::ServiceExt;
use uuid::Uuid;

static ENV_MUTEX: OnceLock<AsyncMutex<()>> = OnceLock::new();

fn env_lock() -> &'static AsyncMutex<()> {
    ENV_MUTEX.get_or_init(|| AsyncMutex::new(()))
}

async fn setup_isolated_db() -> (SqlitePool, PathBuf) {
    let dir = std::env::temp_dir().join(format!("md_pcb1_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");

    let _guard = env_lock().lock().await;
    let pool = masterdeploy_rust::db::init_db_at(&db_path)
        .await
        .expect("init_db test mühitində uğurlu olmalıdır");
    auth::init_auth_tables(&pool).await.unwrap();

    (pool, dir)
}

async fn create_admin_cookie(pool: &SqlitePool) -> String {
    let raw_token = Uuid::new_v4().to_string();
    let token_hash = auth::hash_token(&raw_token);
    sqlx::query("INSERT OR IGNORE INTO users (id, username, password_hash) VALUES (?, 'admin', 'hash')")
        .bind(Uuid::new_v4().to_string())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sessions (token_hash, username) VALUES (?, 'admin')")
        .bind(&token_hash)
        .execute(pool)
        .await
        .unwrap();
    format!("md_session={}", raw_token)
}

async fn insert_test_app(pool: &SqlitePool, app_id: &str) {
    sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status) VALUES ('srv-c1', 'Local', 'local', 'root', '', 'local')")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) VALUES (?, 'perf-app', 'https://github.com/org/repo.git', 'main', 3500, 'srv-c1', 'running')"
    )
    .bind(app_id)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn test_c1_list_deployments_returns_summary_without_logs_and_supports_pagination() {
    let (pool, dir) = setup_isolated_db().await;
    insert_test_app(&pool, "app-c1").await;
    let cookie = create_admin_cookie(&pool).await;

    let mut seeded_ids = Vec::new();
    for i in 0..25 {
        let dep_id = format!("dep-{:02}", i);
        seeded_ids.push(dep_id.clone());
        let big_log = format!("SECRET_HEAVY_LOG_PAYLOAD_{:02}_{}", i, "X".repeat(2048));
        sqlx::query(
            "INSERT INTO deployments (id, application_id, status, logs, created_at) VALUES (?, 'app-c1', 'success', ?, datetime('2026-12-03 10:00:00', ?))"
        )
        .bind(&dep_id)
        .bind(&big_log)
        .bind(format!("+{} seconds", i))
        .execute(&pool)
        .await
        .unwrap();
    }

    let state = AppState::new_with_executor(pool.clone(), Arc::new(MockCommandExecutor::new()), Arc::new(AuthConfig::default()));
    let app = create_app(state);

    let mut collected_ids = Vec::new();
    for (offset, expected_len) in [(0, 10), (10, 10), (20, 5)] {
        let req = Request::builder()
            .method(Method::GET)
            .uri(format!("/api/deployments/app-c1?limit=10&offset={}", offset))
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let total_hdr = resp.headers().get("x-total-count").and_then(|v| v.to_str().ok()).unwrap_or("");
        assert_eq!(total_hdr, "25", "X-Total-Count header must report 25");

        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let body_str = String::from_utf8_lossy(&bytes);
        assert!(
            !body_str.contains("SECRET_HEAVY_LOG_PAYLOAD"),
            "List endpoint must NOT return full deployment logs"
        );
        let items: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(items.len(), expected_len);
        for item in items {
            assert!(item.get("logs").is_none(), "Summary item must NOT expose `logs` field: {}", item);
            assert!(item.get("id").is_some());
            assert!(item.get("status").is_some());
            assert!(item.get("created_at").is_some());
            collected_ids.push(item["id"].as_str().unwrap().to_string());
        }
    }

    assert_eq!(collected_ids.len(), 25);
    // Expected newest first: dep-24 .. dep-00
    assert_eq!(collected_ids[0], "dep-24");
    assert_eq!(collected_ids[24], "dep-00");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c2_delta_logs_chunks_reconstruct_full_utf8_and_partial_lines() {
    let (pool, dir) = setup_isolated_db().await;
    insert_test_app(&pool, "app-c2").await;
    let cookie = create_admin_cookie(&pool).await;

    // Rich multi-byte UTF-8 + emojis + partial line without trailing newline
    let line_unit = "🚀 [MƏRHƏLƏ] Əməliyyat ödəniş şifrəsiz yığımı çəkir ✅ 🎉\n";
    let mut full_log = line_unit.repeat(24);
    full_log.push_str("Yarımçıq sətir hələ bitməyib: ğüşıöçə");

    sqlx::query(
        "INSERT INTO deployments (id, application_id, status, logs) VALUES ('dep-utf8', 'app-c2', 'building', ?)"
    )
    .bind(&full_log)
    .execute(&pool)
    .await
    .unwrap();

    let state = AppState::new_with_executor(pool.clone(), Arc::new(MockCommandExecutor::new()), Arc::new(AuthConfig::default()));
    let app = create_app(state);

    let mut offset = 0usize;
    let mut reconstructed = String::new();
    let mut iterations = 0usize;
    loop {
        iterations += 1;
        assert!(iterations < 100, "Infinite pagination loop detected");

        let req = Request::builder()
            .method(Method::GET)
            .uri(format!("/api/deployments/single/dep-utf8/logs?offset={}&limit=256", offset))
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "Delta logs endpoint must exist and return 200");
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

        assert_eq!(json["offset_unit"].as_str(), Some("bytes"));
        assert_eq!(json["reset"].as_bool(), Some(false));
        let chunk = json["chunk"].as_str().unwrap();
        assert!(!chunk.contains('\u{FFFD}'), "UTF-8 replacement char must NEVER appear in chunk");
        reconstructed.push_str(chunk);

        let next_offset = json["next_offset"].as_u64().unwrap() as usize;
        assert!(next_offset > offset || !json["has_more"].as_bool().unwrap());
        offset = next_offset;
        if !json["has_more"].as_bool().unwrap() {
            assert_eq!(offset, full_log.len());
            break;
        }
    }

    assert_eq!(reconstructed, full_log, "Reconstructed chunks must match full UTF-8 log byte-for-byte");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_delta_logs_invalid_offset_and_log_reset_handling() {
    let (pool, dir) = setup_isolated_db().await;
    insert_test_app(&pool, "app-c3").await;
    let cookie = create_admin_cookie(&pool).await;

    let initial_log = "🚀 Başlanğıc loqu\nSətir 2\n";
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES ('dep-reset', 'app-c3', 'building', ?)")
        .bind(initial_log)
        .execute(&pool)
        .await
        .unwrap();

    let state = AppState::new_with_executor(pool.clone(), Arc::new(MockCommandExecutor::new()), Arc::new(AuthConfig::default()));
    let app = create_app(state);

    // Case A: stale/large offset > total_bytes (simulates log reset / truncate)
    let req_stale = Request::builder()
        .method(Method::GET)
        .uri("/api/deployments/single/dep-reset/logs?offset=999999&limit=4096")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let resp_stale = app.clone().oneshot(req_stale).await.unwrap();
    assert_eq!(resp_stale.status(), StatusCode::OK);
    let body_stale: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(resp_stale.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(body_stale["reset"].as_bool(), Some(true));
    assert_eq!(body_stale["offset"].as_u64(), Some(0));
    assert_eq!(body_stale["chunk"].as_str(), Some(initial_log));
    assert_eq!(body_stale["next_offset"].as_u64(), Some(initial_log.len() as u64));

    // Case B: mid-UTF-8 byte offset (byte 1 inside 4-byte '🚀')
    let req_mid = Request::builder()
        .method(Method::GET)
        .uri("/api/deployments/single/dep-reset/logs?offset=1&limit=4096")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let resp_mid = app.clone().oneshot(req_mid).await.unwrap();
    assert_eq!(resp_mid.status(), StatusCode::OK);
    let body_mid: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(resp_mid.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(body_mid["reset"].as_bool(), Some(true));
    assert_eq!(body_mid["chunk"].as_str(), Some(initial_log));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c4_delta_logs_completion_and_cancellation_deliver_final_tail() {
    let (pool, dir) = setup_isolated_db().await;
    insert_test_app(&pool, "app-c4").await;
    let cookie = create_admin_cookie(&pool).await;

    let part1 = "Line 1\nLine 2\n";
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES ('dep-fin', 'app-c4', 'building', ?)")
        .bind(part1)
        .execute(&pool)
        .await
        .unwrap();

    let state = AppState::new_with_executor(pool.clone(), Arc::new(MockCommandExecutor::new()), Arc::new(AuthConfig::default()));
    let app = create_app(state);

    let req1 = Request::builder()
        .method(Method::GET)
        .uri("/api/deployments/single/dep-fin/logs?offset=0&limit=4096")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let b1: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(app.clone().oneshot(req1).await.unwrap().into_body(), 64 * 1024).await.unwrap()).unwrap();
    let off1 = b1["next_offset"].as_u64().unwrap();
    assert_eq!(b1["is_finished"].as_bool(), Some(false));

    // Append final tail & finalize as cancelled
    let part2 = "[CANCELLED] Final cancellation tail!\n";
    let full = format!("{}{}", part1, part2);
    sqlx::query("UPDATE deployments SET logs = ?, status = 'cancelled', finished_at = CURRENT_TIMESTAMP WHERE id = 'dep-fin'")
        .bind(&full)
        .execute(&pool)
        .await
        .unwrap();

    let req2 = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/deployments/single/dep-fin/logs?offset={}&limit=4096", off1))
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let b2: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(app.clone().oneshot(req2).await.unwrap().into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b2["status"].as_str(), Some("cancelled"));
    assert_eq!(b2["is_finished"].as_bool(), Some(true));
    assert_eq!(b2["chunk"].as_str(), Some(part2));
    assert_eq!(b2["has_more"].as_bool(), Some(false));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c5_delta_logs_auth_and_secret_masking() {
    let (pool, dir) = setup_isolated_db().await;
    insert_test_app(&pool, "app-c5").await;
    let cookie = create_admin_cookie(&pool).await;

    sqlx::query("INSERT INTO settings (key, value) VALUES ('github_token', 'ghp_SuperSecretDeltaToken123456')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES ('dep-sec', 'app-c5', 'success', 'Cloning https://x-access-token:ghp_SuperSecretDeltaToken123456@github.com/org/repo\nDone\n')")
        .execute(&pool)
        .await
        .unwrap();

    let state = AppState::new_with_executor(pool.clone(), Arc::new(MockCommandExecutor::new()), Arc::new(AuthConfig::default()));
    let app = create_app(state);

    // 1. Unauthenticated request must return 401
    let unauth_req = Request::builder()
        .method(Method::GET)
        .uri("/api/deployments/single/dep-sec/logs?offset=0")
        .body(Body::empty())
        .unwrap();
    let unauth_resp = app.clone().oneshot(unauth_req).await.unwrap();
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Authenticated request must mask secrets in chunk
    let auth_req = Request::builder()
        .method(Method::GET)
        .uri("/api/deployments/single/dep-sec/logs?offset=0")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let auth_resp = app.clone().oneshot(auth_req).await.unwrap();
    assert_eq!(auth_resp.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(auth_resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let chunk = body["chunk"].as_str().unwrap();
    assert!(!chunk.contains("ghp_SuperSecretDeltaToken123456"), "Secret token leaked in delta chunk: {}", chunk);
    assert!(chunk.contains("******"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c6_log_revision_reset_on_equal_length_and_longer_replacement() {
    let (pool, dir) = setup_isolated_db().await;
    insert_test_app(&pool, "app-c6").await;
    let cookie = create_admin_cookie(&pool).await;

    let line1 = "Alpha-Line-1\n"; // 13 bytes
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES ('dep-rev', 'app-c6', 'building', ?)")
        .bind(line1)
        .execute(&pool)
        .await
        .unwrap();

    let state = AppState::new_with_executor(pool.clone(), Arc::new(MockCommandExecutor::new()), Arc::new(AuthConfig::default()));
    let app = create_app(state);

    // 1. İlk oxunuş -> revision = 1, offset = 0..13
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/deployments/single/dep-rev/logs?offset=0&limit=4096")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let b1: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b1["revision"].as_i64(), Some(1));
    assert_eq!(b1["next_offset"].as_u64(), Some(13));
    assert_eq!(b1["reset"].as_bool(), Some(false));

    // 2. Normal append -> mövqe və revision (1) qorunmalıdır
    let appended = "Alpha-Line-1\nBeta-Line-2\n"; // 25 bytes
    sqlx::query("UPDATE deployments SET logs = ? WHERE id = 'dep-rev'")
        .bind(appended)
        .execute(&pool)
        .await
        .unwrap();

    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/deployments/single/dep-rev/logs?offset=13&limit=4096&revision=1")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let b2: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b2["revision"].as_i64(), Some(1), "Normal append must preserve revision=1");
    assert_eq!(b2["reset"].as_bool(), Some(false));
    assert_eq!(b2["offset"].as_u64(), Some(13));
    assert_eq!(b2["next_offset"].as_u64(), Some(25));
    assert_eq!(b2["chunk"].as_str(), Some("Beta-Line-2\n"));

    // 3. Eyni ölçülü (25 bayt) əvəzlənmə -> uzunluq eyni qalsa da revision=2 olmalı və köhnə revision reset almalıdır
    let same_len_replacement = "REPLACED-EQUAL-LENGTH-25\n";
    assert_eq!(same_len_replacement.len(), appended.len());
    sqlx::query("UPDATE deployments SET logs = ? WHERE id = 'dep-rev'")
        .bind(same_len_replacement)
        .execute(&pool)
        .await
        .unwrap();

    let r3 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/deployments/single/dep-rev/logs?offset=25&limit=4096&revision=1")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let b3: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r3.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b3["revision"].as_i64(), Some(2), "Equal-length replacement must increment revision");
    assert_eq!(b3["reset"].as_bool(), Some(true), "Stale revision=1 must receive reset=true");
    assert_eq!(b3["reset_reason"].as_str(), Some("revision_mismatch"));
    assert_eq!(b3["offset"].as_u64(), Some(0));
    assert_eq!(b3["next_offset"].as_u64(), Some(25));
    assert_eq!(b3["chunk"].as_str(), Some(same_len_replacement));

    // 4. Daha uzun (45 bayt) mətnlə tam əvəzlənmə -> offset <= total_bytes olsa belə revision=3 və reset=true
    let longer_replacement = "NEW-LONGER-TEXT-REPLACED-LOG-123456789012345\n";
    assert!(longer_replacement.len() > same_len_replacement.len());
    sqlx::query("UPDATE deployments SET logs = ? WHERE id = 'dep-rev'")
        .bind(longer_replacement)
        .execute(&pool)
        .await
        .unwrap();

    let r4 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/deployments/single/dep-rev/logs?offset=10&limit=4096&revision=2")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let b4: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r4.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b4["revision"].as_i64(), Some(3), "Longer replacement must increment revision to 3");
    assert_eq!(b4["reset"].as_bool(), Some(true), "Stale revision=2 with longer log must receive reset=true");
    assert_eq!(b4["reset_reason"].as_str(), Some("revision_mismatch"));
    assert_eq!(b4["offset"].as_u64(), Some(0));
    assert_eq!(b4["next_offset"].as_u64(), Some(longer_replacement.len() as u64));
    assert_eq!(b4["chunk"].as_str(), Some(longer_replacement));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c7_atomic_snapshot_consistency_under_concurrent_write() {
    let (pool, dir) = setup_isolated_db().await;
    insert_test_app(&pool, "app-c7").await;

    let initial_logs = "A".repeat(400);
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES ('dep-snap', 'app-c7', 'building', ?)")
        .bind(&initial_logs)
        .execute(&pool)
        .await
        .unwrap();

    let pool_for_hook = pool.clone();
    let snap_resp = get_deployment_logs_with_hook(
        &pool,
        "dep-snap",
        &DeploymentLogsQuery {
            offset: Some(0),
            limit: Some(256),
            revision: Some(1),
        },
        move || async move {
            // Metadata oxunuşu ilə chunk oxunuşu arasında paralel yazma:
            // Həm status/finished_at dəyişir, həm də logs tam fərqli və daha uzun mətnlə əvəzlənir.
            let concurrent_logs = format!("CONCURRENT_REPLACED_{}", "Z".repeat(880));
            sqlx::query(
                "UPDATE deployments SET logs = ?, status = 'success', finished_at = CURRENT_TIMESTAMP WHERE id = 'dep-snap'"
            )
            .bind(&concurrent_logs)
            .execute(&pool_for_hook)
            .await
            .expect("Concurrent writer update must succeed under WAL snapshot");
        },
    )
    .await
    .expect("Snapshot reader must succeed");

    // Cavabdakı bütün sahələr (status, finished_at, revision, total_bytes, has_more, next_offset, chunk)
    // EYNİ DB snapshot-una (ilkin 400 baytlıq 'building' snapshot-una) aid olmalıdır!
    assert_eq!(snap_resp.status, "building", "Status must reflect snapshot before concurrent write");
    assert!(snap_resp.finished_at.is_none(), "finished_at must remain None in snapshot 1");
    assert!(!snap_resp.is_finished);
    assert_eq!(snap_resp.revision, 1);
    assert_eq!(snap_resp.total_bytes, 400);
    assert_eq!(snap_resp.next_offset, 256);
    assert!(snap_resp.has_more);
    assert_eq!(snap_resp.chunk, "A".repeat(256), "Chunk must NOT mix with concurrent write");

    // Növbəti sorğu artıq commit edilmiş yeni snapshot-u (revision=2, status='success') görür və clean reset verir
    let next_resp = get_deployment_logs_with_hook(
        &pool,
        "dep-snap",
        &DeploymentLogsQuery {
            offset: Some(256),
            limit: Some(2048),
            revision: Some(1),
        },
        || async {},
    )
    .await
    .unwrap();
    assert_eq!(next_resp.status, "success");
    assert!(next_resp.is_finished);
    assert_eq!(next_resp.revision, 2);
    assert!(next_resp.reset);
    assert!(next_resp.chunk.starts_with("CONCURRENT_REPLACED_"));
    assert_eq!(next_resp.total_bytes, 900);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c8_secret_spanning_chunk_boundary_masked_without_leak_or_duplication() {
    let (pool, dir) = setup_isolated_db().await;
    insert_test_app(&pool, "app-c8").await;
    let cookie = create_admin_cookie(&pool).await;

    let tok1 = "ghp_BoundarySplitSecretToken_987654321";
    let tok2 = "ghp_UrlBoundarySecret_112233";
    let tok3 = "gho_LegacyPrefixTokenAcross768Boundary";
    let pg_pw = "PgBoundarySecret_456789";

    sqlx::query("INSERT INTO settings (key, value) VALUES ('github_token', ?)")
        .bind(tok1)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO postgres_databases (id, server_id, app_name, db_name, db_user, db_password, port, connection_string) \
         VALUES ('pg-c8', 'srv-c1', 'pgtest', 'appdb', 'postgres', ?, 5432, 'postgresql://postgres:x@127.0.0.1:5432/appdb')"
    )
    .bind(pg_pw)
    .execute(&pool)
    .await
    .unwrap();

    // Limit = 256 olan chunk sərhədlərinin düz üstünə düşən (256, 512, 768, 1024) sirlər quraşdırırıq
    let mut raw_log = String::new();
    raw_log.push_str(&"A".repeat(246)); // tok1 byte 246..284 -> 256 sərhədini kəsir
    raw_log.push_str(tok1);
    raw_log.push('\n');
    while raw_log.len() < 485 {
        raw_log.push('B');
    }
    raw_log.push('\n'); // byte 486
    raw_log.push_str(&format!("https://x-access-token:{}@github.com/org/repo\n", tok2)); // 512 sərhədini kəsir
    while raw_log.len() < 755 {
        raw_log.push('C');
    }
    raw_log.push('\n'); // byte 756
    raw_log.push_str(tok3); // 768 sərhədini kəsir
    raw_log.push('\n');
    while raw_log.len() < 1013 {
        raw_log.push('D');
    }
    raw_log.push('\n'); // byte 1014
    raw_log.push_str(pg_pw); // 1024 sərhədini kəsir
    raw_log.push_str("\n[END_MARK]\n");

    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES ('dep-sec-bound', 'app-c8', 'success', ?)")
        .bind(&raw_log)
        .execute(&pool)
        .await
        .unwrap();

    let state = AppState::new_with_executor(pool.clone(), Arc::new(MockCommandExecutor::new()), Arc::new(AuthConfig::default()));
    let app = create_app(state);

    let mut offset = 0usize;
    let mut combined = String::new();
    for _ in 0..32 {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("/api/deployments/single/dep-sec-bound/logs?offset={}&limit=256&revision=1", offset))
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
        combined.push_str(body["chunk"].as_str().unwrap());
        offset = body["next_offset"].as_u64().unwrap() as usize;
        if !body["has_more"].as_bool().unwrap() {
            assert_eq!(offset, raw_log.len());
            break;
        }
    }

    for leaked_frag in [
        tok1,
        "BoundarySplitSecret",
        "SecretToken_987654321",
        tok2,
        "UrlBoundarySecret",
        "Secret_112233",
        tok3,
        "LegacyPrefixToken",
        "Across768Boundary",
        pg_pw,
        "PgBoundarySecret",
        "Secret_456789",
    ] {
        assert!(
            !combined.contains(leaked_frag),
            "Secret fragment `{}` leaked across chunk boundary in combined output: {}",
            leaked_frag,
            combined
        );
    }

    assert!(!combined.contains("************"), "Mask token must not duplicate across chunk boundaries: {}", combined);
    assert!(combined.contains("https://x-access-token:******@github.com/org/repo"));
    assert!(combined.contains("[END_MARK]"));

    // Müxtəlif chunk ölçüləri (257, 259, 263, 271) ilə tokenlərin müxtəlif nöqtələrdən bölünməsini yoxlayırıq
    for step_limit in [257usize, 259, 263, 271] {
        let mut off = 0usize;
        let mut rebuilt = String::new();
        for _ in 0..32 {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::GET)
                        .uri(format!("/api/deployments/single/dep-sec-bound/logs?offset={}&limit={}&revision=1", off, step_limit))
                        .header(header::COOKIE, &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let body: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
            rebuilt.push_str(body["chunk"].as_str().unwrap());
            off = body["next_offset"].as_u64().unwrap() as usize;
            if !body["has_more"].as_bool().unwrap() {
                assert_eq!(off, raw_log.len());
                break;
            }
        }
        assert_eq!(rebuilt, combined, "Rebuilt masked log must stay identical across chunk split limit={}", step_limit);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c9_cancelled_before_final_flush_stays_unfinished_until_finished_at() {
    let (pool, dir) = setup_isolated_db().await;
    insert_test_app(&pool, "app-c9").await;
    let cookie = create_admin_cookie(&pool).await;
    let executor: Arc<dyn masterdeploy_rust::executor::CommandExecutor> = Arc::new(MockCommandExecutor::new());

    let part1 = "Step 1: Building...\n";
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES ('dep-cflush', 'app-c9', 'building', ?)")
        .bind(part1)
        .execute(&pool)
        .await
        .unwrap();

    let state = AppState::new_with_executor(pool.clone(), executor.clone(), Arc::new(AuthConfig::default()));
    let app = create_app(state);

    // 1. Aktiv build zamanı offset oxunur
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/deployments/single/dep-cflush/logs?offset=0&limit=4096")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let b1: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b1["is_finished"].as_bool(), Some(false));
    let off1 = b1["next_offset"].as_u64().unwrap();

    // 2. `/cancel` statusu `cancelled` edir, amma worker hələ son loqu yazmayıb (`finished_at IS NULL`)
    sqlx::query("UPDATE deployments SET status = 'cancelled' WHERE id = 'dep-cflush'")
        .execute(&pool)
        .await
        .unwrap();

    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/deployments/single/dep-cflush/logs?offset={}&limit=4096&revision=1", off1))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let b2: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b2["status"].as_str(), Some("cancelled"));
    assert!(b2["finished_at"].is_null());
    assert_eq!(
        b2["is_finished"].as_bool(),
        Some(false),
        "is_finished MUST stay false after cancel until final flush sets finished_at"
    );

    // 3. Worker son ləğv loqlarını yazır və `finalize_deploy` `finished_at` möhürünü vurur
    let tail = "[CANCELLED] Container cleanup complete.\n";
    let full = format!("{}{}", part1, tail);
    update_logs_helper(&pool, "dep-cflush", &full).await.unwrap();
    finalize_deploy(&pool, &executor, "dep-cflush", "app-c9", "cancelled").await;

    let r3 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/deployments/single/dep-cflush/logs?offset={}&limit=4096&revision=1", off1))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let b3: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r3.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b3["status"].as_str(), Some("cancelled"));
    assert!(!b3["finished_at"].is_null());
    assert_eq!(b3["is_finished"].as_bool(), Some(true));
    assert_eq!(b3["has_more"].as_bool(), Some(false));
    assert_eq!(b3["chunk"].as_str(), Some(tail));

    let _ = std::fs::remove_dir_all(&dir);
}
