const MAX_LINE_SIZE: usize = 65536; // 64 KB tək sətir həddi
const MAX_TOTAL_LOG_SIZE: usize = 10 * 1024 * 1024; // 10 MB ümumi loq həddi

fn append_bounded_log(logs: &mut String, line: &str, limit_exceeded: &mut bool, secrets: &[&str]) -> usize {
    if *limit_exceeded {
        return 0;
    }

    let safe_line = crate::utils::mask_secrets(line, secrets);
    let processed_line = if safe_line.len() > MAX_LINE_SIZE {
        let mut cut = MAX_LINE_SIZE;
        while cut > 0 && !safe_line.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}... [TRUNCATED: Line exceeded 64KB limit]\n", &safe_line[..cut])
    } else {
        format!("{}\n", safe_line)
    };

    if logs.len() + processed_line.len() > MAX_TOTAL_LOG_SIZE {
        logs.push_str("\n[LOG LIMIT EXCEEDED] Total deployment log exceeded 10MB memory limit. Further output truncated to prevent Out-Of-Memory.\n");
        *limit_exceeded = true;
        return 130;
    }

    let added_bytes = processed_line.len();
    logs.push_str(&processed_line);
    added_bytes
}

use async_trait::async_trait;
use crate::models::Server;
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex, RwLock};

const MAX_CMD_OUTPUT_BYTES: usize = 4 * 1024 * 1024; // 4 MB təhlükəsiz çıxış həddi

async fn read_bounded_pipe<R: tokio::io::AsyncRead + Unpin>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    let mut truncated = false;
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                if !truncated {
                    let remaining = max_bytes.saturating_sub(out.len());
                    if n <= remaining {
                        out.extend_from_slice(&buf[..n]);
                    } else {
                        out.extend_from_slice(&buf[..remaining]);
                        out.extend_from_slice(b"\n... [TRUNCATED: Output exceeded bounded limit]\n");
                        truncated = true;
                    }
                }
            }
            Err(_) => break,
        }
    }
    out
}

async fn load_secret_strings(db: Option<&SqlitePool>, extra_secret: Option<&str>) -> Vec<String> {
    let mut secrets = Vec::new();
    if let Some(s) = extra_secret {
        let trimmed = s.trim();
        if trimmed.len() >= 4 {
            secrets.push(trimmed.to_string());
        }
    }
    if let Some(pool) = db {
        if let Ok(Some((gh_tok,))) = sqlx::query_as::<_, (String,)>("SELECT value FROM settings WHERE key = 'github_token'")
            .fetch_optional(pool)
            .await
        {
            let trimmed = gh_tok.trim();
            if trimmed.len() >= 4 {
                secrets.push(trimmed.to_string());
            }
        }
        if let Ok(pg_passes) = sqlx::query_as::<_, (String,)>("SELECT db_password FROM postgres_databases WHERE length(db_password) >= 4")
            .fetch_all(pool)
            .await
        {
            for (pw,) in pg_passes {
                let trimmed = pw.trim();
                if trimmed.len() >= 4 {
                    secrets.push(trimmed.to_string());
                }
            }
        }
    }
    secrets
}

#[async_trait]
pub trait CommandExecutor: Send + Sync {
    /// Executes a local command on the host (e.g. docker CLI, git)
    async fn run_local(&self, program: &str, args: &[&str]) -> Result<(i32, String, String), String>;

    /// Executes a local shell command with strict timeout and child tree termination
    async fn run_local_shell(&self, command: &str, timeout: std::time::Duration) -> Result<(i32, String, String), String> {
        let args = if cfg!(target_os = "windows") {
            vec!["-NoProfile", "-NonInteractive", "-Command", command]
        } else {
            vec!["-c", command]
        };
        let prog = if cfg!(target_os = "windows") { "powershell" } else { "sh" };
        let _ = timeout;
        self.run_local(prog, &args).await
    }

    /// Executes a local shell command with strict timeout, optional stdin payload, and child tree termination
    async fn run_local_shell_with_stdin(
        &self,
        command: &str,
        _stdin_payload: Option<&str>,
        timeout: std::time::Duration,
    ) -> Result<(i32, String, String), String> {
        self.run_local_shell(command, timeout).await
    }

    /// Executes a remote command via SSH on a target server with explicit key path
    async fn run_ssh(&self, server: &Server, key_path: &str, command: &str) -> Result<(i32, String, String), String>;

    /// Executes a remote command via SSH with timeout, host-key verification, and bounded output
    async fn run_ssh_checked(
        &self,
        server: &Server,
        key_path: &str,
        command: &str,
        _timeout: std::time::Duration,
        _db: Option<&SqlitePool>,
    ) -> Result<(i32, String, String), String> {
        self.run_ssh(server, key_path, command).await
    }

    /// Executes a remote command via SSH with timeout, host-key verification, bounded output, and optional stdin payload
    async fn run_ssh_checked_with_stdin(
        &self,
        server: &Server,
        key_path: &str,
        command: &str,
        _stdin_payload: Option<&str>,
        timeout: std::time::Duration,
        db: Option<&SqlitePool>,
    ) -> Result<(i32, String, String), String> {
        self.run_ssh_checked(server, key_path, command, timeout, db).await
    }

    /// Streams SSH command execution with real-time output and active cancellation
    async fn run_ssh_stream(
        &self,
        server: &Server,
        key_path: &str,
        command: &str,
        logs: Arc<tokio::sync::Mutex<String>>,
        deploy_id: &str,
        db: Option<SqlitePool>,
    ) -> Result<bool, String>;

    /// Streams SSH command execution passing sensitive input via stdin instead of shell interpolation
    async fn run_ssh_stream_with_stdin(
        &self,
        server: &Server,
        key_path: &str,
        command: &str,
        _stdin_payload: Option<&str>,
        logs: Arc<tokio::sync::Mutex<String>>,
        deploy_id: &str,
        db: Option<SqlitePool>,
    ) -> Result<bool, String> {
        self.run_ssh_stream(server, key_path, command, logs, deploy_id, db).await
    }

