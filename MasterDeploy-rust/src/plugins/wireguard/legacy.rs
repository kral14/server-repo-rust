// Only legacy installations already managed by the panel's local Docker engine.
// Never mount the engine socket into the VPN or grant access to host networking.
use super::*;
use std::{net::Ipv4Addr, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    sync::Mutex,
    time::{sleep, timeout},
};

const IMAGE:&str="ghcr.io/kral14/server-repo-rust@sha256:1fb6224f1730d404d4f9e543d078c6fae6d224f662fe56c0de595a5e96ead34a";
const ENGINE: &str = "Docker xidməti cavab vermir.";
const SERVICE: &str = "WireGuard xidməti hazır deyil.";
const OTHER: &str = "mdwg adı başqa konteynerə aiddir.";
static JOB: Mutex<Option<&'static str>> = Mutex::const_new(None);
type ResultText<T> = Result<T, &'static str>;

pub(super) fn available() -> bool {
    cfg!(target_os = "linux")
        && Path::new("/var/run/docker.sock").exists()
        && !Path::new(crate::system::HOST_UPDATER_SOCKET).exists()
        && Path::new("/.dockerenv").exists()
}
async fn docker(args: &[&str], input: Option<&Value>) -> ResultText<String> {
    let mut child = Command::new("docker")
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ENGINE)?;
    let mut pipe = child.stdin.take().ok_or(ENGINE)?;
    if let Some(body) = input {
        pipe.write_all(format!("{}\n", body).as_bytes())
            .await
            .map_err(|_| SERVICE)?;
    }
    drop(pipe);
    let seconds = if args[0] == "pull" { 180 } else { 22 };
    let out = timeout(Duration::from_secs(seconds), child.wait_with_output())
        .await
        .map_err(|_| ENGINE)?
        .map_err(|_| ENGINE)?;
    if !out.status.success() {
        return Err(ENGINE);
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
async fn managed() -> ResultText<bool> {
    let name = docker(
        &[
            "ps",
            "-a",
            "--filter",
            "name=^/mdwg$",
            "--format",
            "{{.Names}}",
        ],
        None,
    )
    .await?;
    if name.is_empty() {
        return Ok(false);
    }
    if name != "mdwg"
        || docker(&["inspect", "-f", "{{.Config.Image}}", "mdwg"], None).await? != IMAGE
    {
        return Err(OTHER);
    }
    Ok(true)
}
async fn connect(name: &str) -> ResultText<()> {
    let attached = docker(
        &[
            "inspect",
            "-f",
            "{{if index .NetworkSettings.Networks \"md-vpn\"}}yes{{end}}",
            name,
        ],
        None,
    )
    .await?;
    if attached != "yes" {
        docker(&["network", "connect", "md-vpn", name], None)
            .await
            .map_err(|_| "md-vpn şəbəkəsinə qoşulmaq olmadı.")?;
    }
    Ok(())
}
pub async fn restore_network() {
    if available() && matches!(managed().await, Ok(true)) {
        if let Err(e) = connect("masterdeploy").await {
            eprintln!("WireGuard: {e}");
        }
    }
}
async fn relay(data: &Value) -> ResultText<Value> {
    let raw = docker(
        &[
            "exec",
            "-i",
            "mdwg",
            "socat",
            "-t",
            "15",
            "-",
            "UNIX-CONNECT:/run/mdwg/control.sock",
        ],
        Some(data),
    )
    .await
    .map_err(|_| SERVICE)?;
    let body: Value = serde_json::from_str(&raw).map_err(|_| SERVICE)?;
    if body.get("error").is_some() {
        return Err("WireGuard əməliyyatı alınmadı. Əməliyyat jurnalını yoxlayın.");
    }
    Ok(body)
}
pub(super) async fn request(data: Value) -> Response {
    if !managed().await.map_err(|e| (StatusCode::CONFLICT, e))? {
        return Err((StatusCode::CONFLICT, SERVICE));
    }
    relay(&data)
        .await
        .map(Json)
        .map_err(|e| (StatusCode::CONFLICT, e))
}
async fn provision(ip: Ipv4Addr) -> ResultText<()> {
    let installed = managed().await?;
    if !installed {
        docker(&["pull", IMAGE], None)
            .await
            .map_err(|_| "WireGuard paketi endirilmədi. GHCR bağlantısını yoxlayın.")?;
    }
    if docker(&["network", "inspect", "md-vpn"], None)
        .await
        .is_err()
    {
        docker(&["network", "create", "md-vpn"], None).await?;
    }
    connect("masterdeploy").await?;
    let port = "WireGuard başlamadı. UDP 51820 portunu yoxlayın.";
    if installed {
        docker(&["start", "mdwg"], None).await.map_err(|_| port)?;
        connect("mdwg").await?;
    } else {
        docker(
            &[
                "run",
                "-d",
                "--name",
                "mdwg",
                "--restart",
                "unless-stopped",
                "--network",
                "md-vpn",
                "--cap-add",
                "NET_ADMIN",
                "--security-opt",
                "no-new-privileges",
                "-p",
                "51820:51820/udp",
                "-e",
                &format!("WG_ENDPOINT={ip}"),
                "-v",
                "/data/mdwg/state:/state",
                "-v",
                "/data/mdwg/control:/run/mdwg",
                IMAGE,
            ],
            None,
        )
        .await
        .map_err(|_| port)?;
    }
    for _ in 0..12 {
        sleep(Duration::from_millis(500)).await;
        if relay(&json!({"op":"status"})).await.is_ok() {
            relay(&json!({"op":"install"}))
                .await
                .map_err(|_| "WireGuard interfeysi yaranmadı. Linux kernel dəstəyini yoxlayın.")?;
            if relay(&json!({"op":"status"})).await?["enabled"] == true {
                return Ok(());
            }
            break;
        }
    }
    Err(SERVICE)
}
pub(super) async fn install(ip: Ipv4Addr) -> Response {
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() || ip.octets()[0] >= 240 {
        return Err((StatusCode::BAD_REQUEST, "Serverin IPv4 ünvanı yanlışdır."));
    }
    if let Ok(mut guard) = JOB.try_lock() {
        tokio::spawn(async move {
            *guard = provision(ip).await.err();
        });
    }
    Ok(Json(json!({"state":"installing"})))
}
pub(super) async fn status() -> Response {
    let Ok(job) = JOB.try_lock() else {
        return Ok(Json(json!({"state":"installing"})));
    };
    if let Some(message) = *job {
        return Ok(Json(json!({"state":"failed","message":message})));
    }
    drop(job);
    let body = match managed().await {
        Ok(false) => json!({"state":"not_installed"}),
        Err(message) => json!({"state":"failed","message":message}),
        Ok(true) => relay(&json!({"op":"status"}))
            .await
            .unwrap_or_else(|message| json!({"state":"failed","message":message})),
    };
    Ok(Json(body))
}
