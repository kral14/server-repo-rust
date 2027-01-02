use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::executor::CommandExecutor;
use crate::models::Server;

pub struct TempKeyGuard {
    path: String,
}

impl TempKeyGuard {
    pub fn new(path: String) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

impl Drop for TempKeyGuard {
    fn drop(&mut self) {
        if !self.path.is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub fn is_local_ip(ip: &str) -> bool {
    ip.trim().eq_ignore_ascii_case("local")
}

pub fn is_local_server(server: &Server) -> bool {
    is_local_ip(&server.ip)
}

pub fn resolve_ssh_keyscan_bin() -> String {
    if let Ok(env_bin) = std::env::var("MASTERDEPLOY_SSH_KEYSCAN_BIN") {
        let trimmed = env_bin.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if cfg!(target_os = "windows") {
        let sys_keyscan = "C:\\Windows\\System32\\OpenSSH\\ssh-keyscan.exe";
        if Path::new(sys_keyscan).exists() {
            return sys_keyscan.to_string();
        }
        "ssh-keyscan".to_string()
    } else {
        "ssh-keyscan".to_string()
    }
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;

    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("Keçərsiz base64 simvolu".to_string()),
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

fn base64_encode_nopad(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((input.len() * 4 + 2) / 3);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        }
    }
    out
}

/// Verilmiş OpenSSH public key sətrindən (məs: `ssh-ed25519 AAAA...`) SHA256 fingerprint hesablayır.
pub fn compute_openssh_sha256_fingerprint(public_key_line: &str) -> Result<(String, String, String), String> {
    let trimmed = public_key_line.trim();
    if trimmed.is_empty() {
        return Err("Host key boşdur".to_string());
    }

    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() < 2 {
        return Err("Host key formatı yanlışdır ('<algorithm> <base64>' gözlənilir)".to_string());
    }

    // `host alg b64` formatında da gələ bilər (ssh-keyscan çıxışı kimi)
    let (algo, b64) = if tokens.len() >= 3 && !is_ssh_key_algorithm(tokens[0]) && is_ssh_key_algorithm(tokens[1]) {
        (tokens[1], tokens[2])
    } else if is_ssh_key_algorithm(tokens[0]) {
        (tokens[0], tokens[1])
    } else {
        return Err(format!("Naməlum SSH host key alqoritmi: {}", tokens[0]));
    };

    let decoded = base64_decode(b64)?;
    if decoded.is_empty() {
        return Err("Host key base64 payload-ı boşdur".to_string());
    }

    let digest = Sha256::digest(&decoded);
    let fp = format!("SHA256:{}", base64_encode_nopad(&digest));
    let normalized_public = format!("{} {}", algo, b64);
    Ok((algo.to_string(), fp, normalized_public))
}

fn is_ssh_key_algorithm(s: &str) -> bool {
    matches!(
        s,
        "ssh-ed25519"
            | "ssh-rsa"
            | "ecdsa-sha2-nistp256"
            | "ecdsa-sha2-nistp384"
            | "ecdsa-sha2-nistp521"
            | "sk-ssh-ed25519@openssh.com"
            | "sk-ecdsa-sha2-nistp256@openssh.com"
    )
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProbedHostKey {
    pub algorithm: String,
    pub fingerprint: String,
    pub public_key: String,
}

fn pick_preferred_keyscan_line(stdout: &str) -> Option<(String, String, String)> {
    let mut candidates: Vec<(i32, String, String, String)> = Vec::new();
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Ok((algo, fp, pub_key)) = compute_openssh_sha256_fingerprint(line) {
            let priority = match algo.as_str() {
                "ssh-ed25519" => 0,
                a if a.starts_with("ecdsa-sha2-") => 1,
                "ssh-rsa" => 2,
                _ => 3,
            };
            candidates.push((priority, algo, fp, pub_key));
        }
    }
    candidates.sort_by_key(|c| c.0);
    candidates.into_iter().next().map(|(_, a, f, p)| (a, f, p))
}

#[cfg(target_os = "windows")]
fn windows_icacls_grant_arg() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "Administrator".to_string());
    let principal = match std::env::var("USERDOMAIN") {
        Ok(dom) if !dom.trim().is_empty() => format!("{}\\{}", dom.trim(), user),
        _ => user,
    };
    format!("{}:F", principal)
}

async fn apply_private_file_permissions_async(path: &str) {
    #[cfg(target_os = "windows")]
    {
        let grant = windows_icacls_grant_arg();
        let mut c = tokio::process::Command::new("icacls");
        c.kill_on_drop(true).args([path, "/inheritance:r", "/grant:r", &grant]);
        let _ = tokio::time::timeout(Duration::from_secs(5), c.output()).await;
    }

    #[cfg(not(target_os = "windows"))]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        let _ = tokio::fs::set_permissions(path, perms).await;
    }
}

