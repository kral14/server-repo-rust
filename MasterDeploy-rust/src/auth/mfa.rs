use super::*;
use serde_json::{json, Value};
use totp_rs::{Algorithm, Secret, TOTP};

type Error = (StatusCode, Json<Value>);
fn fault(_: sqlx::Error) -> Error {
    err(StatusCode::INTERNAL_SERVER_ERROR, "Yaddaş xətası")
}
fn err(code: StatusCode, msg: &str) -> Error {
    (code, Json(json!({"error":msg})))
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub(super) async fn init(db: &SqlitePool) -> Result<(), sqlx::Error> {
    for q in [
        "CREATE TABLE IF NOT EXISTS mfa (uid TEXT PRIMARY KEY,secret BLOB NOT NULL,last_step INTEGER NOT NULL)",
        "CREATE TABLE IF NOT EXISTS mfa_pending (uid TEXT PRIMARY KEY,session TEXT NOT NULL,secret BLOB NOT NULL,expires INTEGER NOT NULL)",
        "CREATE TABLE IF NOT EXISTS mfa_backup (uid TEXT NOT NULL,digest TEXT NOT NULL,PRIMARY KEY(uid,digest))"
    ] {sqlx::query(q).execute(db).await?;}
    Ok(())
}
pub(crate) async fn ready(State(s): State<AppState>) -> StatusCode {
    match sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM users) AND NOT EXISTS(SELECT 1 FROM users u WHERE NOT EXISTS(SELECT 1 FROM mfa m WHERE m.uid=u.id))").fetch_one(&s.db).await{
        Ok(true)=>StatusCode::NO_CONTENT,_=>StatusCode::FORBIDDEN
    }
}
fn totp(secret: Vec<u8>) -> Result<TOTP, Error> {
    TOTP::new(
        Algorithm::SHA1,
        6,
        0,
        30,
        secret,
        Some("MasterDeploy".into()),
        "Administrator".into(),
    )
    .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "2FA xətası"))
}
fn step(t: &TOTP, code: &str) -> Option<i64> {
    let current = now() / 30;
    if code.len() != 6 || !code.bytes().all(|x| x.is_ascii_digit()) {
        return None;
    }
    [current, current - 1, current + 1]
        .into_iter()
        .find(|v| t.check(code, (*v * 30) as u64))
}
#[derive(serde::Deserialize)]
pub(super) struct Enrollment {
    password: Option<String>,
    code: Option<String>,
}

pub(super) async fn enroll(
    State(s): State<AppState>,
    parts: axum::http::request::Parts,
    Json(data): Json<Enrollment>,
) -> Result<Json<Value>, Error> {
    let session = hash_token(
        &extract_token_from_cookie(&parts.headers)
            .ok_or_else(|| err(StatusCode::FORBIDDEN, "Sessiya yoxdur"))?,
    );
    let ip = extract_client_ip(
        &parts.headers,
        parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|c| c.0),
        &s.auth_config,
    );
    s.auth_config.check_rate_limit(&ip).await?;
    let (uid,hash,active):(String,String,bool)=sqlx::query_as("SELECT u.id,u.password_hash,EXISTS(SELECT 1 FROM mfa WHERE uid=u.id) FROM users u JOIN sessions s ON s.username=u.username WHERE s.token_hash=?")
        .bind(&session).fetch_one(&s.db).await.map_err(fault)?;
    if active {
        return Ok(Json(json!({"active":true})));
    }
    if let Some(password) = data.password {
        if !verify_password(password, hash).await {
            s.auth_config.record_failed_attempt(&ip).await;
            return Err(err(StatusCode::FORBIDDEN, "Parol yanlışdır"));
        }
        let secret = Secret::generate_secret()
            .to_bytes()
            .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Açar xətası"))?;
        let t = totp(secret.clone())?;
        let qr = t
            .get_qr_base64()
            .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "QR xətası"))?;
        sqlx::query(
            "INSERT OR REPLACE INTO mfa_pending(uid,session,secret,expires) VALUES(?,?,?,?)",
        )
        .bind(&uid)
        .bind(session)
        .bind(secret)
        .bind(now() + 600)
        .execute(&s.db)
        .await
        .map_err(fault)?;
        return Ok(Json(json!({"qr":qr,"key":t.get_secret_base32()})));
    }
    let Some(code) = data.code else {
        return Ok(Json(json!({"active":false})));
    };
    let mut tx = s.db.begin().await.map_err(fault)?;
    let secret: Vec<u8> = sqlx::query_scalar(
        "DELETE FROM mfa_pending WHERE uid=? AND session=? AND expires>? RETURNING secret",
    )
    .bind(&uid)
    .bind(&session)
    .bind(now())
    .fetch_optional(&mut *tx)
    .await
    .map_err(fault)?
    .ok_or_else(|| {
        err(
            StatusCode::CONFLICT,
            "QR kodun vaxtı bitib. Yenidən başlayın.",
        )
    })?;
    let Some(counter) = step(&totp(secret.clone())?, code.trim()) else {
        tx.rollback().await.map_err(fault)?;
        s.auth_config.record_failed_attempt(&ip).await;
        return Err(err(StatusCode::FORBIDDEN, "Təsdiq kodu yanlışdır"));
    };
    sqlx::query("INSERT INTO mfa VALUES(?,?,?)")
        .bind(&uid)
        .bind(secret)
        .bind(counter)
        .execute(&mut *tx)
        .await
        .map_err(fault)?;
    let mut codes = Vec::new();
    for _ in 0..8 {
        let code = Uuid::new_v4().simple().to_string();
        sqlx::query("INSERT INTO mfa_backup VALUES(?,?)")
            .bind(&uid)
            .bind(hash_token(&code))
            .execute(&mut *tx)
            .await
            .map_err(fault)?;
        codes.push(code);
    }
    sqlx::query("DELETE FROM sessions WHERE username=(SELECT username FROM users WHERE id=?) AND token_hash<>?").bind(uid).bind(session).execute(&mut *tx).await.map_err(fault)?;
    tx.commit().await.map_err(fault)?;
    Ok(Json(json!({"codes":codes})))
}