    /// Fetches the latest remote git commit hash (e.g. via git ls-remote)
    async fn run_git_ls_remote(&self, repo_url: &str, branch: &str) -> Result<String, String>;

    /// Signals cancellation / termination to an active worker or process
    async fn signal_cancellation(&self, deploy_id: &str) -> Result<(), String>;

    /// Registers an active deployment cancellation receiver
    async fn register_deployment(&self, deploy_id: &str) -> broadcast::Receiver<()>;

    /// Unregisters an active deployment after completion
    async fn unregister_deployment(&self, deploy_id: &str);

    /// Test/diagnostics hook invoked immediately after rollback ownership pre-check and before container rollback command execution
    async fn before_rollback_after_ownership_check(&self, _deploy_id: &str) {}

    /// Test/diagnostics hook invoked after deploy DB transaction commits and before worker task executes
    async fn after_deploy_commit_before_worker_hook(&self, _deploy_id: &str) {}

    /// Test/diagnostics hook invoked after queue slot handoff is extracted and before deploy DB transaction commits
    async fn before_deploy_commit_after_slot_hook(&self, _deploy_id: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Production implementation of CommandExecutor executing real host and SSH processes

/// Sabit ölçülü hissələrlə oxuyan, yaddaş sərhədini qoruyan və Unicode-təhlükəsiz axın oxuyucusu.
pub struct BoundedOutputReader<R> {
    inner: R,
    buffer: Vec<u8>,
    discarding_oversized: bool,
    max_line_size: usize,
    chunk_buf: [u8; 8192],
    eof: bool,
}

impl<R: tokio::io::AsyncRead + Unpin> BoundedOutputReader<R> {
    pub fn new(inner: R, max_line_size: usize) -> Self {
        Self {
            inner,
            buffer: Vec::with_capacity(8192),
            discarding_oversized: false,
            max_line_size,
            chunk_buf: [0u8; 8192],
            eof: false,
        }
    }

    pub async fn next_line(&mut self) -> Result<Option<String>, std::io::Error> {
        use tokio::io::AsyncReadExt;

        loop {
            // Buffer-də sətir sonu (\\n) axtarılır
            if let Some(pos) = self.buffer.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = self.buffer.drain(..=pos).collect();
                if self.discarding_oversized {
                    // Həddi aşmış sətrin sonu boşaldıldı; tail atılır və növbəti sətirə keçilir
                    self.discarding_oversized = false;
                    continue;
                }

                let mut slice = &line_bytes[..line_bytes.len().saturating_sub(1)];
                if slice.ends_with(b"\r") {
                    slice = &slice[..slice.len().saturating_sub(1)];
                }

                let line_str = String::from_utf8_lossy(slice).into_owned();
                return Ok(Some(line_str));
            }

            // Əgər hazırda həddi aşmış sətir boşaldılırsa, yeni hissələri yaddaşa yığmadan atırıq
            if self.discarding_oversized {
                self.buffer.clear();
            } else if self.buffer.len() >= self.max_line_size {
                // Sətir sonu tapılmadan hədd aşıldı:
                // Çoxbaytlı Unicode simvollarını yarıdan kəsməmək üçün təhlükəsiz UTF-8 sərhədini tapırıq
                let valid_up_to = match std::str::from_utf8(&self.buffer[..self.max_line_size]) {
                    Ok(_) => self.max_line_size,
                    Err(e) => e.valid_up_to(),
                };

                let truncated_part = String::from_utf8_lossy(&self.buffer[..valid_up_to]).into_owned();
                self.buffer.clear();
                self.discarding_oversized = true;

                let output_line = format!("{}... [TRUNCATED: Line exceeded 64KB limit]", truncated_part);
                return Ok(Some(output_line));
            }

            if self.eof {
                if !self.buffer.is_empty() && !self.discarding_oversized {
                    let mut slice = &self.buffer[..];
                    if slice.ends_with(b"\r") {
                        slice = &slice[..slice.len().saturating_sub(1)];
                    }
                    let line_str = String::from_utf8_lossy(slice).into_owned();
                    self.buffer.clear();
                    return Ok(Some(line_str));
                }
                return Ok(None);
            }

            match self.inner.read(&mut self.chunk_buf).await {
                Ok(0) => {
                    self.eof = true;
                }
                Ok(n) => {
                    self.buffer.extend_from_slice(&self.chunk_buf[..n]);
                }
                Err(e) => {
                    return Err(e);
                }
            }
        }
    }
}

pub struct RealCommandExecutor {
    pub ssh_binary: Option<String>,
    pub enforce_host_key: bool,
    pub stream_timeout: Option<std::time::Duration>,
    cancellation_senders: Arc<RwLock<HashMap<String, broadcast::Sender<()>>>>,
    cancelled_ids: Arc<RwLock<std::collections::HashSet<String>>>,
}

impl RealCommandExecutor {
    pub fn new() -> Self {
        Self {
            ssh_binary: None,
            enforce_host_key: true,
            stream_timeout: None,
            cancellation_senders: Arc::new(RwLock::new(HashMap::new())),
            cancelled_ids: Arc::new(RwLock::new(std::collections::HashSet::new())),
        }
    }

    pub fn with_ssh_binary(ssh_bin: String) -> Self {
        Self {
            ssh_binary: Some(ssh_bin),
            enforce_host_key: false,
            stream_timeout: None,
            cancellation_senders: Arc::new(RwLock::new(HashMap::new())),
            cancelled_ids: Arc::new(RwLock::new(std::collections::HashSet::new())),
        }
    }

