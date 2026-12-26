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
        .route("/api/plugins/wireguard/status", get(status))
        .route("/api/plugins/wireguard/control", post(control))
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Install {
        #[serde(default)]
        endpoint: Option<std::net::Ipv4Addr>,
    },
    Stop,
    Add {
        name: String,
    },
    Revoke {
        id: u8,
    },
}

type Response = Result<Json<Value>, (StatusCode, &'static str)>;
async fn host(action: &str, endpoint: Option<std::net::Ipv4Addr>) -> Value {
    let missing =
        json!({"state":"missing_helper","message":"VM-də mdupdate.service köməkçisini yeniləyin."});
    let secret = std::env::var("MD_UPDATE_SECRET").unwrap_or_default();
    if secret.trim().is_empty() {
        return missing;
    }
    let mut req = json!({"action":action,"auth":secret.trim()});
    if let Some(ip) = endpoint {
        req["endpoint"] = json!(ip);
    }
    match crate::system::send_host_updater_request(crate::system::HOST_UPDATER_SOCKET, &req).await {
        Ok((200 | 202, body)) => body,
        Ok((409, _)) => json!({"state":"busy"}),
        _ => missing,
    }
}
mod legacy;
pub use legacy::restore_network;
async fn status() -> Response {
    if legacy::available() {
        return legacy::status().await;
    }
    match call(json!({"op":"status"})).await {
        Err((StatusCode::SERVICE_UNAVAILABLE, _)) => Ok(Json(host("wireguard_status", None).await)),
        other => other,
    }
}
async fn control(Json(action): Json<Action>) -> Response {
    if legacy::available() {
        if let Action::Install { endpoint: Some(ip) } = &action {
            return legacy::install(*ip).await;
        }
        let msg = match action {
            Action::Install { .. } => json!({"op":"install"}),
            Action::Stop => json!({"op":"stop"}),
            Action::Add { name } => json!({"op":"add","name":name}),
            Action::Revoke { id } => json!({"op":"revoke","id":id}),
        };
        return legacy::request(msg).await;
    }
    let data = match action {
        Action::Install { endpoint } => match call(json!({"op":"install"})).await {
            Err((StatusCode::SERVICE_UNAVAILABLE, _)) => {
                let ip = endpoint
                    .ok_or((StatusCode::BAD_REQUEST, "Serverin IPv4 ünvanını daxil edin"))?;
                let res = host("wireguard_install", Some(ip)).await;
                return if res["state"] == "installing" {
                    Ok(Json(res))
                } else {
                    Err((
                        StatusCode::CONFLICT,
                        "Quraşdırma başlamadı. Host köməkçisini yoxlayın.",
                    ))
                };
            }
            result => return result,
        },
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
    assert!(serde_json::from_str::<Action>(r#"{"op":"install","endpoint":"192.0.2.4"}"#).is_ok());
    assert!(serde_json::from_str::<Action>(r#"{"op":"install","endpoint":"bad"}"#).is_err());
    assert!(serde_json::from_str::<Action>(r#"{"op":"install","image":"other"}"#).is_err());
    assert!(serde_json::from_str::<Action>(r#"{"op":"add","name":"phone"}"#).is_ok());
    assert!(serde_json::from_str::<Action>(r#"{"op":"add","name":"phone","ip":"other"}"#).is_err());
    assert!(serde_json::from_str::<Action>(r#"{"op":"status"}"#).is_err());
}
