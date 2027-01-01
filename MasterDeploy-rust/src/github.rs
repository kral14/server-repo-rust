use crate::AppState;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
type ErrResp = (StatusCode, &'static str);
const DB: ErrResp = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "Profil bazası əlçatan deyil",
);
fn reply(data: Value) -> Response {
    ([("cache-control", "private, no-store")], Json(data)).into_response()
}
pub async fn for_app(db: &sqlx::SqlitePool, id: &str) -> Option<String> {
    sqlx::query_scalar::<_,Option<String>>("SELECT CASE WHEN a.github_profile IS NULL THEN (SELECT value FROM settings WHERE key='github_token') ELSE p.token END FROM applications a LEFT JOIN github_profiles p ON p.id=a.github_profile WHERE a.id=?")
        .bind(id).fetch_one(db).await.ok().flatten()
}
pub async fn for_profile(db: &sqlx::SqlitePool, profile: Option<&str>) -> Option<String> {
    match profile.map(str::trim).filter(|s| !s.is_empty() && *s != "default") {
        Some(pid) => sqlx::query_scalar::<_, String>("SELECT token FROM github_profiles WHERE id=?")
            .bind(pid).fetch_optional(db).await.ok().flatten(),
        None => sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key='github_token'")
            .fetch_optional(db).await.ok().flatten().filter(|t| !t.trim().is_empty()),
    }
}
pub async fn profiles(State(s): State<AppState>) -> Result<Response, ErrResp> {
    let rows:Vec<(String,String,String)>=sqlx::query_as("SELECT id,label,token FROM github_profiles UNION ALL SELECT 'default','Əsas profil',value FROM settings WHERE key='github_token' AND trim(value)!='' ORDER BY 2")
        .fetch_all(&s.db).await.map_err(|_|DB)?;
    Ok(reply(Value::Array(rows.into_iter().map(|(id,label,t)|json!({"id":id,"label":label,"mask":crate::utils::mask_github_token(&t)})).collect())))
}
async fn github(path: &str, token: &str) -> Result<Value, ErrResp> {
    let err = (StatusCode::BAD_GATEWAY, "GitHub ilə əlaqə alınmadı");
    let res = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|_| err)?
        .get(format!("https://api.github.com/{path}"))
        .header("User-Agent", "MasterDeploy")
        .bearer_auth(token.trim())
        .send()
        .await
        .map_err(|_| err)?;
    match res.status().as_u16() {
        200 => res.json().await.map_err(|_| err),
        401 => Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "GitHub tokeni etibarsızdır və ya vaxtı bitib",
        )),
        403 | 429 => Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "GitHub icazələrini, SSO və sorğu limitini yoxlayın",
        )),
        _ => Err(err),
    }
}
#[derive(serde::Deserialize)]
pub struct Input {
    pub label: String,
    pub token: String,
}
pub async fn add(State(s): State<AppState>, Json(i): Json<Input>) -> Result<Response, ErrResp> {
    let t = i.token.trim();
    if t.len() < 10
        || t.len() > 512
        || !t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || i.label.len() > 64
    {
        return Err((StatusCode::BAD_REQUEST, "Token və profil adını yoxlayın"));
    }
    let user = github("user", t).await?;
    let login = user["login"]
        .as_str()
        .ok_or((StatusCode::BAD_GATEWAY, "GitHub hesabı tapılmadı"))?;
    let id = uuid::Uuid::new_v4().to_string();
    let label = format!("{} @{login}", i.label.trim());
    sqlx::query("INSERT INTO github_profiles(id,label,token) VALUES(?,?,?)")
        .bind(&id)
        .bind(label)
        .bind(t)
        .execute(&s.db)
        .await
        .map_err(|_| {
            (
                StatusCode::CONFLICT,
                "Profil saxlanmadı. Token artıq əlavə edilmiş ola bilər.",
            )
        })?;
    Ok(reply(json!({"id":id})))
}
pub async fn remove(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ErrResp> {
    let r=sqlx::query("DELETE FROM github_profiles WHERE id=? AND NOT EXISTS(SELECT 1 FROM applications WHERE github_profile=?)").bind(&id).bind(&id).execute(&s.db).await.map_err(|_|DB)?;
    if r.rows_affected() == 0 {
        return Err((
            StatusCode::CONFLICT,
            "Profil layihədə istifadə olunur və ya tapılmadı",
        ));
    }
    Ok(reply(json!(true)))
}
#[derive(serde::Deserialize)]
pub struct Page {
    page: u32,
}
pub async fn repos(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<Page>,
) -> Result<Response, ErrResp> {
    let token: Option<String> = if id == "default" {
        sqlx::query_scalar("SELECT value FROM settings WHERE key='github_token'")
            .fetch_optional(&s.db)
            .await
    } else {
        sqlx::query_scalar("SELECT token FROM github_profiles WHERE id=?")
            .bind(id)
            .fetch_optional(&s.db)
            .await
    }
    .map_err(|_| DB)?;
    let t = token.ok_or((StatusCode::NOT_FOUND, "Profil tapılmadı"))?;
    let data = github(
        &format!(
            "user/repos?per_page=100&sort=updated&page={}",
            q.page.max(1)
        ),
        &t,
    )
    .await?;
    let items = data
        .as_array()
        .ok_or((StatusCode::BAD_GATEWAY, "GitHub cavabı oxunmadı"))?;
    Ok(reply(Value::Array(items.iter().map(|r|json!({"full_name":r["full_name"],"default_branch":r["default_branch"],"private":r["private"]})).collect())))
}
