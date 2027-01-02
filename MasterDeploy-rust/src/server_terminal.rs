//! Authenticated, same-origin SSH sessions. Only terminal bytes cross the socket.
use crate::{auth::VerifiedSession, models::Server, ssh, utils::add_activity_log_pro, AppState};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::Response,
    Extension,
};
use serde::Deserialize;
use std::{
    collections::HashSet,
    process::Stdio,
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
    time::{timeout, Instant},
};

const TOOLS: &[&str] = &[
    "docker", "git", "curl", "unzip", "htop", "jq", "rsync", "wget",
];
const INSTALL: &str = include_str!("server_tools.sh");
const PROTOCOL: &str = "md-ssh-v1";
static SLOTS: Semaphore = Semaphore::const_new(12);
static INSTALLING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
pub(crate) struct InstallGuard(String);
impl InstallGuard {
    pub fn acquire(ip: &str) -> Result<Self, String> {
        let host = ip.trim().to_ascii_lowercase();
        if !INSTALLING.lock().unwrap().insert(host.clone()) {
            return Err("Bu serverdə artıq quraşdırma gedir.".into());
        }
        Ok(Self(host))
    }
}
impl Drop for InstallGuard {
    fn drop(&mut self) {
        INSTALLING.lock().unwrap().remove(&self.0);
    }
}
const RUN_AS_ROOT: &str =
    "if [ \"$(id -u)\" = 0 ]; then exec bash -s \"$@\"; else exec sudo -n bash -s \"$@\"; fi";
fn install_command(items: &[String]) -> Result<String, String> {
    if items.is_empty()
        || items.len() > TOOLS.len()
        || items.iter().any(|t| !TOOLS.contains(&t.as_str()))
        || items.iter().collect::<HashSet<_>>().len() != items.len()
    {
        return Err("Alət siyahısı yanlışdır.".into());
    }
    Ok(format!("set -- {}; {}", items.join(" "), RUN_AS_ROOT))
}
pub(crate) fn setup_command() -> String {
    format!(
        "(set -- docker git curl; {}) <<'MD_PREPARE_APP_HOST'\n{}\nMD_PREPARE_APP_HOST",
        RUN_AS_ROOT,
        INSTALL.replace('\r', "")
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    mode: String,
    ip: String,
    user: String,
    tools: Vec<String>,
    cols: u16,
    rows: u16,
}
#[derive(Deserialize)]
struct Size {
    cols: u16,
    rows: u16,
}
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let Some(origin) = headers.get(header::ORIGIN).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    if host.is_empty() || host.contains(['/', '@', ' ']) {
        return false;
    }
    origin.eq_ignore_ascii_case(&format!("https://{host}"))
        || (origin.eq_ignore_ascii_case(&format!("http://{host}"))
            && (host.starts_with("127.0.0.1:")
                || host.starts_with("localhost:")
                || host.starts_with("[::1]:")
                || matches!(host, "localhost" | "127.0.0.1" | "[::1]")))
}
pub(crate) async fn upgrade(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Extension(session): Extension<VerifiedSession>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    // A browser upgrade is a GET. Require both an exact Origin and an explicit subprotocol.
    if !same_origin(&headers)
        || headers
            .get(header::SEC_WEBSOCKET_PROTOCOL)
            .and_then(|h| h.to_str().ok())
            != Some(PROTOCOL)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let permit = SLOTS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    Ok(ws
        .protocols([PROTOCOL])
        .max_message_size(65536)
        .max_frame_size(65536)
        .on_upgrade(move |mut socket| async move {
            let _permit = permit;
            let result = run(&mut socket, state, id, session).await;
            let status = match result {
                Ok(code) => serde_json::json!({"exit":code}),
                Err(e) => serde_json::json!({"error":e}),
            };
            send(&mut socket, Message::Text(status.to_string())).await;
            send(&mut socket, Message::Close(None)).await;
        }))
}
async fn send(socket: &mut WebSocket, msg: Message) -> bool {
    matches!(
        timeout(Duration::from_secs(6), socket.send(msg)).await,
        Ok(Ok(()))
    )
}