pub async fn write_temp_ssh_key_async(prefix: &str, key_content: &str) -> Result<TempKeyGuard, String> {
    let trimmed_input = key_content.trim();
    if trimmed_input.is_empty() || trimmed_input == "local" {
        return Err("SSH açarı boşdur və ya təyin edilməyib".to_string());
    }

    let key_data = if trimmed_input.contains("BEGIN ") {
        key_content.to_string()
    } else {
        tokio::fs::read_to_string(trimmed_input)
            .await
            .unwrap_or_else(|_| key_content.to_string())
    };

    let normalized_key = key_data.replace("\r\n", "\n").replace('\r', "\n").trim().to_string();
    if normalized_key.is_empty() {
        return Err("SSH açar məzmunu boşdur".to_string());
    }
    let normalized_key = format!("{}\n", normalized_key);

    let temp_key_path = std::env::temp_dir()
        .join(format!("{}_{}.key", prefix, uuid::Uuid::new_v4()))
        .to_string_lossy()
        .into_owned();

    use tokio::io::AsyncWriteExt;
    let mut options = tokio::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&temp_key_path).await.map_err(|e| e.to_string())?;
    let guard = TempKeyGuard::new(temp_key_path);
    file.write_all(normalized_key.as_bytes()).await.map_err(|e| e.to_string())?;
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);
    apply_private_file_permissions_async(guard.path()).await;
    Ok(guard)
}

pub fn write_temp_ssh_key_guard(prefix: &str, key_content: &str) -> Result<TempKeyGuard, String> {
    let path = write_temp_ssh_key(prefix, key_content)?;
    Ok(TempKeyGuard::new(path))
}

pub fn write_temp_ssh_key(prefix: &str, key_content: &str) -> Result<String, String> {
    let temp_key_path = std::env::temp_dir()
        .join(format!("{}_{}.key", prefix, uuid::Uuid::new_v4()))
        .to_string_lossy()
        .into_owned();

    let key_data = if key_content.contains("BEGIN ") {
        key_content.to_string()
    } else {
        std::fs::read_to_string(key_content.trim()).unwrap_or_else(|_| key_content.to_string())
    };

    let normalized_key = key_data.replace("\r\n", "\n").replace('\r', "\n").trim().to_string() + "\n";
    if let Err(e) = std::fs::write(&temp_key_path, &normalized_key) {
        return Err(format!("Açar yazıla bilmədi: {}", e));
    }

    #[cfg(target_os = "windows")]
    {
        let grant = windows_icacls_grant_arg();
        let _ = std::process::Command::new("icacls")
            .args([&temp_key_path, "/inheritance:r", "/grant:r", &grant])
            .output();
    }

    #[cfg(not(target_os = "windows"))]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temp_key_path, std::fs::Permissions::from_mode(0o600));
    }

    Ok(temp_key_path)
}

/// Müvəqqəti `known_hosts` faylını RAII guard ilə yazır (`<ip> <algo> <base64>`).
pub async fn write_temp_known_hosts_async(ip: &str, public_key_line: &str) -> Result<TempKeyGuard, String> {
    let (_, _, normalized_pub) = compute_openssh_sha256_fingerprint(public_key_line)?;
    let entry = format!("{} {}\n", ip.trim(), normalized_pub);
    let path = std::env::temp_dir()
        .join(format!("md_known_hosts_{}.txt", uuid::Uuid::new_v4()))
        .to_string_lossy()
        .into_owned();

    tokio::fs::write(&path, entry.as_bytes())
        .await
        .map_err(|e| format!("Müvəqqəti known_hosts faylı yazıla bilmədi: {}", e))?;

    Ok(TempKeyGuard::new(path))
}