    pub fn with_ssh_binary_strict(ssh_bin: String) -> Self {
        Self {
            ssh_binary: Some(ssh_bin),
            enforce_host_key: true,
            stream_timeout: None,
            cancellation_senders: Arc::new(RwLock::new(HashMap::new())),
            cancelled_ids: Arc::new(RwLock::new(std::collections::HashSet::new())),
        }
    }

    pub fn with_ssh_binary_strict_timeout(ssh_bin: String, stream_timeout: std::time::Duration) -> Self {
        Self {
            ssh_binary: Some(ssh_bin),
            enforce_host_key: true,
            stream_timeout: Some(stream_timeout),
            cancellation_senders: Arc::new(RwLock::new(HashMap::new())),
            cancelled_ids: Arc::new(RwLock::new(std::collections::HashSet::new())),
        }
    }

    fn resolve_ssh_bin(&self) -> String {
        if let Some(ref bin) = self.ssh_binary {
            return bin.clone();
        }
        if let Ok(env_bin) = std::env::var("MASTERDEPLOY_SSH_BIN") {
            let trimmed = env_bin.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if cfg!(target_os = "windows") {
            "C:\\Windows\\System32\\OpenSSH\\ssh.exe".to_string()
        } else {
            "ssh".to_string()
        }
    }
}

pub(crate) struct ProcessTreeGuard(Option<u32>);

impl ProcessTreeGuard {
    pub(crate) fn new(pid: Option<u32>) -> Self {
        Self(pid)
    }

    pub(crate) fn defuse(&mut self) {
        self.0 = None;
    }
}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(pid) = self.0 {
            let _ = std::process::Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .output();
        }
    }
}

