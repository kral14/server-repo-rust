use crate::AppState;
use axum::{
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/plugins/wireguard/status",
            get(|| async { call(json!({"op":"status"})).await }),
        )
        .route("/api/plugins/wireguard/control", post(control))
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Install,
    Stop,
    Add { name: String },
    Revoke { id: u8 },
}

type Response = Result<Json<Value>, (StatusCode, &'static str)>;
async fn control(Json(action): Json<Action>) -> Response {
    let data = match action {
        Action::Install => json!({"op":"install"}),
        Action::Stop => json!({"op":"stop"}),
        Action::Add { name } => json!({"op":"add","name":name}),
        Action::Revoke { id } => json!({"op":"revoke","id":id}),
    };
    call(data).await
}

#[cfg(unix)]
async fn call(data: Value) -> Response {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let unavailable = (
        StatusCode::SERVICE_UNAVAILABLE,
        "WireGuard xidməti əlçatan deyil",
    );
    let task = async {
        let mut sock = tokio::net::UnixStream::connect("/run/mdwg/control.sock")
            .await
            .map_err(|_| unavailable)?;
        let mut msg = serde_json::to_vec(&data).map_err(|_| unavailable)?;
        msg.push(b'\n');
        sock.write_all(&msg).await.map_err(|_| unavailable)?;
        let mut buf = Vec::new();
        sock.take(131072)
            .read_to_end(&mut buf)
            .await
            .map_err(|_| unavailable)?;
        let body: Value = serde_json::from_slice(&buf).map_err(|_| unavailable)?;
        if body.get("error").is_some() {
            return Err((
                StatusCode::CONFLICT,
                "Əməliyyat alınmadı. Modulun vəziyyətini və cihaz adını yoxlayın.",
            ));
        }
        Ok(Json(body))
    };
    tokio::time::timeout(std::time::Duration::from_secs(15), task)
        .await
        .map_err(|_| unavailable)?
}
#[cfg(not(unix))]
async fn call(_: Value) -> Response {
    Err((
        StatusCode::SERVICE_UNAVAILABLE,
        "WireGuard üçün Linux xidməti tələb olunur",
    ))
}
#[test]
fn control_only_accepts_known_operations() {
    assert!(serde_json::from_str::<Action>(r#"{"op":"add","name":"phone"}"#).is_ok());
    assert!(serde_json::from_str::<Action>(r#"{"op":"add","name":"phone","ip":"other"}"#).is_err());
    assert!(serde_json::from_str::<Action>(r#"{"op":"status"}"#).is_err());
}