/// DB-dən server üçün effektiv SSH açar məzmununu həll edir (`ssh_key_id` prioritetli).
pub async fn resolve_server_ssh_key_content(db: &SqlitePool, server: &Server) -> Result<String, String> {
    let resolved = if let Some(ref kid) = server.ssh_key_id {
        let kid_trimmed = kid.trim();
        if !kid_trimmed.is_empty() {
            let db_key: Option<(String,)> = sqlx::query_as("SELECT private_key FROM ssh_keys WHERE id = ?")
                .bind(kid_trimmed)
                .fetch_optional(db)
                .await
                .map_err(|e| format!("SSH açarı bazadan oxunarkən xəta: {}", e))?;
            if let Some((pk,)) = db_key {
                if !pk.trim().is_empty() {
                    pk
                } else {
                    server.ssh_key.clone()
                }
            } else if !server.ssh_key.trim().is_empty() {
                server.ssh_key.clone()
            } else {
                return Err(format!("Serverə bağlı SSH açarı ('{}') bazada tapılmadı", kid_trimmed));
            }
        } else {
            server.ssh_key.clone()
        }
    } else {
        server.ssh_key.clone()
    };

    if resolved.trim().is_empty() {
        return Err("Server üçün SSH açarı təyin edilməyib".to_string());
    }
    Ok(resolved)
}

pub async fn resolve_server_ssh_key_guard_async(
    db: &SqlitePool,
    server: &Server,
    prefix: &str,
) -> Result<TempKeyGuard, String> {
    let key_content = resolve_server_ssh_key_content(db, server).await?;
    write_temp_ssh_key_async(prefix, &key_content).await
}

/// Serverin host açarını `ssh-keyscan` ilə oxuyub SHA256 fingerprint-ini hesablayır.
/// DİQQƏT: Bu funksiya nəticəni TƏKBAŞINA etibarlı (`trusted`) elan etmir!
pub async fn probe_server_host_key(ip: &str, timeout: Duration) -> Result<ProbedHostKey, String> {
    let trimmed_ip = ip.trim();
    if trimmed_ip.is_empty() || is_local_ip(trimmed_ip) {
        return Err("Lokal və ya boş server ünvanı üçün host key tələb olunmur".to_string());
    }

    let keyscan_bin = resolve_ssh_keyscan_bin();
    let mut cmd = tokio::process::Command::new(&keyscan_bin);
    cmd.kill_on_drop(true)
        .args(["-T", "5", "-t", "ed25519,ecdsa,rsa", trimmed_ip])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("ssh-keyscan başladıla bilmədi ('{}'): {}", keyscan_bin, e))?;

    let timeout_res = tokio::time::timeout(timeout, async {
        use tokio::io::AsyncReadExt;
        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();
        let out_fut = async {
            let mut buf = Vec::new();
            if let Some(ref mut r) = stdout {
                let _ = r.read_to_end(&mut buf).await;
            }
            buf
        };
        let err_fut = async {
            let mut buf = Vec::new();
            if let Some(ref mut r) = stderr {
                let _ = r.read_to_end(&mut buf).await;
            }
            buf
        };
        let (status, out_buf, err_buf) = tokio::join!(child.wait(), out_fut, err_fut);
        (status, out_buf, err_buf)
    })
    .await;

    let (status, out_buf, err_buf) = match timeout_res {
        Ok(res) => res,
        Err(_) => {
            crate::executor::terminate_process_tree(&mut child).await;
            return Err("ssh-keyscan zaman aşımına düşdü".to_string());
        }
    };

    let stdout_str = String::from_utf8_lossy(&out_buf).to_string();
    let stderr_str = String::from_utf8_lossy(&err_buf).to_string();

    if let Some((algorithm, fingerprint, public_key)) = pick_preferred_keyscan_line(&stdout_str) {
        return Ok(ProbedHostKey {
            algorithm,
            fingerprint,
            public_key,
        });
    }

    let exit_ok = status.map(|s| s.success()).unwrap_or(false);
    let err_detail = stderr_str.trim();
    Err(if !err_detail.is_empty() {
        format!("Host açarı oxuna bilmədi: {}", err_detail)
    } else if !exit_ok {
        "ssh-keyscan uğursuz oldu və ya server əlçatan deyil".to_string()
    } else {
        "Serverdən etibarlı SSH host açarı qaytarılmadı".to_string()
    })
}

