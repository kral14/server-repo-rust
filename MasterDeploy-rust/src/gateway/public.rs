use super::{db_error, require_enabled, Error};
use crate::AppState;
use axum::{
    extract::{ConnectInfo, Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::SocketAddr;

#[derive(Deserialize, Serialize, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    pub slug: String,
    pub primary_id: String,
    pub backup_id: Option<String>,
    pub health: String,
}

fn valid(p: &Publication) -> bool {
    let label = p.slug.split('.').next().unwrap_or_default();
    if label != p.slug && label.starts_with("md-") {
        return false;
    }
    let slug = label.as_bytes();
    let domain_ok = p.slug.split_once('.').is_none_or(|(_, zone)| {
        zone.len() <= 190 && zone.contains('.') && zone.split('.').all(|part| {
            !part.is_empty() && part.len() <= 63 && !part.starts_with('-') && !part.ends_with('-')
                && part.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        })
    });
    domain_ok && (3..=32).contains(&slug.len())
        && !["demo", "admin", "www", "panel"].contains(&label)
        && slug[0].is_ascii_lowercase()
        && !label.ends_with('-')
        && slug
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && p.health.starts_with('/')
        && p.health.len() <= 96
        && !p.health.contains("..")
        && !p.health.contains("//")
        && p.health
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b))
        && p.backup_id.as_ref() != Some(&p.primary_id)
}
#[test]
fn cloudflare_routes_require_a_matching_fresh_zone() {
    let report = json!({"time": 1000.3, "cloudflare_zone": "mdgate.win"});
    assert!(zone_ready(&report, "mdgate.win", 1001.0));
    assert!(!zone_ready(&report, "else.win", 1001.0));
    assert!(!zone_ready(&report, "mdgate.win", 1091.0));
    let allowed = |slug: &str| valid(&Publication {
        slug: slug.into(), primary_id: "a".into(), backup_id: None, health: "/".into(),
    });
    assert!(allowed("lechek.mdgate.win"));
    assert!(allowed("md-funnel-10000"));
    for slug in ["www.mdgate.win","md-path-x.mdgate.win","bad..win","bad.foo/win.net","app.win","a-.mdgate.win"] {
        assert!(!allowed(slug));
    }
}

pub async fn init(pool: &sqlx::SqlitePool) -> Result<(), Error> {
    sqlx::query("CREATE TABLE IF NOT EXISTS gateway_public(slug TEXT PRIMARY KEY,primary_id TEXT NOT NULL,backup_id TEXT,health TEXT NOT NULL,revision TEXT NOT NULL)").execute(pool).await.map_err(db_error)?;
    sqlx::query("CREATE TABLE IF NOT EXISTS gateway_paused(slug TEXT PRIMARY KEY,primary_id TEXT NOT NULL,backup_id TEXT,health TEXT NOT NULL)").execute(pool).await.map_err(db_error)?;
    sqlx::query("CREATE TABLE IF NOT EXISTS gateway_public_checks(slug TEXT PRIMARY KEY,requested_at INTEGER NOT NULL)").execute(pool).await.map_err(db_error)?;
    Ok(())
}
async fn projects(s: &AppState) -> Result<Vec<(String, String)>, Error> {
    // Existing routes remain viewable/pausable/deletable; new publish strictly checks readiness in `publish()`.
    let mut apps = sqlx::query_as::<_, (String, String)>(
        "SELECT a.id, CASE WHEN s.ip IN ('local','localhost','127.0.0.1') THEN a.name
                ELSE a.name || ' · ' || s.name || ' (SSH)' END
         FROM applications a JOIN servers s ON s.id=a.server_id
         WHERE (s.ip IN ('local','localhost','127.0.0.1') OR
                (s.host_key_status='trusted' AND length(s.host_key_public)>0))
           AND a.port BETWEEN 1024 AND 65535 AND a.port NOT IN (2375,2376,51820)
           AND a.name NOT IN ('masterdeploy','mdwg','mdhttps','portainer')
           AND a.name NOT LIKE 'md-demo-%' ORDER BY a.name, s.name"
    ).fetch_all(&s.db).await.map_err(db_error)?;
    if std::env::var("MD_DEMO_HOST").is_ok() {
        apps.push(("@sample1".into(), "Sınaq · Əsas".into()));
        apps.push(("@sample2".into(), "Sınaq · Ehtiyat".into()));
    }
    Ok(apps)
}

