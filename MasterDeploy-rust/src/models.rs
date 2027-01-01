use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Server {
    pub id: String,
    pub name: String,
    pub ip: String,
    pub ssh_user: String,
    pub ssh_key: String,
    pub ssh_key_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateServerInput {
    pub name: String,
    pub ip: String,
    pub ssh_user: String,
    pub ssh_key: String,
    pub ssh_key_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateServerInput {
    pub name: String,
    pub ip: String,
    pub ssh_user: String,
    pub ssh_key: String,
    pub ssh_key_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ServerResponse {
    pub id: String,
    pub name: String,
    pub ip: String,
    pub ssh_user: String,
    pub ssh_key_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[sqlx(default)]
    pub host_key_status: String,
    #[sqlx(default)]
    pub host_key_algorithm: Option<String>,
    #[sqlx(default)]
    pub host_key_fingerprint: Option<String>,
    #[sqlx(default)]
    pub host_key_trusted_at: Option<String>,
    #[sqlx(default)]
    pub host_key_last_seen_at: Option<String>,
    #[sqlx(default)]
    pub host_key_mismatch_fingerprint: Option<String>,
    #[sqlx(default)]
    pub host_key_mismatch_algorithm: Option<String>,
}

pub const SERVER_RESPONSE_COLUMNS: &str = "id, name, ip, ssh_user, ssh_key_id, \
    CAST(created_at AS TEXT) as created_at, CAST(updated_at AS TEXT) as updated_at, \
    COALESCE(host_key_status, CASE WHEN lower(trim(ip)) = 'local' THEN 'local' ELSE 'unverified' END) as host_key_status, \
    host_key_algorithm, host_key_fingerprint, \
    CAST(host_key_trusted_at AS TEXT) as host_key_trusted_at, \
    CAST(host_key_last_seen_at AS TEXT) as host_key_last_seen_at, \
    host_key_mismatch_fingerprint, host_key_mismatch_algorithm";

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ServerHostKeyRecord {
    pub host_key_status: String,
    pub host_key_algorithm: Option<String>,
    pub host_key_fingerprint: Option<String>,
    pub host_key_public: Option<String>,
    pub host_key_trusted_at: Option<String>,
    pub host_key_last_seen_at: Option<String>,
    pub host_key_mismatch_fingerprint: Option<String>,
    pub host_key_mismatch_algorithm: Option<String>,
    pub host_key_mismatch_public: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustHostKeyInput {
    pub fingerprint: String,
    pub public_key: String,
    pub algorithm: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct SshKeyResponse {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub created_at: String,
    pub used_servers: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct SshKey {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub private_key: String,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateSshKeyInput {
    pub name: String,
    pub description: Option<String>,
    pub private_key: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateSshKeyInput {
    pub name: String,
    pub description: Option<String>,
    pub private_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Application {
    pub id: String,
    pub name: String,
    pub repo_url: String,
    pub branch: String,
    pub port: i64,
    pub server_id: String,
    pub status: String,
    pub env_vars: Option<String>,
    pub build_pack_type: Option<String>,
    pub build_command: Option<String>,
    pub run_command: Option<String>,
    pub dockerfile_path: Option<String>,
    pub entrypoint: Option<String>,
    pub command: Option<String>,
    pub target: Option<String>,
    pub work_dir: Option<String>,
    pub privileged: Option<i64>,
    pub memory_limit: Option<String>,
    pub cpu_limit: Option<f64>,
    pub created_at: String,
    pub updated_at: String,
    pub last_commit_hash: Option<String>,
    #[serde(skip_serializing)]
    pub tunnel_id: Option<String>,
    #[serde(skip_serializing)]
    pub cloudflare_url: Option<String>,
    #[serde(skip_serializing)]
    pub backup_cloudflare_url: Option<String>,
    #[serde(skip_serializing)]
    pub backup_tunnel_id: Option<String>,
    #[serde(skip_serializing)]
    pub cf_worker_url: Option<String>,
    pub deploy_type: Option<String>,
    pub registry_image: Option<String>,
    pub auto_deploy_enabled: Option<i64>,
    pub auto_deploy_interval: Option<i64>,
    pub auto_deploy_timeout: Option<i64>,
    pub last_auto_deploy_check: Option<String>,
    pub current_deployment_id: Option<String>,
    pub deploy_generation: Option<i64>,
    #[sqlx(default)]
    pub runtime_status: Option<String>,
    #[sqlx(default)]
    pub runtime_checked_at: Option<String>,
    #[sqlx(default)]
    pub runtime_error: Option<String>,
    #[sqlx(default)]
    pub runtime_latency_ms: Option<i64>,
    #[sqlx(default)]
    pub runtime_freshness: Option<String>,
    #[sqlx(default)]
    pub status_checking: Option<bool>,
    #[sqlx(default)]
    pub probe_backoff_until: Option<String>,
    #[sqlx(default)]
    pub consecutive_probe_failures: Option<i64>,
    #[sqlx(default)]
    pub probe_deferred: Option<bool>,
    #[sqlx(default)]
    pub probe_defer_reason: Option<String>,
    #[sqlx(default)]
    pub container_port: Option<i64>,
    #[sqlx(default)]
    pub build_context: Option<String>,
    #[sqlx(default)]
    pub health_path: Option<String>,
    #[sqlx(default)]
    pub health_expected_status: Option<String>,
    #[sqlx(default)]
    pub service_kind: Option<String>,
    #[sqlx(default)]
    pub build_mode: Option<String>,
    #[sqlx(default)]
    pub registry_username: Option<String>,
    #[sqlx(default)]
    pub last_built_sha: Option<String>,
    #[sqlx(default)]
    pub last_built_image_id: Option<String>,
    #[sqlx(default)]
    pub last_deploy_status: Option<String>,
    #[sqlx(default)]
    pub last_deploy_error: Option<String>,
    #[sqlx(default)]
    pub running_version: Option<String>,
    #[sqlx(default)]
    pub app_ready: Option<i64>,
    #[sqlx(default)]
    pub last_health_code: Option<i64>,
    #[sqlx(default)]
    pub last_health_checked_at: Option<String>,
    #[sqlx(default)]
    pub active_container_name: Option<String>,
    #[sqlx(default)]
    pub active_host_port: Option<i64>,
    #[sqlx(default)]
    pub active_container_port: Option<i64>,
    #[sqlx(default)]
    pub active_health_path: Option<String>,
    #[sqlx(default)]
    pub active_health_expected: Option<String>,
    #[sqlx(default)]
    pub active_service_kind: Option<String>,
    #[sqlx(default)]
    pub active_image_id: Option<String>,
    #[sqlx(default)]
    pub active_built_sha: Option<String>,
    #[sqlx(default)]
    pub last_deploy_downtime_ms: Option<i64>,
    #[sqlx(default)]
    pub deploy_strategy: Option<String>,
}

impl Application {
    /// Məntiqi layihə adı (`name`) ilə hazırda faktiki xidmət edən aktiv konteyner adını (`active_container_name`) ayırır.
    pub fn effective_container_name(&self) -> &str {
        self.active_container_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.name.trim())
    }
}

pub const APPLICATION_SELECT_COLUMNS_BASE: &str = "id, name, repo_url, branch, port, server_id, status, env_vars, build_pack_type, \
     build_command, run_command, dockerfile_path, entrypoint, command, target, work_dir, \
     privileged, memory_limit, cpu_limit, \
     CAST(created_at AS TEXT) as created_at, CAST(updated_at AS TEXT) as updated_at, \
     last_commit_hash, tunnel_id, cloudflare_url, backup_cloudflare_url, backup_tunnel_id, cf_worker_url, deploy_type, registry_image, \
     auto_deploy_enabled, auto_deploy_interval, auto_deploy_timeout, \
     CAST(last_auto_deploy_check AS TEXT) as last_auto_deploy_check, \
     current_deployment_id, deploy_generation";

pub const APPLICATION_SELECT_COLUMNS: &str = "id, name, repo_url, branch, port, server_id, status, env_vars, build_pack_type, \
     build_command, run_command, dockerfile_path, entrypoint, command, target, work_dir, \
     privileged, memory_limit, cpu_limit, \
     CAST(created_at AS TEXT) as created_at, CAST(updated_at AS TEXT) as updated_at, \
     last_commit_hash, tunnel_id, cloudflare_url, backup_cloudflare_url, backup_tunnel_id, cf_worker_url, deploy_type, registry_image, \
     auto_deploy_enabled, auto_deploy_interval, auto_deploy_timeout, \
     CAST(last_auto_deploy_check AS TEXT) as last_auto_deploy_check, \
     current_deployment_id, deploy_generation, \
     runtime_status, CAST(runtime_checked_at AS TEXT) as runtime_checked_at, runtime_error, runtime_latency_ms, \
     container_port, build_context, health_path, health_expected_status, service_kind, build_mode, registry_username, \
     last_built_sha, last_built_image_id, last_deploy_status, last_deploy_error, running_version, \
     app_ready, last_health_code, CAST(last_health_checked_at AS TEXT) as last_health_checked_at, \
     active_container_name, active_host_port, active_container_port, active_health_path, active_health_expected, \
     active_service_kind, active_image_id, active_built_sha, last_deploy_downtime_ms, deploy_strategy";

#[derive(Debug, Deserialize)]
pub struct CreateApplicationInput {
    pub name: String,
    pub server_id: String,
    pub repo_url: String,
    pub branch: String,
    pub port: i64,
    pub env_vars: Option<String>,
    pub build_pack_type: Option<String>,
    pub build_command: Option<String>,
    pub run_command: Option<String>,
    pub dockerfile_path: Option<String>,
    pub entrypoint: Option<String>,
    pub command: Option<String>,
    pub target: Option<String>,
    pub work_dir: Option<String>,
    pub privileged: Option<i64>,
    pub memory_limit: Option<String>,
    pub cpu_limit: Option<f64>,
    pub deploy_type: Option<String>,
    pub registry_image: Option<String>,
    pub auto_deploy_enabled: Option<i64>,
    pub auto_deploy_interval: Option<i64>,
    pub auto_deploy_timeout: Option<i64>,
    #[serde(default)]
    pub container_port: Option<i64>,
    #[serde(default)]
    pub build_context: Option<String>,
    #[serde(default)]
    pub health_path: Option<String>,
    #[serde(default)]
    pub health_expected_status: Option<String>,
    #[serde(default)]
    pub service_kind: Option<String>,
    #[serde(default)]
    pub build_mode: Option<String>,
    #[serde(default)]
    pub registry_username: Option<String>,
}

/// Distinguishes an omitted JSON field (`Missing`, preserve DB value)
/// from an explicit JSON `null` (`Null`, clear/reset DB value) and `Value(T)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchField<T> {
    Missing,
    Null,
    Value(T),
}

impl<T> Default for PatchField<T> {
    fn default() -> Self {
        Self::Missing
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for PatchField<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Option::<T>::deserialize(deserializer).map(|opt| match opt {
            Some(v) => PatchField::Value(v),
            None => PatchField::Null,
        })
    }
}

impl<T> PatchField<T> {
    pub fn as_opt(&self) -> Option<&T> {
        match self {
            Self::Value(v) => Some(v),
            _ => None,
        }
    }

    pub fn is_present(&self) -> bool {
        !matches!(self, Self::Missing)
    }

    pub fn resolve_owned(self, existing: Option<T>) -> Option<T> {
        match self {
            Self::Missing => existing,
            Self::Null => None,
            Self::Value(v) => Some(v),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateApplicationInput {
    #[serde(default)]
    pub repo_url: PatchField<String>,
    #[serde(default)]
    pub branch: PatchField<String>,
    #[serde(default)]
    pub port: PatchField<i64>,
    #[serde(default)]
    pub env_vars: PatchField<String>,
    #[serde(default)]
    pub build_pack_type: PatchField<String>,
    #[serde(default)]
    pub build_command: PatchField<String>,
    #[serde(default)]
    pub run_command: PatchField<String>,
    #[serde(default)]
    pub dockerfile_path: PatchField<String>,
    #[serde(default)]
    pub entrypoint: PatchField<String>,
    #[serde(default)]
    pub command: PatchField<String>,
    #[serde(default)]
    pub target: PatchField<String>,
    #[serde(default)]
    pub work_dir: PatchField<String>,
    #[serde(default)]
    pub privileged: PatchField<i64>,
    #[serde(default)]
    pub memory_limit: PatchField<String>,
    #[serde(default)]
    pub cpu_limit: PatchField<f64>,
    #[serde(skip_serializing, default)]
    pub cf_worker_url: PatchField<String>,
    #[serde(default)]
    pub deploy_type: PatchField<String>,
    #[serde(default)]
    pub registry_image: PatchField<String>,
    #[serde(default)]
    pub auto_deploy_enabled: PatchField<i64>,
    #[serde(default)]
    pub auto_deploy_interval: PatchField<i64>,
    #[serde(default)]
    pub auto_deploy_timeout: PatchField<i64>,
    #[serde(default)]
    pub container_port: PatchField<i64>,
    #[serde(default)]
    pub build_context: PatchField<String>,
    #[serde(default)]
    pub health_path: PatchField<String>,
    #[serde(default)]
    pub health_expected_status: PatchField<String>,
    #[serde(default)]
    pub service_kind: PatchField<String>,
    #[serde(default)]
    pub build_mode: PatchField<String>,
    #[serde(default)]
    pub registry_username: PatchField<String>,
}

#[derive(Debug, Deserialize)]
pub struct QuickAutoDeployInput {
    pub auto_deploy_enabled: Option<i64>,
    pub auto_deploy_interval: Option<i64>,
    pub auto_deploy_timeout: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct Deployment {
    pub id: String,
    pub application_id: String,
    pub status: String,
    pub logs: String,
    pub created_at: String,
}

#[derive(Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct DeploymentSummary {
    pub id: String,
    pub application_id: String,
    pub status: String,
    pub created_at: String,
    pub finished_at: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DeploymentLogsChunkResponse {
    pub id: String,
    pub application_id: String,
    pub status: String,
    pub created_at: String,
    pub finished_at: Option<String>,
    pub is_finished: bool,
    pub revision: i64,
    pub offset_unit: String,
    pub offset: usize,
    pub next_offset: usize,
    pub total_bytes: usize,
    pub limit: usize,
    pub has_more: bool,
    pub reset: bool,
    pub reset_reason: Option<String>,
    pub chunk: String,
}

#[derive(Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct ActivityLog {
    pub id: String,
    pub message: String,
    pub log_type: String,
    pub module: Option<String>,
    pub operator_name: Option<String>,
    pub target_id: Option<String>,
    pub ip_address: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateActivityLogInput {
    pub message: String,
    pub log_type: String,
    pub module: Option<String>,
    pub operator_name: Option<String>,
    pub target_id: Option<String>,
    pub ip_address: Option<String>,
}

// ==========================================
// Multi-Node Server Plugins & Tunnels Models
// ==========================================

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ServerPlugin {
    pub id: String,
    pub server_id: String,
    pub plugin_name: String,
    pub status: String,
    pub config_json: Option<String>,
    pub installed_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
pub struct InstallServerPluginInput {
    pub server_id: Option<String>,
    pub install_all: Option<bool>,
    pub config_json: Option<String>,
}


// ==========================================
// PostgreSQL Database Manager Models
// ==========================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostgresInstanceStatus {
    pub installed: bool,
    pub running: bool,
    pub container_name: String,
    pub port: u16,
    pub server_ip: String,
    pub data_dir: String,
}

#[derive(Debug, Deserialize)]
pub struct InstallPostgresInput {
    pub port: Option<u16>,
    pub root_password: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreatePostgresDbInput {
    pub app_name: String,
    pub client_ip: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct PostgresDbRecord {
    pub id: String,
    pub server_id: String,
    pub app_name: String,
    pub db_name: String,
    pub db_user: String,
    pub db_password: String,
    pub port: i64,
    pub connection_string: String,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
pub struct AddWhitelistIpInput {
    pub client_ip: String,
    pub port: Option<u16>,
}

#[derive(Debug, Deserialize)]
pub struct TogglePortInput {
    pub open: bool,
    pub port: Option<u16>,
}