pub async fn servers_has_host_key_columns(db: &SqlitePool) -> bool {
    sqlx::query("SELECT host_key_status FROM servers LIMIT 0")
        .execute(db)
        .await
        .is_ok()
}

/// DB-dəki server qeydinə əsasən `known_hosts` faylı hazırlayır və ya etibarsız/dəyişmiş açarı bloklayır.
pub async fn prepare_known_hosts_guard(
    db: &SqlitePool,
    server: &Server,
    enforce_host_key: bool,
) -> Result<Option<TempKeyGuard>, String> {
    if is_local_server(server) {
        return Ok(None);
    }

    if !servers_has_host_key_columns(db).await {
        if enforce_host_key {
            return Err(format!(
                "SSH_HOST_KEY_UNVERIFIED: '{}' ({}) serveri üçün host açarı sütunu tapılmadı; zəhmət olmasa DB miqrasiyasını tamamlayın.",
                server.name, server.ip
            ));
        }
        return Ok(None);
    }

    let row: Option<(String, Option<String>, Option<String>)> = if !server.id.trim().is_empty() {
        sqlx::query_as(
            "SELECT host_key_status, host_key_fingerprint, host_key_public FROM servers WHERE id = ?"
        )
        .bind(&server.id)
        .fetch_optional(db)
        .await
        .map_err(|e| format!("Host açarı DB-dən oxunarkən xəta: {}", e))?
    } else {
        sqlx::query_as(
            "SELECT host_key_status, host_key_fingerprint, host_key_public FROM servers WHERE ip = ? LIMIT 1"
        )
        .bind(&server.ip)
        .fetch_optional(db)
        .await
        .map_err(|e| format!("Host açarı DB-dən oxunarkən xəta: {}", e))?
    };

    match row {
        Some((status, fp_opt, pub_opt)) => {
            if status == "mismatch" {
                let old_fp = fp_opt.unwrap_or_else(|| "naməlum".to_string());
                return Err(format!(
                    "SSH_HOST_KEY_MISMATCH: '{}' ({}) serverinin SSH host açarı dəyişib! Əvvəlki etibarlı fingerprint: {}. Təhlükəsizlik üçün bağlantı bloklandı; dəyişikliyi yoxlayıb paneldən yenidən etibar edin.",
                    server.name, server.ip, old_fp
                ));
            }
            if status == "trusted" {
                if let Some(pub_key) = pub_opt {
                    if !pub_key.trim().is_empty() {
                        let guard = write_temp_known_hosts_async(&server.ip, &pub_key).await?;
                        return Ok(Some(guard));
                    }
                }
            }
            if enforce_host_key {
                Err(format!(
                    "SSH_HOST_KEY_UNVERIFIED: '{}' ({}) serverinin SSH host açarı (fingerprint) hələ təsdiqlənməyib. Zəhmət olmasa Serverlər bölməsindən fingerprint-i yoxlayıb etibar edin.",
                    server.name, server.ip
                ))
            } else {
                Ok(None)
            }
        }
        None => {
            if enforce_host_key {
                Err(format!(
                    "SSH_HOST_KEY_UNVERIFIED: '{}' ({}) serveri üçün təsdiqlənmiş host açarı tapılmadı.",
                    server.name, server.ip
                ))
            } else {
                Ok(None)
            }
        }
    }
}

pub fn stderr_indicates_host_key_mismatch(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("host key verification failed")
        || lower.contains("remote host identification has changed")
        || lower.contains("offending")
}