async fn app_ready_for_publish(db: &sqlx::SqlitePool, app_id: &str) -> Result<bool, Error> {
    if matches!(app_id, "@sample1" | "@sample2") {
        return Ok(std::env::var("MD_DEMO_HOST").is_ok());
    }
    let row: Option<(String, Option<String>, Option<i64>)> = match sqlx::query_as(
        "SELECT status, COALESCE(NULLIF(active_service_kind, ''), service_kind), app_ready FROM applications WHERE id = ?",
    )
    .bind(app_id)
    .fetch_optional(db)
    .await
    {
        Ok(r) => r,
        Err(e) if e.to_string().contains("no such column: active_service_kind") => {
            match sqlx::query_as("SELECT status, service_kind, app_ready FROM applications WHERE id = ?")
                .bind(app_id)
                .fetch_optional(db)
                .await
            {
                Ok(r) => r,
                Err(e2) if e2.to_string().contains("no such column") => return Ok(false),
                Err(e2) => return Err(db_error(e2)),
            }
        }
        Err(e) if e.to_string().contains("no such column") => {
            // Legacy DB without readiness columns MUST NOT silently treat unknown as ready!
            return Ok(false);
        }
        Err(e) => return Err(db_error(e)),
    };
    let Some((status, service_kind, app_ready)) = row else {
        return Ok(false);
    };
    let is_web = service_kind
        .as_deref()
        .map(|s| s.trim().is_empty() || s.eq_ignore_ascii_case("web"))
        .unwrap_or(true);
    Ok(is_web && status == "running" && app_ready == Some(1))
}
async fn gateway_report() -> Option<Value> {
    let bytes = tokio::fs::read("/run/mdpublic/status.json").await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn zone_ready(report: &Value, zone: &str, now: f64) -> bool {
    report["cloudflare_zone"].as_str() == Some(zone)
        && report["time"].as_f64().is_some_and(|t| (now - t).abs() < 90.0)
}

pub async fn list(State(s): State<AppState>) -> Result<Json<Value>, Error> {
    require_enabled(&s.db).await?;
    let projects = projects(&s).await?;
    let entries = sqlx::query_as::<_, (String, String, Option<String>, String, String)>(
        "SELECT slug,primary_id,backup_id,health,revision FROM gateway_public ORDER BY slug",
    )
    .fetch_all(&s.db)
    .await
    .map_err(db_error)?;
    let paused = sqlx::query_as::<_, Publication>("SELECT slug,primary_id,backup_id,health FROM gateway_paused ORDER BY slug")
        .fetch_all(&s.db).await.map_err(db_error)?;
    let mut report = gateway_report().await;
    // Slugs can be reassigned while the host is still serving its previous snapshot.
    let entries: Vec<_> = entries.into_iter().map(|(slug, primary_id, backup_id, health, revision)| {
        if let Some(rows) = report.as_mut().and_then(|r| r.get_mut("routes")).and_then(Value::as_object_mut) {
            if rows.get(&slug).and_then(|r| r["revision"].as_str()).is_some_and(|rev| rev != revision) {
                rows.remove(&slug);
            }
        }
        Publication { slug, primary_id, backup_id, health }
    }).collect();
    Ok(Json(
        json!({"projects":projects,"routes":entries,"paused":paused,"report":report}),
    ))
}
pub async fn publish(
    State(s): State<AppState>,
    Json(p): Json<Publication>,
) -> Result<StatusCode, Error> {
    require_enabled(&s.db).await?;
    let apps = projects(&s).await?;
    if !valid(&p)
        || !apps.iter().any(|a| a.0 == p.primary_id)
        || p.backup_id
            .as_ref()
            .is_some_and(|id| !apps.iter().any(|a| &a.0 == id))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Ünvanı, yoxlama yolunu və layihələri yoxlayın.",
        ));
    }
    // Dotted keys are isolated from existing direct and Funnel slugs.
    if let Some((_, zone)) = p.slug.split_once('.') {
        let report = gateway_report().await.unwrap_or(Value::Null);
        let now = std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_secs_f64();
        if !zone_ready(&report, zone, now) {
            return Err((StatusCode::SERVICE_UNAVAILABLE, "Gateway domeni hazır deyil."));
        }
    }
    if !app_ready_for_publish(&s.db, &p.primary_id).await? {
        return Err((
            StatusCode::CONFLICT,
            "Bu layihə yeni ictimai link üçün hazır deyil (web xidməti running və HTTP hazırlığı təsdiqlənmiş olmalıdır).".into(),
        ));
    }
    if let Some(id) = &p.backup_id {
        if !app_ready_for_publish(&s.db, id).await? {
            return Err((
                StatusCode::CONFLICT,
                "Ehtiyat layihə hələ HTTP hazırlıq yoxlamasından keçməyib.".into(),
            ));
        }
        let sample = matches!((p.primary_id.as_str(), id.as_str()),
            ("@sample1", "@sample2") | ("@sample2", "@sample1"));
        if !sample {
            super::require_replica(&s.db, &p.primary_id, id).await?;
        }
    }
    let mut tx = s.db.begin().await.map_err(db_error)?;
    sqlx::query("DELETE FROM gateway_paused WHERE slug=? AND primary_id=?")
        .bind(&p.slug).bind(&p.primary_id).execute(&mut *tx).await.map_err(db_error)?;
    let result=sqlx::query("INSERT INTO gateway_public SELECT ?,?,?,?,? WHERE NOT EXISTS(SELECT 1 FROM gateway_paused WHERE slug=?) ON CONFLICT(slug) DO UPDATE SET backup_id=excluded.backup_id, health=excluded.health, revision=excluded.revision WHERE gateway_public.primary_id=excluded.primary_id")
 .bind(&p.slug).bind(p.primary_id).bind(p.backup_id).bind(p.health).bind(uuid::Uuid::new_v4().to_string()).bind(&p.slug).execute(&mut *tx).await.map_err(db_error)?;
    if result.rows_affected() == 0 {
        return Err((StatusCode::CONFLICT, "Ünvan başqa layihəyə aiddir."));
    }
    tx.commit().await.map_err(db_error)?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