// The write transaction also serializes logins with enrollment and session invalidation.
pub(super) async fn issue(
    db: &SqlitePool,
    uid: &str,
    username: &str,
    token: &str,
    code: &str,
) -> Result<bool, Error> {
    let mut tx = db.begin().await.map_err(fault)?;
    sqlx::query("INSERT INTO sessions(token_hash,username) VALUES(?,?)")
        .bind(token)
        .bind(username)
        .execute(&mut *tx)
        .await
        .map_err(fault)?;
    let secret: Option<Vec<u8>> = sqlx::query_scalar("SELECT secret FROM mfa WHERE uid=?")
        .bind(uid)
        .fetch_optional(&mut *tx)
        .await
        .map_err(fault)?;
    if let Some(key) = secret {
        let result = if let Some(s) = step(&totp(key)?, code) {
            sqlx::query("UPDATE mfa SET last_step=? WHERE uid=? AND last_step<?")
                .bind(s)
                .bind(uid)
                .bind(s)
                .execute(&mut *tx)
                .await
        } else {
            sqlx::query("DELETE FROM mfa_backup WHERE uid=? AND digest=?")
                .bind(uid)
                .bind(hash_token(code))
                .execute(&mut *tx)
                .await
        }
        .map_err(fault)?;
        if result.rows_affected() != 1 {
            tx.rollback().await.map_err(fault)?;
            return Ok(false);
        }
    }
    tx.commit().await.map_err(fault)?;
    Ok(true)
}

#[derive(serde::Deserialize)]
pub(crate) struct KeyConfirmation {
    password: String,
    #[serde(default)]
    code: String,
}

pub(crate) async fn export_key(
    State(s): State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    headers: HeaderMap,
    Json(input): Json<KeyConfirmation>,
) -> Result<impl IntoResponse, Error> {
    let origin = headers.get("origin").and_then(|h| h.to_str().ok())
        .and_then(|v| reqwest::Url::parse(v).ok());
    if !origin.is_some_and(|url| url.scheme()=="https" ||
        (url.scheme()=="http" && matches!(url.host_str(),Some("localhost"|"127.0.0.1"|"[::1]")))) {
        return Err(err(StatusCode::FORBIDDEN,"HTTPS və ya lokal panel tələb olunur."));
    }
    let denied = || err(StatusCode::FORBIDDEN, "Parolu və aktivdirsə, yeni 2FA kodunu yoxlayın.");
    let token = extract_token_from_cookie(&headers).or_else(|| extract_token_from_bearer(&headers)).ok_or_else(denied)?;
    let session = hash_token(&token);
    let (uid, hash): (String,String) = sqlx::query_as(
        "SELECT u.id,u.password_hash FROM users u JOIN sessions s ON s.username=u.username WHERE s.token_hash=? AND datetime(s.created_at,'+7 days')>datetime('now')")
        .bind(&session).fetch_optional(&s.db).await.map_err(fault)?.ok_or_else(denied)?;
    let limit = format!("key-export:{uid}");
    s.auth_config.check_rate_limit(&limit).await?;
    s.auth_config.record_failed_attempt(&limit).await;
    if !verify_password(input.password, hash.clone()).await {return Err(denied());}
    let mut tx = s.db.begin().await.map_err(fault)?;
    let secret: Option<Vec<u8>> = sqlx::query_scalar("SELECT secret FROM mfa WHERE uid=?")
        .bind(&uid).fetch_optional(&mut *tx).await.map_err(fault)?;
    if let Some(key) = secret {
        let n=step(&totp(key)?,input.code.trim()).ok_or_else(denied)?;
        if sqlx::query("UPDATE mfa SET last_step=? WHERE uid=? AND last_step<?")
            .bind(n).bind(&uid).bind(n).execute(&mut *tx).await.map_err(fault)?.rows_affected()!=1 {
            return Err(denied());
        }
    }
    let value:String = sqlx::query_scalar(
        "SELECT k.private_key FROM ssh_keys k WHERE k.id=? AND EXISTS(SELECT 1 FROM users u JOIN sessions s ON s.username=u.username WHERE u.id=? AND u.password_hash=? AND s.token_hash=? AND datetime(s.created_at,'+7 days')>datetime('now'))")
        .bind(id).bind(uid).bind(hash).bind(session).fetch_optional(&mut *tx).await.map_err(fault)?
        .ok_or_else(||err(StatusCode::NOT_FOUND,"Açar və ya sessiya tapılmadı."))?;
    tx.commit().await.map_err(fault)?;
    s.auth_config.clear_failed_attempts(&limit).await;
    Ok(([("cache-control","private, no-store"),("x-content-type-options","nosniff"),
        ("content-type","application/octet-stream")],value))
}