pub(crate) async fn terminate_process_tree(child: &mut tokio::process::Child) {
    #[cfg(windows)]
    {
        if let Some(pid) = child.id() {
            let _ = tokio::process::Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .output()
                .await;
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

impl Default for RealCommandExecutor {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]

impl CommandExecutor for RealCommandExecutor {
    async fn run_local(&self, program: &str, args: &[&str]) -> Result<(i32, String, String), String> {
        let mut cmd = tokio::process::Command::new(program);
        cmd.kill_on_drop(true)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to execute local process '{}': {}", program, e))?;
        let mut _tree_guard = ProcessTreeGuard::new(child.id());

        let stdout = child.stdout.take().ok_or("stdout açıla bilmədi")?;
        let stderr = child.stderr.take().ok_or("stderr açıla bilmədi")?;
        let (out_bytes, err_bytes, status_res) = tokio::join!(
            read_bounded_pipe(stdout, MAX_CMD_OUTPUT_BYTES),
            read_bounded_pipe(stderr, MAX_CMD_OUTPUT_BYTES),
            child.wait()
        );
        _tree_guard.defuse();
        let status = status_res.map_err(|e| format!("Lokal proses wait xətası: {}", e))?;
        let code = status.code().unwrap_or(-1);
        let stdout_str = String::from_utf8_lossy(&out_bytes).to_string();
        let stderr_str = String::from_utf8_lossy(&err_bytes).to_string();
        Ok((code, stdout_str, stderr_str))
    }

    async fn run_local_shell(&self, command: &str, timeout: std::time::Duration) -> Result<(i32, String, String), String> {
        self.run_local_shell_with_stdin(command, None, timeout).await
    }

    async fn run_local_shell_with_stdin(
        &self,
        command: &str,
        stdin_payload: Option<&str>,
        timeout: std::time::Duration,
    ) -> Result<(i32, String, String), String> {
        use tokio::io::AsyncWriteExt;

        let (program, args): (&str, Vec<&str>) = if cfg!(target_os = "windows") {
            ("powershell", vec!["-NoProfile", "-NonInteractive", "-Command", command])
        } else {
            ("sh", vec!["-c", command])
        };

        let mut cmd = tokio::process::Command::new(program);
        cmd.kill_on_drop(true)
            .args(&args)
            .stdin(if stdin_payload.is_some() {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Lokal shell prosesi başladıla bilmədi ('{}'): {}", program, e))?;
        let mut _tree_guard = ProcessTreeGuard::new(child.id());

        if let Some(payload) = stdin_payload {
            if let Some(mut stdin_pipe) = child.stdin.take() {
                let _ = stdin_pipe.write_all(payload.as_bytes()).await;
                let _ = stdin_pipe.shutdown().await;
            }
        }

        let stdout = child.stdout.take().ok_or("stdout açıla bilmədi")?;
        let stderr = child.stderr.take().ok_or("stderr açıla bilmədi")?;

        let exec_fut = async {
            let (out_bytes, err_bytes, status_res) = tokio::join!(
                read_bounded_pipe(stdout, MAX_CMD_OUTPUT_BYTES),
                read_bounded_pipe(stderr, MAX_CMD_OUTPUT_BYTES),
                child.wait()
            );
            (out_bytes, err_bytes, status_res)
        };

        match tokio::time::timeout(timeout, exec_fut).await {
            Ok((out_bytes, err_bytes, status_res)) => {
                _tree_guard.defuse();
                let status = status_res.map_err(|e| format!("Lokal proses wait xətası: {}", e))?;
                let code = status.code().unwrap_or(-1);
                let stdout_str = String::from_utf8_lossy(&out_bytes).to_string();
                let stderr_str = String::from_utf8_lossy(&err_bytes).to_string();
                Ok((code, stdout_str, stderr_str))
            }
            Err(_) => {
                terminate_process_tree(&mut child).await;
                _tree_guard.defuse();
                Err(format!("Lokal əməliyyat zaman aşımına düşdü ({}s)", timeout.as_secs()))
            }
        }
    }

    async fn run_ssh(&self, server: &Server, key_path: &str, command: &str) -> Result<(i32, String, String), String> {
        self.run_ssh_checked(server, key_path, command, std::time::Duration::from_secs(15), None).await
    }

    async fn run_ssh_checked(
        &self,
        server: &Server,
        key_path: &str,
        command: &str,
        timeout: std::time::Duration,
        db: Option<&SqlitePool>,
    ) -> Result<(i32, String, String), String> {
        self.run_ssh_checked_with_stdin(server, key_path, command, None, timeout, db).await
    }

    async fn run_ssh_checked_with_stdin(
        &self,
        server: &Server,
        key_path: &str,
        command: &str,
        stdin_payload: Option<&str>,
        timeout: std::time::Duration,
        db: Option<&SqlitePool>,
    ) -> Result<(i32, String, String), String> {
        use tokio::io::AsyncWriteExt;

        if crate::ssh::is_local_server(server) {
            let local_cmd = command.replace("sudo ", "");
            return self.run_local_shell_with_stdin(&local_cmd, stdin_payload, timeout).await;
        }

        if key_path.is_empty() || !std::path::Path::new(key_path).exists() {
            return Err("Etibarsız və ya mövcud olmayan SSH açar faylı".to_string());
        }

        let known_hosts_guard = match db {
            Some(pool) => crate::ssh::prepare_known_hosts_guard(pool, server, self.enforce_host_key).await?,
            None => {
                if self.enforce_host_key {
                    return Err(format!(
                        "SSH_HOST_KEY_UNVERIFIED: '{}' ({}) serveri üçün təsdiqlənmiş host açarı yoxlanıla bilmədi (DB bağlantısı yoxdur).",
                        server.name, server.ip
                    ));
                }
                None
            }
        };

        let secret_strings = load_secret_strings(db, stdin_payload).await;
        let secret_refs: Vec<&str> = secret_strings.iter().map(String::as_str).collect();

        let ssh_bin = self.resolve_ssh_bin();
        let user_ip = format!("{}@{}", server.ssh_user, server.ip);

        let mut args: Vec<String> = vec![
            "-i".to_string(),
            key_path.to_string(),
            "-o".to_string(),
            "BatchMode=yes".to_string(),
            "-o".to_string(),
            "ConnectTimeout=10".to_string(),
            "-o".to_string(),
            "ServerAliveInterval=3".to_string(),
            "-o".to_string(),
            "ServerAliveCountMax=2".to_string(),
        ];

        if let Some(ref kh_guard) = known_hosts_guard {
            args.push("-o".to_string());
            args.push("StrictHostKeyChecking=yes".to_string());
            args.push("-o".to_string());
            args.push(format!("UserKnownHostsFile={}", kh_guard.path()));
        } else {
            args.push("-o".to_string());
            args.push("StrictHostKeyChecking=no".to_string());
            args.push("-o".to_string());
            args.push("UserKnownHostsFile=/dev/null".to_string());
        }
        args.push(user_ip);
        args.push(command.to_string());

        let mut cmd = tokio::process::Command::new(&ssh_bin);
        cmd.kill_on_drop(true)
            .args(&args)
            .stdin(if stdin_payload.is_some() {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| crate::utils::mask_secrets(&format!("SSH əmri icra edilə bilmədi ('{}'): {}", ssh_bin, e), &secret_refs))?;
        let mut _tree_guard = ProcessTreeGuard::new(child.id());

        if let Some(payload) = stdin_payload {
            if let Some(mut stdin_pipe) = child.stdin.take() {
                let _ = stdin_pipe.write_all(payload.as_bytes()).await;
                let _ = stdin_pipe.shutdown().await;
            }
        }

        let stdout = child.stdout.take().ok_or("stdout açıla bilmədi")?;
        let stderr = child.stderr.take().ok_or("stderr açıla bilmədi")?;

        let exec_fut = async {
            let (out_bytes, err_bytes, status_res) = tokio::join!(
                read_bounded_pipe(stdout, MAX_CMD_OUTPUT_BYTES),
                read_bounded_pipe(stderr, MAX_CMD_OUTPUT_BYTES),
                child.wait()
            );
            (out_bytes, err_bytes, status_res)
        };

        match tokio::time::timeout(timeout, exec_fut).await {
            Ok((out_bytes, err_bytes, status_res)) => {
                _tree_guard.defuse();
                let status = status_res.map_err(|e| format!("SSH proses wait xətası: {}", e))?;
                let code = status.code().unwrap_or(-1);
                let stdout_str = crate::utils::mask_secrets(&String::from_utf8_lossy(&out_bytes), &secret_refs);
                let stderr_str = crate::utils::mask_secrets(&String::from_utf8_lossy(&err_bytes), &secret_refs);

                if !status.success() {
                    if let Some(pool) = db {
                        if let Some(probed) = crate::ssh::record_host_key_mismatch_from_stderr(pool, server, &stderr_str).await {
                            return Err(format!(
                                "SSH_HOST_KEY_MISMATCH: '{}' ({}) serverinin host açarı dəyişib! Yeni görünən fingerprint: {} ({}). Bağlantı təhlükəsizlik üçün bloklandı.",
                                server.name, server.ip, probed.fingerprint, probed.algorithm
                            ));
                        } else if crate::ssh::stderr_indicates_host_key_mismatch(&stderr_str) {
                            return Err(format!(
                                "SSH_HOST_KEY_MISMATCH: '{}' ({}) serverinin host açarı doğrulanmadı (REMOTE HOST IDENTIFICATION HAS CHANGED). Bağlantı bloklandı.",
                                server.name, server.ip
                            ));
                        }
                    }
                }

                Ok((code, stdout_str, stderr_str))
            }
            Err(_) => {
                terminate_process_tree(&mut child).await;
                _tree_guard.defuse();
                Err(format!("SSH əməliyyatı zaman aşımına düşdü ({}s)", timeout.as_secs()))
            }
        }
    }

    async fn run_ssh_stream(
        &self,
        server: &Server,
        key_path: &str,
        command: &str,
        logs: Arc<tokio::sync::Mutex<String>>,
        deploy_id: &str,
        db: Option<SqlitePool>,
    ) -> Result<bool, String> {
        self.run_ssh_stream_with_stdin(server, key_path, command, None, logs, deploy_id, db).await
    }

    async fn run_ssh_stream_with_stdin(
        &self,
        server: &Server,
        key_path: &str,
        command: &str,
        stdin_payload: Option<&str>,
        logs: Arc<tokio::sync::Mutex<String>>,
        deploy_id: &str,
        db: Option<SqlitePool>,
    ) -> Result<bool, String> {
        let is_local = crate::ssh::is_local_server(server);
        if !is_local && (key_path.is_empty() || !std::path::Path::new(key_path).exists()) {
            return Err("Etibarsız və ya mövcud olmayan SSH açar faylı".to_string());
        }

        let known_hosts_guard = if is_local {
            None
        } else {
            match db.as_ref() {
                Some(pool) => crate::ssh::prepare_known_hosts_guard(pool, server, self.enforce_host_key).await?,
                None => {
                    if self.enforce_host_key {
                        return Err(format!(
                            "SSH_HOST_KEY_UNVERIFIED: '{}' ({}) serveri üçün təsdiqlənmiş host açarı yoxlanıla bilmədi (DB bağlantısı yoxdur).",
                            server.name, server.ip
                        ));
                    }
                    None
                }
            }
        };

        let secret_strings = load_secret_strings(db.as_ref(), stdin_payload).await;
        let secret_refs: Vec<&str> = secret_strings.iter().map(String::as_str).collect();

        // 1. Proses başlamazdan əvvəl ləğv gəlibsə yoxlayırıq (itirilməsin)
        let is_pre_cancelled = {
            let set = self.cancelled_ids.read().await;
            set.contains(deploy_id)
        };
        if is_pre_cancelled {
            let mut lock = logs.lock().await;
            lock.push_str("\n[LƏĞV EDİLDİ] Proses başlamazdan əvvəl ləğv siqnalı alınıb.\n");
            return Ok(false);
        }

        if let Some(ref pool) = db {
            if !deploy_id.is_empty() {
                if let Ok(Some((status,))) = sqlx::query_as::<_, (String,)>("SELECT status FROM deployments WHERE id = ?")
                    .bind(deploy_id)
                    .fetch_optional(pool)
                    .await
                {
                    if status == "cancelled" {
                        let mut lock = logs.lock().await;
                        lock.push_str("\n[LƏĞV EDİLDİ] Proses başlamazdan əvvəl bazada ləğv statusu qeydə alınıb.\n");
                        return Ok(false);
                    }
                }
            }
        }

        // Ləğv receiver-i əldə edirik
        let mut cancel_rx = {
            let map = self.cancellation_senders.read().await;
            map.get(deploy_id).map(|tx| tx.subscribe())
        };

        let mut cmd = if is_local {
            let local_cmd = command.replace("sudo ", "");
            if cfg!(target_os = "windows") {
                let mut c = tokio::process::Command::new("powershell");
                c.args(["-NoProfile", "-NonInteractive", "-Command", &local_cmd]);
                c
            } else {
                let mut c = tokio::process::Command::new("sh");
                c.args(["-c", &local_cmd]);
                c
            }
        } else {
            let ssh_bin = self.resolve_ssh_bin();
            let user_ip = format!("{}@{}", server.ssh_user, server.ip);
            let mut args: Vec<String> = vec![
                "-o".to_string(),
                "BatchMode=yes".to_string(),
                "-o".to_string(),
                "ConnectTimeout=15".to_string(),
                "-o".to_string(),
                "ServerAliveInterval=3".to_string(),
                "-o".to_string(),
                "ServerAliveCountMax=2".to_string(),
                "-i".to_string(),
                key_path.to_string(),
            ];
            if let Some(ref kh_guard) = known_hosts_guard {
                args.push("-o".to_string());
                args.push("StrictHostKeyChecking=yes".to_string());
                args.push("-o".to_string());
                args.push(format!("UserKnownHostsFile={}", kh_guard.path()));
            } else {
                args.push("-o".to_string());
                args.push("StrictHostKeyChecking=no".to_string());
                args.push("-o".to_string());
                args.push("UserKnownHostsFile=/dev/null".to_string());
            }
            args.push(user_ip);
            args.push(command.to_string());

            let mut c = tokio::process::Command::new(&ssh_bin);
            c.args(&args);
            c
        };

        cmd.kill_on_drop(true) // İcra future-i abort edildikdə child proses dərhal dayandırılır
            .stdin(if stdin_payload.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let spawn_label = if is_local { "lokal shell".to_string() } else { self.resolve_ssh_bin() };
        let mut child = cmd.spawn().map_err(|e| {
            crate::utils::mask_secrets(
                &format!("Proses başladıla bilmədi ('{}'): {}", spawn_label, e),
                &secret_refs,
            )
        })?;

        if let Some(payload) = stdin_payload {
            if let Some(mut stdin_pipe) = child.stdin.take() {
                use tokio::io::AsyncWriteExt;
                let _ = stdin_pipe.write_all(payload.as_bytes()).await;
                let _ = stdin_pipe.flush().await;
                drop(stdin_pipe);
            }
        }

        let mut _tree_guard = ProcessTreeGuard::new(child.id());

        let stdout = child.stdout.take().ok_or("stdout açıla bilmədi")?;
        let stderr = child.stderr.take().ok_or("stderr açıla bilmədi")?;

        let mut stdout_reader = BoundedOutputReader::new(stdout, MAX_LINE_SIZE);
        let mut stderr_reader = BoundedOutputReader::new(stderr, MAX_LINE_SIZE);

        let mut stdout_done = false;
        let mut stderr_done = false;
        let mut unflushed_count: usize = 0;
        let mut unflushed_bytes: usize = 0;
        let mut limit_exceeded = false;
        let mut stderr_captured = String::new();
        let mut flush_interval = tokio::time::interval(std::time::Duration::from_millis(250));
        flush_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let stream_timeout_dur = self.stream_timeout.unwrap_or_else(|| std::time::Duration::from_secs(1800));
        let timeout_sleep = tokio::time::sleep(stream_timeout_dur);
        tokio::pin!(timeout_sleep);

        loop {
            tokio::select! {
                // 0. İcra zaman aşımı (silence və ya sonsuz asılma halında proses dayandırılır və wait edilir)
                _ = &mut timeout_sleep => {
                    terminate_process_tree(&mut child).await;
                    _tree_guard.defuse();
                    let snapshot = {
                        let mut lock = logs.lock().await;
                        lock.push_str(&format!("\n[XƏTA] Proses zaman aşımına düşdü ({}s) və dayandırıldı.\n", stream_timeout_dur.as_secs()));
                        lock.clone()
                    };
                    if let Some(ref pool) = db {
                        let _ = crate::deploy::update_logs_helper(pool, deploy_id, &snapshot).await;
                    }
                    return Err(format!("SSH/proses zaman aşımına düşdü ({}s)", stream_timeout_dur.as_secs()));
                }

                // 1. Asinxron ləğv receiver-i (dərhal uşaq prosesi dayandır və wait ilə yığ)
                cancel_signal = async {
                    if let Some(ref mut rx) = cancel_rx {
                        rx.recv().await.ok()
                    } else {
                        std::future::pending::<Option<()>>().await
                    }
                } => {
                    if cancel_signal.is_some() {
                        terminate_process_tree(&mut child).await;
                        _tree_guard.defuse();
                        let snapshot = {
                            let mut lock = logs.lock().await;
                            lock.push_str("\n[LƏĞV EDİLDİ] Ləğv siqnalı qəbul edildi, SSH prosesi dayandırıldı.\n");
                            lock.clone()
                        };
                        if let Some(ref pool) = db {
                            crate::deploy::update_logs_helper(pool, deploy_id, &snapshot).await
                                .map_err(|e| format!("Final log flush failed on cancellation: {}", e))?;
                        }
                        return Ok(false);
                    }
                }

                // 2. Dövri vaxt həddi (250ms) ilə loqların flush edilməsi və status yoxlanışı
                _ = flush_interval.tick() => {
                    if let Some(ref pool) = db {
                        if !deploy_id.is_empty() {
                            if let Ok(Some((status,))) = sqlx::query_as::<_, (String,)>("SELECT status FROM deployments WHERE id = ?")
                                .bind(deploy_id)
                                .fetch_optional(pool)
                                .await 
                            {
                                if status == "cancelled" {
                                    terminate_process_tree(&mut child).await;
                                    _tree_guard.defuse();
                                    let snapshot = {
                                        let mut lock = logs.lock().await;
                                        lock.push_str("\n[LƏĞV EDİLDİ] Proses ləğv statusu səbəbilə dayandırıldı.\n");
                                        lock.clone()
                                    };
                                    crate::deploy::update_logs_helper(pool, deploy_id, &snapshot).await
                                        .map_err(|e| format!("Final log flush failed on cancellation: {}", e))?;
                                    return Ok(false);
                                }
                            }
                        }

                        if unflushed_count > 0 {
                            let snapshot = {
                                let lock = logs.lock().await;
                                lock.clone()
                            };
                            match crate::deploy::update_logs_helper(pool, deploy_id, &snapshot).await {
                                Ok(_) => {
                                    unflushed_count = 0;
                                    unflushed_bytes = 0;
                                }
                                Err(e) => {
                                    eprintln!("[WARN] Batch flush failed, will retry: {}", e);
                                }
                            }
                        }
                    }
                }

                // 3. Real-time stdout oxunması
                res = async {
                    if !stdout_done {
                        stdout_reader.next_line().await
                    } else {
                        std::future::pending::<Result<Option<String>, std::io::Error>>().await
                    }
                } => {
                    match res {
                        Ok(Some(l)) => {
                            let added = {
                                let mut lock = logs.lock().await;
                                append_bounded_log(&mut lock, &l, &mut limit_exceeded, &secret_refs)
                            };
                            unflushed_count += 1;
                            unflushed_bytes += added;

                            // Ölçü həddi (50 sətir və ya 16KB)
                            if unflushed_count >= 50 || unflushed_bytes >= 16384 {
                                if let Some(ref pool) = db {
                                    let snapshot = {
                                        let lock = logs.lock().await;
                                        lock.clone()
                                    };
                                    match crate::deploy::update_logs_helper(pool, deploy_id, &snapshot).await {
                                        Ok(_) => {
                                            unflushed_count = 0;
                                            unflushed_bytes = 0;
                                        }
                                        Err(e) => {
                                            eprintln!("[WARN] Threshold flush failed: {}", e);
                                        }
                                    }
                                }
                            }
                        }
                        Ok(None) => {
                            stdout_done = true;
                        }
                        Err(e) => {
                            terminate_process_tree(&mut child).await;
                            _tree_guard.defuse();
                            let snapshot = {
                                let mut lock = logs.lock().await;
                                lock.push_str(&format!("[XƏTA] stdout oxuma xətası: {}\n", e));
                                lock.clone()
                            };
                            if let Some(ref pool) = db {
                                let _ = crate::deploy::update_logs_helper(pool, deploy_id, &snapshot).await;
                            }
                            return Err(format!("stdout oxuma xətası: {}", e));
                        }
                    }
                }

                // 4. Real-time stderr oxunması
                res = async {
                    if !stderr_done {
                        stderr_reader.next_line().await
                    } else {
                        std::future::pending::<Result<Option<String>, std::io::Error>>().await
                    }
                } => {
                    match res {
                        Ok(Some(l)) => {
                            if stderr_captured.len() < 32768 {
                                stderr_captured.push_str(&l);
                                stderr_captured.push('\n');
                            }
                            let added = {
                                let mut lock = logs.lock().await;
                                append_bounded_log(&mut lock, &l, &mut limit_exceeded, &secret_refs)
                            };
                            unflushed_count += 1;
                            unflushed_bytes += added;

                            // Ölçü həddi (50 sətir və ya 16KB)
                            if unflushed_count >= 50 || unflushed_bytes >= 16384 {
                                if let Some(ref pool) = db {
                                    let snapshot = {
                                        let lock = logs.lock().await;
                                        lock.clone()
                                    };
                                    match crate::deploy::update_logs_helper(pool, deploy_id, &snapshot).await {
                                        Ok(_) => {
                                            unflushed_count = 0;
                                            unflushed_bytes = 0;
                                        }
                                        Err(e) => {
                                            eprintln!("[WARN] Threshold flush failed: {}", e);
                                        }
                                    }
                                }
                            }
                        }
                        Ok(None) => {
                            stderr_done = true;
                        }
                        Err(e) => {
                            terminate_process_tree(&mut child).await;
                            _tree_guard.defuse();
                            let snapshot = {
                                let mut lock = logs.lock().await;
                                lock.push_str(&format!("[XƏTA] stderr oxuma xətası: {}\n", e));
                                lock.clone()
                            };
                            if let Some(ref pool) = db {
                                let _ = crate::deploy::update_logs_helper(pool, deploy_id, &snapshot).await;
                            }
                            return Err(format!("stderr oxuma xətası: {}", e));
                        }
                    }
                }

                // 5. Prosesin başa çatması
                status_res = child.wait() => {
                    let exit_status = status_res.map_err(|e| format!("Proses wait xətası: {}", e))?;
                    while let Ok(Some(l)) = stdout_reader.next_line().await {
                        let mut lock = logs.lock().await;
                        append_bounded_log(&mut lock, &l, &mut limit_exceeded, &secret_refs);
                    }
                    while let Ok(Some(l)) = stderr_reader.next_line().await {
                        if stderr_captured.len() < 32768 {
                            stderr_captured.push_str(&l);
                            stderr_captured.push('\n');
                        }
                        let mut lock = logs.lock().await;
                        append_bounded_log(&mut lock, &l, &mut limit_exceeded, &secret_refs);
                    }

                    if !exit_status.success() && !is_local {
                        if let Some(ref pool) = db {
                            if let Some(probed) = crate::ssh::record_host_key_mismatch_from_stderr(pool, server, &stderr_captured).await {
                                let mut lock = logs.lock().await;
                                lock.push_str(&format!(
                                    "[TƏHLÜKƏSİZLİK] SSH_HOST_KEY_MISMATCH: Serverin host açarı dəyişib (Yeni fingerprint: {}). Bağlantı bloklandı!\n",
                                    probed.fingerprint
                                ));
                                let snap = lock.clone();
                                drop(lock);
                                let _ = crate::deploy::update_logs_helper(pool, deploy_id, &snap).await;
                                _tree_guard.defuse();
                                return Err(format!(
                                    "SSH_HOST_KEY_MISMATCH: '{}' ({}) serverinin host açarı dəyişib ({})",
                                    server.name, server.ip, probed.fingerprint
                                ));
                            } else if crate::ssh::stderr_indicates_host_key_mismatch(&stderr_captured) {
                                _tree_guard.defuse();
                                return Err(format!(
                                    "SSH_HOST_KEY_MISMATCH: '{}' ({}) serverinin host açarı doğrulanmadı",
                                    server.name, server.ip
                                ));
                            }
                        }
                    }

                    // Bitmə zamanı son flush qeyd-şərtsiz icra olunur və nəticəsi caller-ə ötürülür:
                    if let Some(ref pool) = db {
                        let snapshot = {
                            let lock = logs.lock().await;
                            lock.clone()
                        };
                        crate::deploy::update_logs_helper(pool, deploy_id, &snapshot).await
                            .map_err(|e| format!("Final log flush failed on process completion: {}", e))?;
                    }
                    _tree_guard.defuse();
                    return Ok(exit_status.success());
                }
            }
        }
    }

    async fn run_git_ls_remote(&self, repo_url: &str, branch: &str) -> Result<String, String> {
        if repo_url.trim().is_empty() {
            return Err("Repo URL boşdur".to_string());
        }
        let output = tokio::process::Command::new("git")
            .args(["ls-remote", repo_url, branch])
            .output()
            .await
            .map_err(|e| format!("git ls-remote icra xətası: {}", e))?;

        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).to_string());
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(sha) = stdout.split_whitespace().next() {
            Ok(sha.to_string())
        } else {
            Err("Git remote commit SHA tapılmadı".to_string())
        }
    }

    async fn signal_cancellation(&self, deploy_id: &str) -> Result<(), String> {
        {
            let mut set = self.cancelled_ids.write().await;
            set.insert(deploy_id.to_string());
        }
        let map = self.cancellation_senders.read().await;
        if let Some(tx) = map.get(deploy_id) {
            let _ = tx.send(());
        }
        Ok(())
    }

    async fn register_deployment(&self, deploy_id: &str) -> broadcast::Receiver<()> {
        let mut map = self.cancellation_senders.write().await;
        let (tx, rx) = broadcast::channel(4);
        map.insert(deploy_id.to_string(), tx);
        rx
    }

    async fn unregister_deployment(&self, deploy_id: &str) {
        let mut map = self.cancellation_senders.write().await;
        map.remove(deploy_id);
        let mut set = self.cancelled_ids.write().await;
        set.remove(deploy_id);
    }
}

/// In-memory mock CommandExecutor for isolated unit tests
pub struct MockCommandExecutor {
    pub local_calls: Arc<Mutex<Vec<(String, Vec<String>)>>>,
    pub ssh_calls: Arc<Mutex<Vec<(String, String, String)>>>,
    pub git_responses: Arc<RwLock<HashMap<String, String>>>,
    pub cancelled_deployments: Arc<Mutex<Vec<String>>>,
    pub cancellation_senders: Arc<RwLock<HashMap<String, broadcast::Sender<()>>>>,
}

impl MockCommandExecutor {
    pub fn new() -> Self {
        Self {
            local_calls: Arc::new(Mutex::new(Vec::new())),
            ssh_calls: Arc::new(Mutex::new(Vec::new())),
            git_responses: Arc::new(RwLock::new(HashMap::new())),
            cancelled_deployments: Arc::new(Mutex::new(Vec::new())),
            cancellation_senders: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn set_git_commit(&self, repo_url: &str, sha: &str) {
        let mut map = self.git_responses.write().await;
        map.insert(repo_url.to_string(), sha.to_string());
    }

    pub async fn get_cancelled_deployments(&self) -> Vec<String> {
        self.cancelled_deployments.lock().await.clone()
    }
}

impl Default for MockCommandExecutor {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl CommandExecutor for MockCommandExecutor {
    async fn run_local(&self, program: &str, args: &[&str]) -> Result<(i32, String, String), String> {
        let mut calls = self.local_calls.lock().await;
        calls.push((program.to_string(), args.iter().map(|s| s.to_string()).collect()));
        Ok((0, "mock local output".to_string(), "".to_string()))
    }

    async fn run_local_shell(&self, command: &str, _timeout: std::time::Duration) -> Result<(i32, String, String), String> {
        let mut calls = self.local_calls.lock().await;
        calls.push(("local_shell".to_string(), vec![command.to_string()]));
        Ok((0, "mock local output".to_string(), "".to_string()))
    }

    async fn run_ssh(&self, server: &Server, key_path: &str, command: &str) -> Result<(i32, String, String), String> {
        if crate::ssh::is_local_server(server) {
            return self.run_local_shell(command, std::time::Duration::from_secs(10)).await;
        }
        let mut calls = self.ssh_calls.lock().await;
        calls.push((server.ip.clone(), key_path.to_string(), command.to_string()));
        Ok((0, "mock ssh output".to_string(), "".to_string()))
    }

    async fn run_ssh_checked(
        &self,
        server: &Server,
        key_path: &str,
        command: &str,
        _timeout: std::time::Duration,
        _db: Option<&SqlitePool>,
    ) -> Result<(i32, String, String), String> {
        self.run_ssh(server, key_path, command).await
    }

    async fn run_ssh_stream(
        &self,
        server: &Server,
        key_path: &str,
        command: &str,
        logs: Arc<tokio::sync::Mutex<String>>,
        deploy_id: &str,
        db: Option<SqlitePool>,
    ) -> Result<bool, String> {
        let pre_cancelled = {
            let set = self.cancelled_deployments.lock().await;
            !deploy_id.is_empty() && set.iter().any(|id| id == deploy_id)
        };
        if pre_cancelled {
            let mut lock = logs.lock().await;
            lock.push_str("\n[LƏĞV EDİLDİ] Mock proses başlamazdan əvvəl ləğv siqnalı alınıb.\n");
            return Ok(false);
        }
        if let Some(ref pool) = db {
            if !deploy_id.is_empty() {
                if let Ok(Some((status,))) = sqlx::query_as::<_, (String,)>("SELECT status FROM deployments WHERE id = ?")
                    .bind(deploy_id)
                    .fetch_optional(pool)
                    .await
                {
                    if status == "cancelled" {
                        let mut lock = logs.lock().await;
                        lock.push_str("\n[LƏĞV EDİLDİ] Mock proses başlamazdan əvvəl bazada ləğv statusu qeydə alınıb.\n");
                        return Ok(false);
                    }
                }
            }
        }

        let mut calls = self.ssh_calls.lock().await;
        calls.push((server.ip.clone(), key_path.to_string(), command.to_string()));

        {
            let mut lock = logs.lock().await;
            if command.contains("===PORT_OK===") {
                lock.push_str("===PORT_OK===\n");
            } else if command.contains("===CONN_OK===") {
                lock.push_str("===CONN_OK===\n");
            } else {
                lock.push_str(&format!("[MOCK STREAM] Command executed successfully on {}\n", server.ip));
            }
            if let Some(ref pool) = db {
                let _ = crate::deploy::update_logs_helper(pool, deploy_id, &lock).await;
            }
        }

        // Cancellation yoxlanışı
        let map = self.cancellation_senders.write().await;
        if let Some(tx) = map.get(deploy_id) {
            let mut rx = tx.subscribe();
            if rx.try_recv().is_ok() {
                let mut cancelled = self.cancelled_deployments.lock().await;
                cancelled.push(deploy_id.to_string());
                return Ok(false);
            }
        }

        Ok(true)
    }

    async fn run_git_ls_remote(&self, repo_url: &str, _branch: &str) -> Result<String, String> {
        let map = self.git_responses.read().await;
        if let Some(sha) = map.get(repo_url) {
            Ok(sha.clone())
        } else {
            Ok("a1b2c3d4e5f67890mockcommit".to_string())
        }
    }

    async fn signal_cancellation(&self, deploy_id: &str) -> Result<(), String> {
        let mut cancelled = self.cancelled_deployments.lock().await;
        cancelled.push(deploy_id.to_string());

        let mut map = self.cancellation_senders.write().await;
        if let Some(tx) = map.remove(deploy_id) {
            let _ = tx.send(());
        }
        Ok(())
    }

    async fn register_deployment(&self, deploy_id: &str) -> broadcast::Receiver<()> {
        let mut map = self.cancellation_senders.write().await;
        let (tx, rx) = broadcast::channel(4);
        map.insert(deploy_id.to_string(), tx);
        rx
    }

    async fn unregister_deployment(&self, deploy_id: &str) {
        let mut map = self.cancellation_senders.write().await;
        map.remove(deploy_id);
    }
}