/// SSH stderr çıxışında host-key dəyişikliyi aşkarlandıqda DB statusunu `'mismatch'`-ə çevirir.
/// Köhnə etibarlı açar sahələri qorunur; yeni görünən açar `mismatch_*` sütunlarına yazılır.
pub async fn record_host_key_mismatch_from_stderr(
    db: &SqlitePool,
    server: &Server,
    stderr: &str,
) -> Option<ProbedHostKey> {
    if !stderr_indicates_host_key_mismatch(stderr) || is_local_server(server) {
        return None;
    }

    let probed = probe_server_host_key(&server.ip, Duration::from_secs(5)).await.ok();
    let (m_fp, m_alg, m_pub) = match &probed {
        Some(p) => (
            Some(p.fingerprint.clone()),
            Some(p.algorithm.clone()),
            Some(p.public_key.clone()),
        ),
        None => (None, None, None),
    };

    if !server.id.trim().is_empty() {
        let _ = sqlx::query(
            "UPDATE servers SET host_key_status = 'mismatch', host_key_mismatch_fingerprint = COALESCE(?, host_key_mismatch_fingerprint), host_key_mismatch_algorithm = COALESCE(?, host_key_mismatch_algorithm), host_key_mismatch_public = COALESCE(?, host_key_mismatch_public), updated_at = CURRENT_TIMESTAMP WHERE id = ?"
        )
        .bind(&m_fp)
        .bind(&m_alg)
        .bind(&m_pub)
        .bind(&server.id)
        .execute(db)
        .await;
    } else {
        let _ = sqlx::query(
            "UPDATE servers SET host_key_status = 'mismatch', host_key_mismatch_fingerprint = COALESCE(?, host_key_mismatch_fingerprint), host_key_mismatch_algorithm = COALESCE(?, host_key_mismatch_algorithm), host_key_mismatch_public = COALESCE(?, host_key_mismatch_public), updated_at = CURRENT_TIMESTAMP WHERE ip = ?"
        )
        .bind(&m_fp)
        .bind(&m_alg)
        .bind(&m_pub)
        .bind(&server.ip)
        .execute(db)
        .await;
    }

    crate::utils::add_activity_log_pro(
        db,
        &format!(
            "TƏHLÜKƏSİZLİK XƏBƏRDARLIĞI: '{}' ({}) serverinin SSH host açarı dəyişdiyi üçün bağlantı bloklandı!",
            server.name, server.ip
        ),
        "error",
        Some("Security"),
        Some(&server.ip),
        None,
        None,
    )
    .await;

    probed
}

/// Bütün SSH və lokal əmrlər üçün vahid giriş nöqtəsi:
/// - `server.ip == "local"`: SSH başlatmadan lokal shell üzərindən timeout + kill + wait ilə icra edir (`127.0.0.1` buraya daxil deyil).
/// - Uzaq server: `ssh_key_id`/inline açarı DB-dən həll edir, RAII temp key + `known_hosts` yoxlaması ilə `CommandExecutor::run_ssh_checked` işlədir.
pub async fn execute_server_command(
    db: &SqlitePool,
    executor: &Arc<dyn CommandExecutor>,
    server: &Server,
    command: &str,
    timeout: Duration,
) -> Result<(i32, String, String), String> {
    execute_server_command_with_stdin(db, executor, server, command, None, timeout).await
}

pub async fn execute_server_command_with_stdin(
    db: &SqlitePool,
    executor: &Arc<dyn CommandExecutor>,
    server: &Server,
    command: &str,
    stdin_payload: Option<&str>,
    timeout: Duration,
) -> Result<(i32, String, String), String> {
    if is_local_server(server) {
        let local_cmd = command.replace("sudo ", "");
        return executor.run_local_shell_with_stdin(&local_cmd, stdin_payload, timeout).await;
    }

    let key_guard = resolve_server_ssh_key_guard_async(db, server, "temp_ssh_key").await?;
    executor
        .run_ssh_checked_with_stdin(server, key_guard.path(), command, stdin_payload, timeout, Some(db))
        .await
}