#[cfg(target_os = "linux")]
mod pty {
    use nix::{
        fcntl::{fcntl, FcntlArg, FdFlag, OFlag},
        pty::{openpty, Winsize},
        sys::signal::{kill, Signal},
        unistd::{write, Pid},
    };
    use std::{
        io,
        os::fd::{AsRawFd, OwnedFd},
    };
    use tokio::{io::unix::AsyncFd, process::Command};
    pub struct Input(AsyncFd<OwnedFd>);
    impl Input {
        pub fn attach(cmd: &mut Command, cols: u16, rows: u16) -> io::Result<Self> {
            let size = Winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let pair = openpty(Some(&size), None)?;
            // OpenSSH snapshots these settings for the remote PTY before putting its
            // own stdin in raw mode. Preserve ECHO and ISIG for the login shell.
            for fd in [&pair.master, &pair.slave] {
                fcntl(fd.as_raw_fd(), FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
            }
            fcntl(
                pair.master.as_raw_fd(),
                FcntlArg::F_SETFL(OFlag::O_NONBLOCK),
            )?;
            cmd.stdin(std::process::Stdio::from(pair.slave));
            Ok(Self(AsyncFd::new(pair.master)?))
        }
        pub async fn input(&self, mut buf: &[u8]) -> io::Result<()> {
            while !buf.is_empty() {
                let mut guard = self.0.writable().await?;
                if let Ok(n) = guard.try_io(|fd| write(fd.get_ref(), buf).map_err(io::Error::from))
                {
                    let n = n?;
                    if n == 0 {
                        return Err(io::ErrorKind::WriteZero.into());
                    }
                    buf = &buf[n..];
                }
            }
            Ok(())
        }
        pub fn resize(&self, pid: u32, cols: u16, rows: u16) -> io::Result<()> {
            nix::ioctl_write_ptr_bad!(set_size, nix::libc::TIOCSWINSZ, Winsize);
            let size = Winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // SAFETY: this FD stays owned by Input and TIOCSWINSZ reads just this winsize.
            unsafe {
                set_size(self.0.as_raw_fd(), &size)?;
            }
            kill(Pid::from_raw(pid as i32), Signal::SIGWINCH)?;
            Ok(())
        }
    }
}

async fn valid_session(state: &AppState, session: &VerifiedSession) -> bool {
    sqlx::query_scalar::<_,i64>("SELECT 1 FROM sessions WHERE token_hash=? AND datetime(created_at,'+7 days')>datetime('now')")
        .bind(&session.0).fetch_optional(&state.db).await.ok().flatten()==Some(1)
}
fn valid_target(server: &Server) -> bool {
    let host = &server.ip;
    let user = &server.ssh_user;
    !ssh::is_local_server(server)
        && !host.is_empty()
        && !host.starts_with('-')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:_".contains(&b))
        && !user.is_empty()
        && !user.starts_with('-')
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn io_error(_: std::io::Error) -> String {
    "SSH kanalı ilə əlaqə kəsildi.".into()
}
async fn run(
    socket: &mut WebSocket,
    state: AppState,
    id: String,
    session: VerifiedSession,
) -> Result<i32, String> {
    let Ok(Some(Ok(Message::Text(msg)))) = timeout(Duration::from_secs(10), socket.recv()).await
    else {
        return Err("Bağlantı vaxtı bitdi.".into());
    };
    let start: Start = serde_json::from_str(&msg).map_err(|_| "Yanlış terminal sorğusu.")?;
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id=?")
        .bind(&id)
        .fetch_one(&state.db)
        .await
        .map_err(|_| "Server tapılmadı.")?;
    if !valid_target(&server) || start.ip != server.ip || start.user != server.ssh_user {
        return Err("SSH ünvanı və ya istifadəçi dəyişib. Server siyahısını yenilə.".into());
    }
    let shell = start.mode == "shell";
    let cols = start.cols.clamp(20, 500);
    let rows = start.rows.clamp(5, 200);
    let remote = match start.mode.as_str() {
        "shell" if start.tools.is_empty() => {
            format!("stty sane cols {cols} rows {rows} && exec \"$SHELL\" -l")
        }
        "install" => install_command(&start.tools)?,
        _ => return Err("Əməliyyat dəstəklənmir.".into()),
    };
    let _guard = if shell {
        None
    } else {
        Some(InstallGuard::acquire(&server.ip)?)
    };
    let pin = ssh::prepare_known_hosts_guard(&state.db, &server, true)
        .await?
        .ok_or("SSH kimliyi təsdiqlənməyib.")?;
    let key = ssh::resolve_server_ssh_key_guard_async(&state.db, &server, "md_console").await?;
    if !valid_session(&state, &session).await {
        return Err("Panel sessiyası bitdi.".into());
    }
    let mut cmd = Command::new("ssh");
    cmd.kill_on_drop(true)
        .env("TERM", "xterm-256color")
        .args([
            "-F",
            "none",
            "-e",
            "none",
            "-oBatchMode=yes",
            "-oConnectTimeout=12",
            "-oServerAliveInterval=10",
            "-oServerAliveCountMax=3",
            "-oIdentitiesOnly=yes",
            "-oIdentityAgent=none",
            "-oStrictHostKeyChecking=yes",
            "-oGlobalKnownHostsFile=none",
            "-oClearAllForwardings=yes",
            "-oForwardAgent=no",
            "-oUpdateHostKeys=no",
        ])
        .arg(format!("-oUserKnownHostsFile=\"{}\"", pin.path()))
        .args([
            "-i",
            key.path(),
            if shell { "-tt" } else { "-T" },
            "-l",
            &server.ssh_user,
            "--",
            &server.ip,
            &remote,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "linux")]
    let pty = if shell {
        Some(pty::Input::attach(&mut cmd, cols, rows).map_err(io_error)?)
    } else {
        None
    };
    let mut child = cmd.spawn().map_err(|_| "SSH müştərisi işə düşmədi.")?;
    drop(cmd);
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    if !shell {
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(INSTALL.replace('\r', "").as_bytes())
            .await
            .map_err(io_error)?;
        stdin.shutdown().await.map_err(io_error)?;
    }
    let activity = if shell {
        "SSH terminalı".to_string()
    } else {
        format!("Quraşdırma · {}", start.tools.join(", "))
    };
    add_activity_log_pro(
        &state.db,
        &format!("{} · {} · sorğu göndərildi", server.ip, activity),
        "ssh",
        Some("servers"),
        None,
        Some(&id),
        None,
    )
    .await;
    let mut tick = tokio::time::interval(Duration::from_secs(10));
    let started = Instant::now();
    let mut active = started;
    let mut connected = true;
    let (mut stdout, mut stderr) = ([0u8; 8192], [0u8; 4096]);
    let (mut reading, mut errors) = (true, true);
    let mut diagnostic = String::new();
    while reading || errors {
        if shell && !connected {
            return Err("Terminal bağlandı.".into());
        }
        tokio::select! {
            chunk=out.read(&mut stdout),if reading=>{
                let n=chunk.map_err(io_error)?;
                reading=n>0;
                if connected && reading {connected=send(socket,Message::Binary(stdout[..n].to_vec())).await}
            }
            chunk=err.read(&mut stderr),if errors=>{
                let n=chunk.map_err(io_error)?;
                errors=n>0;
                if n>0 && diagnostic.len()<8192 {diagnostic.push_str(&String::from_utf8_lossy(&stderr[..n]))}
                if connected && errors {connected=send(socket,Message::Binary(stderr[..n].to_vec())).await}
            }
            next=socket.recv(),if connected=>match next{
                Some(Ok(Message::Binary(data))) if shell=>{
                    active=Instant::now();
                    #[cfg(target_os="linux")]
                    let input=pty.as_ref().unwrap().input(&data);
                    #[cfg(not(target_os="linux"))]
                    let input=child.stdin.as_mut().unwrap().write_all(&data);
                    timeout(Duration::from_secs(5),input).await.map_err(|_|"SSH cavab vermir.")?.map_err(io_error)?;
                }
                Some(Ok(Message::Text(msg))) if shell=>{
                    let size:Size=serde_json::from_str(&msg).map_err(|_|"Ölçü yanlışdır.")?;
                    #[cfg(target_os="linux")]
                    if let Some(pid)=child.id(){pty.as_ref().unwrap().resize(pid,size.cols.clamp(20,500),size.rows.clamp(5,200)).map_err(io_error)?;}
                    #[cfg(not(target_os="linux"))]
                    let _=(size.cols,size.rows);
                }
                Some(Ok(Message::Ping(_)|Message::Pong(_)))=>{},
                _=>connected=false,
            },
            _=tick.tick()=>{
                if shell && active.elapsed()>Duration::from_secs(900){return Err("15 dəqiqə əməliyyat olmadığı üçün sessiya bitdi.".into())}
                if !shell && started.elapsed()>Duration::from_secs(1800){return Err("30 dəqiqə keçdi. Serverdə paketlərin vəziyyətini yoxla.".into())}
                if connected && !valid_session(&state,&session).await{
                    if shell{return Err("Panel sessiyası bitdi.".into())}
                    send(socket,Message::Close(None)).await;
                    connected=false;
                }
                if connected {connected=send(socket,Message::Ping(vec![])).await}
            }
        }
    }
    let code = timeout(Duration::from_secs(5), child.wait())
        .await
        .map_err(|_| "SSH yekun cavab vermədi.")?
        .map_err(io_error)?
        .code()
        .unwrap_or(-1);
    if code == 255 && ssh::stderr_indicates_host_key_mismatch(&diagnostic) {
        ssh::record_host_key_mismatch_from_stderr(&state.db, &server, &diagnostic).await;
    }
    add_activity_log_pro(
        &state.db,
        &format!("{} · {} · çıxış kodu {}", server.ip, activity, code),
        "ssh",
        Some("servers"),
        None,
        Some(&id),
        None,
    )
    .await;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_packages_only() {
        assert!(install_command(&["git".into(), "docker".into()]).is_ok());
        for items in [
            vec![],
            vec!["git; pwd".into()],
            vec!["curl".into(), "curl".into()],
            vec!["--option".into()],
        ] {
            assert!(install_command(&items).is_err());
        }
    }
    #[test]
    fn lock_per_host() {
        let guard = InstallGuard::acquire("test-host").unwrap();
        assert!(InstallGuard::acquire("TEST-HOST").is_err());
        drop(guard);
        assert!(InstallGuard::acquire("test-host").is_ok());
    }
    #[test]
    fn secure_origin_required() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "example.org".parse().unwrap());
        assert!(!same_origin(&h));
        for origin in ["http://example.org", "https://other.org", "null"] {
            h.insert(header::ORIGIN, origin.parse().unwrap());
            assert!(!same_origin(&h));
        }
        h.insert(header::ORIGIN, "https://example.org".parse().unwrap());
        assert!(same_origin(&h));
    }
}