pub struct LinkChange {
    primary_id: String,
    action: String,
}

pub async fn manage(State(s): State<AppState>, Path(slug): Path<String>, Json(change): Json<LinkChange>) -> Result<StatusCode, Error> {
    require_enabled(&s.db).await?;
    let mut tx = s.db.begin().await.map_err(db_error)?;
    let query = match change.action.as_str() {
        "pause" => "INSERT INTO gateway_paused SELECT slug,primary_id,backup_id,health FROM gateway_public WHERE slug=? AND primary_id=?",
        "delete" => "DELETE FROM gateway_paused WHERE slug=? AND primary_id=?",
        _ => return Err((StatusCode::BAD_REQUEST, "Əməliyyat düzgün deyil.")),
    };
    let paused = sqlx::query(query).bind(&slug).bind(&change.primary_id)
        .execute(&mut *tx).await.map_err(db_error)?.rows_affected();
    let active = sqlx::query("DELETE FROM gateway_public WHERE slug=? AND primary_id=?")
        .bind(&slug).bind(&change.primary_id).execute(&mut *tx).await.map_err(db_error)?.rows_affected();
    if paused + active == 0 {
        return Err((StatusCode::NOT_FOUND, "Layihənin linki tapılmadı."));
    }
    sqlx::query("DELETE FROM gateway_public_checks WHERE slug=?")
        .bind(&slug).execute(&mut *tx).await.map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn stop(
    State(s): State<AppState>,
    Path(slug): Path<String>,
) -> Result<StatusCode, Error> {
    require_enabled(&s.db).await?;
    sqlx::query("DELETE FROM gateway_public WHERE slug=?")
        .bind(&slug)
        .execute(&s.db)
        .await
        .map_err(db_error)?;
    let _ = sqlx::query("DELETE FROM gateway_public_checks WHERE slug=?")
        .bind(&slug)
        .execute(&s.db)
        .await;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn check_now(
    State(s): State<AppState>,
    Path(slug): Path<String>,
) -> Result<StatusCode, Error> {
    require_enabled(&s.db).await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM gateway_public WHERE slug=?)")
        .bind(&slug)
        .fetch_one(&s.db)
        .await
        .map_err(db_error)?;
    if !exists {
        return Err((StatusCode::NOT_FOUND, "Ünvan tapılmadı."));
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    sqlx::query(
        "INSERT INTO gateway_public_checks(slug, requested_at) VALUES(?, ?) \
         ON CONFLICT(slug) DO UPDATE SET requested_at = CASE \
             WHEN excluded.requested_at > gateway_public_checks.requested_at THEN excluded.requested_at \
             ELSE gateway_public_checks.requested_at + 1 \
         END",
    )
    .bind(&slug)
    .bind(now_ms)
    .execute(&s.db)
    .await
    .map_err(db_error)?;
    Ok(StatusCode::ACCEPTED)
}
// Only the publication gate consumes this host-written, read-only peer record.
// Never extend the application's global trusted proxy list from a route.
async fn gateway_peer(peer: std::net::IpAddr) -> bool {
    if std::env::var("MD_GATEWAY_PEER_FILE").as_deref() != Ok("1") { return false; }
    let Ok(record) = tokio::fs::read_to_string("/run/mdpublic/nginx-peer").await else { return false; };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    matches_peer(&record, peer, now)
}

fn matches_peer(record: &str, peer: std::net::IpAddr, now: u64) -> bool {
    let Some((ts, address)) = record.split_once(' ') else { return false; };
    let Ok(ts) = ts.parse::<u64>() else { return false; };
    now >= ts && now - ts < 90 && address.parse::<std::net::IpAddr>() == Ok(peer)
        && matches!(peer, std::net::IpAddr::V4(ip) if ip.is_private())
}

#[test]
fn gateway_peer_is_exact_and_expires() {
    let peer = "172.19.0.4".parse().unwrap();
    assert!(matches_peer("100 172.19.0.4", peer, 111));
    assert!(!matches_peer("100 172.19.0.4", peer, 190));
    assert!(!matches_peer("100 172.19.0.5", peer, 111));
    assert!(!matches_peer("150 172.19.0.4", peer, 111));
}

pub async fn gate(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(revision): Path<String>,
) -> StatusCode {
    if !s.auth_config.trusted_proxies.contains(&peer.ip()) && !gateway_peer(peer.ip()).await {
        eprintln!("Gateway authorization denied: proxy identity unavailable or expired");
        return StatusCode::FORBIDDEN;
    }
    // One SQLite snapshot for the plugin, route and application. Never reuse a past allow.
    let sql = "SELECT EXISTS(
        SELECT 1 FROM gateway_public g JOIN plugins p ON p.id='mastergateway' AND p.installed=1
        WHERE g.revision=? AND (g.primary_id IN ('@sample1','@sample2')
        OR EXISTS(SELECT 1 FROM applications a WHERE a.id=g.primary_id)))";
    for attempt in 0..3 {
        match sqlx::query_scalar::<_,bool>(sql).bind(&revision).fetch_one(&s.db).await {
            Ok(true) => return StatusCode::NO_CONTENT,
            Ok(false) => return StatusCode::FORBIDDEN,
            Err(e) => {
                // A transient schema change or lock must not masquerade as a revoked route.
                eprintln!("Gateway authorization database error: {e}");
                let transient = e.as_database_error().and_then(|err| err.code())
                    .and_then(|code| code.parse::<u32>().ok())
                    .is_some_and(|code| matches!(code & 255, 5 | 6 | 17));
                if !transient || attempt == 2 { break; }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        }
    }
    StatusCode::SERVICE_UNAVAILABLE
}
#[test]
fn public_validation() {
    let mut p = Publication {
        slug: "my-app".into(),
        primary_id: "1".into(),
        backup_id: None,
        health: "/health".into(),
    };
    assert!(valid(&p));
    for bad in [
        "demo", "_bad", "../a", "a;return", "bad.", "-ok", "ok-", "a\nb", "",
    ] {
        p.slug = bad.into();
        assert!(!valid(&p));
    }
    p.slug = "good".into();
    for bad in ["//host", "/../", "/;", "/\n", "http://host"] {
        p.health = bad.into();
        assert!(!valid(&p));
    }
    p.health = "/".into();
    p.backup_id = Some("1".into());
    assert!(!valid(&p));
}

#[tokio::test]
async fn public_check_now_is_project_scoped_and_monotonic() {
    use sqlx::sqlite::SqlitePoolOptions;

    let pool = SqlitePoolOptions::new()
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::query("CREATE TABLE plugins(id TEXT PRIMARY KEY, installed INTEGER NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO plugins VALUES('mastergateway', 1)")
        .execute(&pool)
        .await
        .unwrap();
    init(&pool).await.unwrap();
    sqlx::query("INSERT INTO gateway_public VALUES('app-a','p1',NULL,'/','rev-a')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO gateway_public VALUES('app-b','p2',NULL,'/','rev-b')")
        .execute(&pool)
        .await
        .unwrap();

    let state = AppState::new(pool.clone());

    let missing = check_now(State(state.clone()), Path("no-such".into())).await;
    assert_eq!(missing.unwrap_err().0, StatusCode::NOT_FOUND);

    let first = check_now(State(state.clone()), Path("app-a".into()))
        .await
        .unwrap();
    assert_eq!(first, StatusCode::ACCEPTED);

    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT slug, requested_at FROM gateway_public_checks ORDER BY slug")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "app-a");
    let first_ts = rows[0].1;

    check_now(State(state.clone()), Path("app-a".into()))
        .await
        .unwrap();
    let second_ts: i64 =
        sqlx::query_scalar("SELECT requested_at FROM gateway_public_checks WHERE slug='app-a'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(second_ts > first_ts);

    let change = |id: &str, action: &str| manage(State(state.clone()), Path("app-a".into()),
        Json(LinkChange { primary_id: id.into(), action: action.into() }));
    assert_eq!(change("p2", "pause").await.unwrap_err().0, StatusCode::NOT_FOUND);
    change("p1","pause").await.unwrap();
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT COUNT(*) FROM gateway_public WHERE slug='app-a'").fetch_one(&pool).await.unwrap(),0);
    assert_eq!(change("p2","delete").await.unwrap_err().0,StatusCode::NOT_FOUND);
    change("p1","delete").await.unwrap();
    sqlx::query("INSERT INTO gateway_public VALUES('app-a','p1',NULL,'/','rev-b')").execute(&pool).await.unwrap();
    check_now(State(state.clone()), Path("app-a".into())).await.unwrap();
    let del = stop(State(state), Path("app-a".into())).await.unwrap();
    assert_eq!(del, StatusCode::NO_CONTENT);
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM gateway_public_checks WHERE slug='app-a'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(left, 0);
}