/// `git ls-remote` (SSH URL-ləri) üçün async RAII açar və təhlükəsiz `GIT_SSH_COMMAND` hazırlayır.
pub async fn prepare_git_ssh_env(
    db: &SqlitePool,
    server_id: &str,
    prefix: &str,
) -> Option<(TempKeyGuard, String)> {
    let server = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(server_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()?;

    let key_guard = resolve_server_ssh_key_guard_async(db, &server, prefix).await.ok()?;
    let ssh_cmd = format!(
        "ssh -i \"{}\" -o BatchMode=yes -o StrictHostKeyChecking=accept-new",
        key_guard.path().replace('\\', "/")
    );
    Some((key_guard, ssh_cmd))
}

pub async fn get_local_ssh_key_content_async() -> Result<String, String> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());

    let ssh_dir = Path::new(&home).join(".ssh");
    let key_path = ssh_dir.join("id_rsa");
    let pub_path = ssh_dir.join("id_rsa.pub");

    if !key_path.exists() {
        let _ = tokio::fs::create_dir_all(&ssh_dir).await;
        let mut cmd = tokio::process::Command::new("ssh-keygen");
        cmd.kill_on_drop(true);
        let key_str = key_path.to_string_lossy().into_owned();
        if cfg!(target_os = "windows") {
            cmd.args(["-t", "rsa", "-b", "3072", "-f", &key_str, "-N", ""]);
        } else {
            cmd.args(["-t", "rsa", "-b", "3072", "-f", &key_str, "-N", "", "-q"]);
        }
        tokio::time::timeout(Duration::from_secs(15), cmd.output())
            .await
            .map_err(|_| "ssh-keygen zaman aşımına düşdü".to_string())?
            .map_err(|e| format!("Açar yaradıla bilmədi: {}", e))?;
    }

    tokio::fs::read_to_string(pub_path)
        .await
        .map(|k| k.trim().to_string())
        .map_err(|e| format!("Public key oxuna bilmədi: {}", e))
}

pub async fn generate_rsa_keypair_content_async() -> Result<(String, String), String> {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();

    let tmp_dir = std::env::temp_dir();
    let key_name = format!("masterdeploy_rsa_{}_{}", ts, uuid::Uuid::new_v4());
    let key_path = tmp_dir.join(&key_name);
    let pub_path = tmp_dir.join(format!("{}.pub", &key_name));
    let _priv_guard = TempKeyGuard::new(key_path.to_string_lossy().into_owned());
    let _pub_guard = TempKeyGuard::new(pub_path.to_string_lossy().into_owned());

    let mut cmd = tokio::process::Command::new("ssh-keygen");
    cmd.kill_on_drop(true);
    let key_str = key_path.to_string_lossy().into_owned();
    if cfg!(target_os = "windows") {
        cmd.args(["-t", "rsa", "-b", "4096", "-f", &key_str, "-N", ""]);
    } else {
        cmd.args(["-t", "rsa", "-b", "4096", "-f", &key_str, "-N", "", "-q"]);
    }

    let output = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| "ssh-keygen zaman aşımına düşdü".to_string())?
        .map_err(|e| format!("ssh-keygen çalıştırıla bilmədi: {}", e))?;

    if !output.status.success() {
        let err_msg = String::from_utf8_lossy(&output.stderr).to_string();
        return Err(format!("ssh-keygen xətası: {}", err_msg));
    }

    let private_key = tokio::fs::read_to_string(&key_path)
        .await
        .map_err(|e| format!("Private key oxuna bilmədi: {}", e))?;
    let public_key = tokio::fs::read_to_string(&pub_path)
        .await
        .map_err(|e| format!("Public key oxuna bilmədi: {}", e))?;

    Ok((private_key.trim().to_string(), public_key.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_write_and_cleanup_temp_ssh_key() {
        let fake_key = "-----BEGIN OPENSSH PRIVATE KEY-----\ntest\n-----END OPENSSH PRIVATE KEY-----\n";
        let path_res = write_temp_ssh_key("test_key", fake_key);
        assert!(path_res.is_ok());
        let path = path_res.unwrap();
        assert!(std::path::Path::new(&path).exists());
        let _ = std::fs::remove_file(&path);
        assert!(!std::path::Path::new(&path).exists());
    }

    #[test]
    fn test_local_ip_strict_equality_excludes_loopback() {
        assert!(is_local_ip("local"));
        assert!(is_local_ip(" LOCAL "));
        assert!(!is_local_ip("127.0.0.1"));
        assert!(!is_local_ip("localhost"));
    }

    #[test]
    fn test_openssh_sha256_fingerprint_computation() {
        // Sample valid base64 Ed25519 key payload
        let pub_line = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
        let (alg, fp, norm) = compute_openssh_sha256_fingerprint(pub_line).unwrap();
        assert_eq!(alg, "ssh-ed25519");
        assert!(fp.starts_with("SHA256:"));
        assert_eq!(norm, pub_line);
    }
}
