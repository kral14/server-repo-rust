use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const MAX_SCAN_DEPTH: usize = 3;
pub const MAX_SCAN_FILES: usize = 400;
pub const MAX_MANIFEST_BYTES: u64 = 128 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BuildMode {
    Auto,
    Dockerfile,
    Buildpack,
    Image,
}

impl BuildMode {
    pub fn parse(raw: Option<&str>, deploy_type: &str) -> Self {
        if deploy_type == "image" {
            return Self::Image;
        }
        match raw.unwrap_or("auto").trim().to_ascii_lowercase().as_str() {
            "dockerfile" => Self::Dockerfile,
            "buildpack" => Self::Buildpack,
            "image" => Self::Image,
            _ => Self::Auto,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dockerfile => "dockerfile",
            Self::Buildpack => "buildpack",
            Self::Image => "image",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProjectKind {
    Node,
    Python,
    Go,
    Rust,
    Static,
    Compose,
    Unknown,
}

impl ProjectKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Python => "python",
            Self::Go => "go",
            Self::Rust => "rust",
            Self::Static => "static",
            Self::Compose => "compose",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PackageManager {
    Npm,
    NpmCi,
    Pnpm,
    Yarn,
    Bun,
    Pip,
    Go,
    Cargo,
    None,
}

impl PackageManager {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::NpmCi => "npm_ci",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Bun => "bun",
            Self::Pip => "pip",
            Self::Go => "go",
            Self::Cargo => "cargo",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceKind {
    Web,
    Worker,
    Job,
}

impl ServiceKind {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.unwrap_or("web").trim().to_ascii_lowercase().as_str() {
            "" | "web" => Ok(Self::Web),
            "worker" => Ok(Self::Worker),
            "job" => Ok(Self::Job),
            other => Err(format!(
                "Dəstəklənməyən xidmət növü: '{}'. Yalnız web, worker və ya job icazəlidir.",
                other
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Worker => "worker",
            Self::Job => "job",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedCandidate {
    pub kind: String,
    pub path: String,
    pub build_context: String,
    pub dockerfile_path: Option<String>,
    pub package_manager: Option<String>,
    pub start_hint: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlanRequest {
    pub deploy_type: Option<String>,
    pub build_mode: Option<String>,
    pub build_pack_type: Option<String>,
    pub dockerfile_path: Option<String>,
    pub build_context: Option<String>,
    pub work_dir: Option<String>,
    pub build_command: Option<String>,
    pub run_command: Option<String>,
    pub target: Option<String>,
    pub host_port: Option<i64>,
    pub container_port: Option<i64>,
    pub health_path: Option<String>,
    pub health_expected_status: Option<String>,
    pub service_kind: Option<String>,
    pub registry_image: Option<String>,
    pub repo_url: Option<String>,
    pub branch: Option<String>,
    pub github_profile: Option<String>,
    pub explicit_legacy_buildpack: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildPlan {
    pub deploy_type: String,
    pub requested_mode: String,
    pub resolved_mode: String,
    pub project_kind: String,
    pub service_kind: String,
    pub package_manager: String,
    pub dockerfile_path: Option<String>,
    pub build_context: String,
    pub work_dir: Option<String>,
    pub build_command: Option<String>,
    pub start_command: Option<String>,
    pub target: Option<String>,
    pub host_port: Option<i64>,
    pub container_port: Option<i64>,
    pub expose_hint: Option<i64>,
    pub port_env_hint: Option<i64>,
    pub health_path: String,
    pub health_expected_status: String,
    pub commit_sha: Option<String>,
    pub image_digest: Option<String>,
    pub compose_services: Vec<String>,
    pub candidates: Vec<DetectedCandidate>,
    pub reasons: Vec<String>,
    pub warnings: Vec<String>,
    pub missing_fields: Vec<String>,
    pub legacy_conflict: bool,
    pub recommended_mode: Option<String>,
    pub recommended_dockerfile: Option<String>,
    pub supports_https_link: bool,
}

#[derive(Debug, Default)]
pub struct DockerfileHints {
    pub expose_port: Option<i64>,
    pub port_env: Option<i64>,
    pub health_path: Option<String>,
    pub cmd_hint: Option<String>,
    pub has_user_directive: bool,
    pub has_healthcheck: bool,
}

/// Validates a relative path inside the repository (no absolute paths, no `..`, no control/shell chars).
pub fn validate_relative_repo_path(raw: &str, field_name: &str) -> Result<String, String> {
    let s = raw.trim().replace('\\', "/");
    if s.is_empty() || s == "." || s == "./" {
        return Ok(".".to_string());
    }
    if s.starts_with('/') || s.contains('\0') || s.contains('\n') || s.contains('\r') {
        return Err(format!("{} nisbi yol olmalıdır (mütləq yol və idarə simvolları qadağandır).", field_name));
    }
    // Reject Windows drive letter prefix like C:/...
    if s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':' {
        return Err(format!("{} sürücü hərfi olan mütləq yol ola bilməz.", field_name));
    }
    let clean_path = Path::new(&s);
    let mut parts = Vec::new();
    for comp in clean_path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(p) => {
                let ps = p.to_string_lossy();
                if ps.is_empty()
                    || !ps
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._-@+".contains(c))
                {
                    return Err(format!("{} sahəsində icazəsiz simvol var: '{}'.", field_name, ps));
                }
                parts.push(ps.into_owned());
            }
            _ => {
                return Err(format!("{} sahəsində '..' və ya kök qovluğa çıxış qadağandır.", field_name));
            }
        }
    }
    if parts.is_empty() {
        Ok(".".to_string())
    } else {
        Ok(parts.join("/"))
    }
}

/// Ensures a relative path stays strictly inside the canonical repository root (blocks symlink escape).
pub fn resolve_inside_repo(repo_root: &Path, rel: &str) -> Result<PathBuf, String> {
    let norm = validate_relative_repo_path(rel, "repo yolu")?;
    let root_canon = fs::canonicalize(repo_root)
        .map_err(|e| format!("Repo kökü oxuna bilmədi: {}", e))?;
    let joined = if norm == "." {
        root_canon.clone()
    } else {
        root_canon.join(&norm)
    };
    if !joined.exists() {
        return Err(format!("Seçilmiş yol repoda tapılmadı: '{}'.", norm));
    }
    let target_canon = fs::canonicalize(&joined)
        .map_err(|e| format!("Yol həll edilə bilmədi '{}': {}", norm, e))?;
    if !target_canon.starts_with(&root_canon) {
        return Err(format!("Təhlükəsizlik bloku: '{}' repo kökündən kənara çıxır (symlink?).", norm));
    }
    Ok(target_canon)
}

pub fn validate_health_path(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Ok("/".to_string());
    }
    if s.contains("://") || !s.starts_with('/') {
        return Err("Sağlamlıq yolu '/' ilə başlayan nisbi yol olmalıdır (xarici URL qadağandır).".to_string());
    }
    if s.len() > 128 || s.contains("..") || s.contains("//") || s.contains('\n') || s.contains('\r') {
        return Err("Sağlamlıq yolu yolverilməz simvol və ya '..' ehtiva edir.".to_string());
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-?=&".contains(c))
    {
        return Err("Sağlamlıq yolunda icazəsiz simvol var.".to_string());
    }
    Ok(s.to_string())
}

pub fn validate_expected_status(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s == "2xx" {
        return Ok("2xx".to_string());
    }
    if let Ok(code) = s.parse::<u16>() {
        if (200..=499).contains(&code) {
            return Ok(code.to_string());
        }
        return Err("5xx və 000 status kodları heç bir veb planında uğur kimi qəbul edilmir.".to_string());
    }
    if let Some((a, b)) = s.split_once('-') {
        if let (Ok(lo), Ok(hi)) = (a.trim().parse::<u16>(), b.trim().parse::<u16>()) {
            if (200..=499).contains(&lo) && (200..=499).contains(&hi) && lo <= hi {
                return Ok(format!("{}-{}", lo, hi));
            }
            return Err("Status aralığında 5xx və ya 000 qadağandır (yalnız 200-499).".to_string());
        }
    }
    let parts: Vec<&str> = s.split(',').map(|p| p.trim()).collect();
    if !parts.is_empty()
        && parts
            .iter()
            .all(|p| p.parse::<u16>().map(|c| (200..=499).contains(&c)).unwrap_or(false))
    {
        return Ok(parts.join(","));
    }
    Err("Gözlənilən HTTP status formatı yolverilməzdir (yalnız 2xx və ya 200-499; 5xx və 000 qadağandır).".to_string())
}

pub fn status_matches_expectation(code: u16, expectation: &str) -> bool {
    if code == 0 || code >= 500 {
        return false;
    }
    let s = expectation.trim().to_ascii_lowercase();
    if s.is_empty() || s == "2xx" {
        return (200..=299).contains(&code);
    }
    if let Some((a, b)) = s.split_once('-') {
        if let (Ok(lo), Ok(hi)) = (a.trim().parse::<u16>(), b.trim().parse::<u16>()) {
            return code >= lo && code <= hi;
        }
    }
    s.split(',')
        .any(|p| p.trim().parse::<u16>().ok() == Some(code))
}

pub fn parse_compose_services(content: &str) -> Vec<String> {
    let mut services = Vec::new();
    let mut in_services = false;
    let mut child_indent: Option<usize> = None;

    for raw in content.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw.bytes().take_while(|b| *b == b' ').count();
        if indent == 0 {
            in_services = trimmed == "services:";
            child_indent = None;
            continue;
        }
        if !in_services {
            continue;
        }
        if let Some(colon) = trimmed.find(':') {
            let key = trimmed[..colon].trim();
            if key.is_empty() || key.contains(' ') {
                continue;
            }
            if child_indent.is_none() {
                child_indent = Some(indent);
            }
            if Some(indent) == child_indent {
                services.push(key.to_string());
            }
        }
    }
    services
}

pub fn extract_dockerfile_hints(content: &str) -> DockerfileHints {
    let mut hints = DockerfileHints::default();
    let mut ambiguous = false;
    for line in content.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let upper = t.to_ascii_uppercase();
        if upper.starts_with("FROM ") {
            // Build-stage ports do not describe the final runtime image.
            hints = DockerfileHints::default();
            ambiguous = false;
        } else if upper.starts_with("USER ") {
            hints.has_user_directive = true;
        } else if upper.starts_with("EXPOSE ") {
            for value in t[7..].split_whitespace().take_while(|v| !v.starts_with('#')) {
                if value.ends_with("/udp") { continue; }
                let port = value.strip_suffix("/tcp").unwrap_or(value)
                    .parse::<i64>().ok().filter(|p| (1..=65535).contains(p));
                if port.is_none() || (hints.expose_port.is_some() && hints.expose_port != port) {
                    ambiguous = true;
                }
                hints.expose_port = if ambiguous { None } else { port };
            }
        } else if upper.starts_with("ENV ") {
            for word in t[4..].split_whitespace().take_while(|v| !v.starts_with('#')) {
                if let Some(value) = word.strip_prefix("PORT=") {
                    hints.port_env = value.trim_matches('"').trim_matches('\'')
                        .parse::<i64>().ok().filter(|p| (1..=65535).contains(p));
                }
            }
        } else if upper.starts_with("HEALTHCHECK ") {
            hints.has_healthcheck = true;
            // Extract relative path like '/api/health' if present after host/port or literal path
            for marker in ["/api/health", "/healthz", "/health", "/readyz", "/ready"] {
                if t.contains(marker) {
                    hints.health_path = Some(marker.to_string());
                    break;
                }
            }
        } else if upper.starts_with("CMD ") {
            hints.cmd_hint = Some(t[4..].trim().to_string());
        }
    }
    hints
}

fn read_bounded(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn detect_node_pm(dir: &Path) -> PackageManager {
    if dir.join("pnpm-lock.yaml").is_file() {
        PackageManager::Pnpm
    } else if dir.join("yarn.lock").is_file() {
        PackageManager::Yarn
    } else if dir.join("bun.lockb").is_file() || dir.join("bun.lock").is_file() {
        PackageManager::Bun
    } else if dir.join("package-lock.json").is_file() {
        PackageManager::NpmCi
    } else {
        PackageManager::Npm
    }
}

fn parse_node_package_info(content: &str) -> (bool, Option<String>) {
    let val: serde_json::Value = match serde_json::from_str(content) {
        Ok(v) => v,
        Err(_) => return (false, None),
    };
    let scripts = val.get("scripts").and_then(|s| s.as_object());
    let has_build = scripts.and_then(|s| s.get("build")).is_some();
    let start = scripts
        .and_then(|s| s.get("start"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    (has_build, start)
}

fn parse_cargo_bins(content: &str) -> (bool, Vec<String>) {
    let is_workspace = content.lines().any(|l| l.trim() == "[workspace]");
    let mut bins = Vec::new();
    let mut section = String::new();
    for raw in content.lines() {
        let t = raw.trim();
        if t.starts_with('[') && t.ends_with(']') {
            section = t.to_string();
            continue;
        }
        if (section == "[package]" || section == "[[bin]]") && t.starts_with("name") {
            if let Some((_, rhs)) = t.split_once('=') {
                let name = rhs.trim().trim_matches('"').trim_matches('\'');
                if !name.is_empty() && !bins.contains(&name.to_string()) {
                    bins.push(name.to_string());
                }
            }
        }
    }
    (is_workspace, bins)
}

/// Scans a local repository root safely without executing code or escaping symlinks.
pub fn analyze_local_repo(repo_root: &Path, req: &PlanRequest) -> Result<BuildPlan, String> {
    let deploy_type = req
        .deploy_type
        .as_deref()
        .unwrap_or("git")
        .trim()
        .to_ascii_lowercase();
    let service_kind = ServiceKind::parse(req.service_kind.as_deref())?;
    let health_path = validate_health_path(req.health_path.as_deref().unwrap_or("/"))?;
    let health_expected =
        validate_expected_status(req.health_expected_status.as_deref().unwrap_or("2xx"))?;
    let requested_mode = BuildMode::parse(
        req.build_mode.as_deref().or(req.build_pack_type.as_deref()),
        &deploy_type,
    );

    if deploy_type == "image" {
        let img = req.registry_image.as_deref().unwrap_or("").trim();
        let mut missing = Vec::new();
        if img.is_empty() {
            missing.push("registry_image".to_string());
        }
        return Ok(BuildPlan {
            deploy_type: "image".to_string(),
            requested_mode: "image".to_string(),
            resolved_mode: "image".to_string(),
            project_kind: "unknown".to_string(),
            service_kind: service_kind.as_str().to_string(),
            package_manager: "none".to_string(),
            dockerfile_path: None,
            build_context: ".".to_string(),
            work_dir: req.work_dir.clone().filter(|s| !s.trim().is_empty()),
            build_command: None,
            start_command: req.run_command.clone().filter(|s| !s.trim().is_empty()),
            target: None,
            host_port: req.host_port,
            container_port: req.container_port.or(req.host_port),
            expose_hint: None,
            port_env_hint: None,
            health_path,
            health_expected_status: health_expected,
            commit_sha: None,
            image_digest: None,
            compose_services: Vec::new(),
            candidates: Vec::new(),
            reasons: vec!["Hazır Docker registry imici seçilib — Git, branch və qurucu tələb olunmur.".to_string()],
            warnings: Vec::new(),
            missing_fields: missing,
            legacy_conflict: false,
            recommended_mode: None,
            recommended_dockerfile: None,
            supports_https_link: service_kind == ServiceKind::Web,
        });
    }

    let root_canon = fs::canonicalize(repo_root)
        .map_err(|e| format!("Repo qovluğu oxuna bilmədi: {}", e))?;

    let req_context = validate_relative_repo_path(
        req.build_context.as_deref().unwrap_or("."),
        "build_context",
    )?;
    let _ = resolve_inside_repo(&root_canon, &req_context)?;

    let mut reasons = Vec::new();
    let mut warnings = Vec::new();
    let mut missing_fields = Vec::new();
    let mut candidates = Vec::new();

    // Detect root Compose file
    let compose_file = ["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"]
        .iter()
        .map(|f| root_canon.join(f))
        .find(|p| p.is_file());
    let compose_services = compose_file
        .as_ref()
        .and_then(|p| read_bounded(p))
        .map(|c| parse_compose_services(&c))
        .unwrap_or_default();

    // Detect root Dockerfile
    let root_df_path = root_canon.join("Dockerfile");
    let has_root_dockerfile = root_df_path.is_file();
    let root_df_hints = if has_root_dockerfile {
        read_bounded(&root_df_path).map(|c| extract_dockerfile_hints(&c))
    } else {
        None
    };

    // Bounded BFS scan for Dockerfiles & manifests (skipping .git / node_modules / target / dist)
    let ignored: HashSet<&'static str> = [
        ".git",
        "node_modules",
        "target",
        ".venv",
        "venv",
        "__pycache__",
        "dist",
        "build",
    ]
    .into_iter()
    .collect();

    let mut queue: Vec<(PathBuf, usize)> = vec![(root_canon.clone(), 0)];
    let mut seen_files = 0usize;
    let mut found_dockerfiles: Vec<String> = Vec::new();
    let mut manifest_dirs: Vec<(String, ProjectKind, PackageManager, Option<String>)> = Vec::new();

    while let Some((dir, depth)) = queue.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            if seen_files >= MAX_SCAN_FILES {
                warnings.push("Repo böyük olduğu üçün skan 400 elementlə məhdudlaşdırıldı.".to_string());
                break;
            }
            let path = entry.path();
            let ft = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if ft.is_dir() {
                if depth < MAX_SCAN_DEPTH && !ignored.contains(name.as_str()) {
                    queue.push((path, depth + 1));
                }
                continue;
            }
            seen_files += 1;
            let rel_dir = path
                .parent()
                .and_then(|p| p.strip_prefix(&root_canon).ok())
                .map(|p| {
                    let s = p.to_string_lossy().replace('\\', "/");
                    if s.is_empty() { ".".to_string() } else { s }
                })
                .unwrap_or_else(|| ".".to_string());
            let rel_file = if rel_dir == "." {
                name.clone()
            } else {
                format!("{}/{}", rel_dir, name)
            };

            if name == "Dockerfile" || name.starts_with("Dockerfile.") {
                found_dockerfiles.push(rel_file);
            } else if name == "package.json" {
                let pm = detect_node_pm(&dir);
                let start = read_bounded(&path).and_then(|c| parse_node_package_info(&c).1);
                manifest_dirs.push((rel_dir, ProjectKind::Node, pm, start));
            } else if name == "requirements.txt" {
                let start = if dir.join("main.py").is_file() {
                    Some("python main.py".to_string())
                } else if dir.join("app.py").is_file() {
                    Some("python app.py".to_string())
                } else {
                    None
                };
                manifest_dirs.push((rel_dir, ProjectKind::Python, PackageManager::Pip, start));
            } else if name == "go.mod" {
                manifest_dirs.push((rel_dir, ProjectKind::Go, PackageManager::Go, Some("./main".to_string())));
            } else if name == "Cargo.toml" {
                let (is_ws, bins) = read_bounded(&path)
                    .map(|c| parse_cargo_bins(&c))
                    .unwrap_or((false, Vec::new()));
                let hint = if !is_ws && bins.len() == 1 {
                    Some(format!("./{}", bins[0]))
                } else {
                    None
                };
                manifest_dirs.push((rel_dir, ProjectKind::Rust, PackageManager::Cargo, hint));
            }
        }
    }

    let has_root_index_html = root_canon.join("index.html").is_file();

    // Build candidate list
    for df in &found_dockerfiles {
        let ctx = df
            .rsplit_once('/')
            .map(|(d, _)| d.to_string())
            .unwrap_or_else(|| ".".to_string());
        candidates.push(DetectedCandidate {
            kind: "dockerfile".to_string(),
            path: df.clone(),
            build_context: if df == "Dockerfile" { ".".to_string() } else { ctx },
            dockerfile_path: Some(df.clone()),
            package_manager: None,
            start_hint: None,
            note: "Mövcud Dockerfile".to_string(),
        });
    }
    for (dir, kind, pm, start) in &manifest_dirs {
        candidates.push(DetectedCandidate {
            kind: kind.as_str().to_string(),
            path: dir.clone(),
            build_context: dir.clone(),
            dockerfile_path: None,
            package_manager: Some(pm.as_str().to_string()),
            start_hint: start.clone(),
            note: format!("{} manifesti ({})", kind.as_str(), dir),
        });
    }

    if compose_services.len() > 1 {
        warnings.push(format!(
            "Çoxservisli Compose faylı aşkarlandı ({}). Hazırkı versiya çoxservisli Compose-u özbaşına işə salmır — tək xidmət və ya Dockerfile seçin.",
            compose_services.join(", ")
        ));
    } else if compose_services.len() == 1 && has_root_dockerfile {
        reasons.push(format!(
            "Kökdə həm Dockerfile, həm də Compose ({}) var. Avtomatik rejim kök Dockerfile və kök kontekstə üstünlük verdi; iki konfiqurasiya qarışdırılmadı.",
            compose_services[0]
        ));
    }

    // Legacy conflict: explicitly stored 'buildpack', yet repo has root Dockerfile
    let legacy_conflict = requested_mode == BuildMode::Buildpack && has_root_dockerfile;
    if legacy_conflict {
        warnings.push(
            "Köhnə sazlamada 'Buildpack' seçilib, lakin repoda kök 'Dockerfile' mövcuddur. Seçiminiz səssiz dəyişdirilmədi; tövsiyə olunan Dockerfile planını təsdiqləyin.".to_string(),
        );
    }

    // Explicit Dockerfile mode
    if requested_mode == BuildMode::Dockerfile {
        let df_rel = validate_relative_repo_path(
            req.dockerfile_path.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("Dockerfile"),
            "dockerfile_path",
        )?;
        let df_abs = match resolve_inside_repo(&root_canon, &df_rel) {
            Ok(p) if p.is_file() => p,
            Ok(_) => {
                missing_fields.push("dockerfile_path".to_string());
                warnings.push(format!("'{}' fayl deyil, qovluqdur.", df_rel));
                return Ok(BuildPlan {
                    deploy_type: "git".to_string(),
                    requested_mode: "dockerfile".to_string(),
                    resolved_mode: "needs_selection".to_string(),
                    project_kind: ProjectKind::Unknown.as_str().to_string(),
                    service_kind: service_kind.as_str().to_string(),
                    package_manager: "none".to_string(),
                    dockerfile_path: Some(df_rel),
                    build_context: req_context,
                    work_dir: req.work_dir.clone().filter(|s| !s.trim().is_empty()),
                    build_command: None,
                    start_command: None,
                    target: req.target.clone().filter(|s| !s.trim().is_empty()),
                    host_port: req.host_port,
                    container_port: req.container_port.or(req.host_port),
                    expose_hint: None,
                    port_env_hint: None,
                    health_path,
                    health_expected_status: health_expected,
                    commit_sha: None,
                    image_digest: None,
                    compose_services,
                    candidates,
                    reasons,
                    warnings,
                    missing_fields,
                    legacy_conflict: false,
                    recommended_mode: None,
                    recommended_dockerfile: found_dockerfiles.first().cloned(),
                    supports_https_link: service_kind == ServiceKind::Web,
                });
            }
            Err(e) => {
                missing_fields.push("dockerfile_path".to_string());
                warnings.push(format!("Seçilən Dockerfile tapılmadı ({}). Saxta fallback yaradılmadı.", e));
                return Ok(BuildPlan {
                    deploy_type: "git".to_string(),
                    requested_mode: "dockerfile".to_string(),
                    resolved_mode: "needs_selection".to_string(),
                    project_kind: ProjectKind::Unknown.as_str().to_string(),
                    service_kind: service_kind.as_str().to_string(),
                    package_manager: "none".to_string(),
                    dockerfile_path: Some(df_rel),
                    build_context: req_context,
                    work_dir: req.work_dir.clone().filter(|s| !s.trim().is_empty()),
                    build_command: None,
                    start_command: None,
                    target: req.target.clone().filter(|s| !s.trim().is_empty()),
                    host_port: req.host_port,
                    container_port: req.container_port.or(req.host_port),
                    expose_hint: None,
                    port_env_hint: None,
                    health_path,
                    health_expected_status: health_expected,
                    commit_sha: None,
                    image_digest: None,
                    compose_services,
                    candidates,
                    reasons,
                    warnings,
                    missing_fields,
                    legacy_conflict: false,
                    recommended_mode: if !manifest_dirs.is_empty() { Some("buildpack".to_string()) } else { None },
                    recommended_dockerfile: found_dockerfiles.first().cloned(),
                    supports_https_link: service_kind == ServiceKind::Web,
                });
            }
        };
        let hints = read_bounded(&df_abs).map(|c| extract_dockerfile_hints(&c)).unwrap_or_default();
        let eff_health = if req.health_path.as_deref().unwrap_or("").trim().is_empty() {
            hints.health_path.clone().unwrap_or(health_path)
        } else {
            health_path
        };
        let eff_cport = req.container_port.or(hints.port_env).or(hints.expose_port).or(req.host_port);
        if let (Some(port), Some(expose)) = (hints.port_env, hints.expose_port) {
            if req.container_port.is_none() && port != expose {
                warnings.push(format!("Dockerfile daxilində PORT={port} və EXPOSE {expose} fərqlidir. Konteyner portunu seçin."));
            }
        }
        reasons.push(format!("Açıq seçilmiş Dockerfile: '{}' (kontekst: '{}').", df_rel, req_context));
        return Ok(BuildPlan {
            deploy_type: "git".to_string(),
            requested_mode: "dockerfile".to_string(),
            resolved_mode: "dockerfile".to_string(),
            project_kind: ProjectKind::Unknown.as_str().to_string(),
            service_kind: service_kind.as_str().to_string(),
            package_manager: "none".to_string(),
            dockerfile_path: Some(df_rel),
            build_context: req_context,
            work_dir: req.work_dir.clone().filter(|s| !s.trim().is_empty()),
            build_command: None,
            start_command: hints.cmd_hint,
            target: req.target.clone().filter(|s| !s.trim().is_empty()),
            host_port: req.host_port,
            container_port: eff_cport,
            expose_hint: hints.expose_port,
            port_env_hint: hints.port_env,
            health_path: eff_health,
            health_expected_status: health_expected,
            commit_sha: None,
            image_digest: None,
            compose_services,
            candidates,
            reasons,
            warnings,
            missing_fields,
            legacy_conflict: false,
            recommended_mode: None,
            recommended_dockerfile: None,
            supports_https_link: service_kind == ServiceKind::Web,
        });
    }

    // Auto mode prefers valid root Dockerfile
    if requested_mode == BuildMode::Auto && has_root_dockerfile {
        let hints = root_df_hints.unwrap_or_default();
        let eff_health = if req.health_path.as_deref().unwrap_or("").trim().is_empty() {
            hints.health_path.clone().unwrap_or(health_path)
        } else {
            health_path
        };
        let eff_cport = req.container_port.or(hints.port_env).or(hints.expose_port).or(req.host_port);
        if let (Some(port), Some(expose)) = (hints.port_env, hints.expose_port) {
            if req.container_port.is_none() && port != expose {
                warnings.push(format!("Dockerfile daxilində PORT={port} və EXPOSE {expose} fərqlidir. Konteyner portunu seçin."));
            }
        }
        reasons.push("Avtomatik rejim kök Dockerfile-a üstünlük verdi (kontekst: repo kökü '.').".to_string());
        return Ok(BuildPlan {
            deploy_type: "git".to_string(),
            requested_mode: "auto".to_string(),
            resolved_mode: "dockerfile".to_string(),
            project_kind: ProjectKind::Unknown.as_str().to_string(),
            service_kind: service_kind.as_str().to_string(),
            package_manager: "none".to_string(),
            dockerfile_path: Some("Dockerfile".to_string()),
            build_context: ".".to_string(),
            work_dir: req.work_dir.clone().filter(|s| !s.trim().is_empty()),
            build_command: None,
            start_command: hints.cmd_hint,
            target: req.target.clone().filter(|s| !s.trim().is_empty()),
            host_port: req.host_port,
            container_port: eff_cport,
            expose_hint: hints.expose_port,
            port_env_hint: hints.port_env,
            health_path: eff_health,
            health_expected_status: health_expected,
            commit_sha: None,
            image_digest: None,
            compose_services,
            candidates,
            reasons,
            warnings,
            missing_fields,
            legacy_conflict: false,
            recommended_mode: None,
            recommended_dockerfile: None,
            supports_https_link: service_kind == ServiceKind::Web,
        });
    }

    // Buildpack (or Auto fallback when no root Dockerfile exists)
    // Check manifests inside selected build_context first
    let ctx_matches: Vec<&(String, ProjectKind, PackageManager, Option<String>)> = manifest_dirs
        .iter()
        .filter(|(d, _, _, _)| d == &req_context)
        .collect();

    if let Some((_, kind, pm, start_hint)) = ctx_matches.first() {
        let start_cmd = req
            .run_command
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
            .or_else(|| start_hint.clone());
        if start_cmd.is_none() && matches!(kind, ProjectKind::Python | ProjectKind::Rust) {
            missing_fields.push("run_command".to_string());
            warnings.push(format!(
                "{} layihəsi üçün başlanğıc əmri/hədəf avtomatik müəyyən edilə bilmədi.",
                kind.as_str()
            ));
        }
        reasons.push(format!(
            "'{}' qovluğunda {} manifesti aşkarlandı (paket meneceri: {}).",
            req_context,
            kind.as_str(),
            pm.as_str()
        ));
        return Ok(BuildPlan {
            deploy_type: "git".to_string(),
            requested_mode: requested_mode.as_str().to_string(),
            resolved_mode: if legacy_conflict {
                "buildpack".to_string()
            } else {
                "buildpack".to_string()
            },
            project_kind: kind.as_str().to_string(),
            service_kind: service_kind.as_str().to_string(),
            package_manager: pm.as_str().to_string(),
            dockerfile_path: None,
            build_context: req_context,
            work_dir: req.work_dir.clone().filter(|s| !s.trim().is_empty()),
            build_command: req.build_command.clone().filter(|s| !s.trim().is_empty()),
            start_command: start_cmd,
            target: None,
            host_port: req.host_port,
            container_port: req.container_port.or(req.host_port),
            expose_hint: root_df_hints.as_ref().and_then(|h| h.expose_port),
            port_env_hint: root_df_hints.as_ref().and_then(|h| h.port_env),
            health_path,
            health_expected_status: health_expected,
            commit_sha: None,
            image_digest: None,
            compose_services,
            candidates,
            reasons,
            warnings,
            missing_fields,
            legacy_conflict,
            recommended_mode: if legacy_conflict {
                Some("dockerfile".to_string())
            } else {
                None
            },
            recommended_dockerfile: if legacy_conflict {
                Some("Dockerfile".to_string())
            } else {
                None
            },
            supports_https_link: service_kind == ServiceKind::Web,
        });
    }

    // Multiple sub-apps or Dockerfiles found -> user MUST select
    if manifest_dirs.len() > 1 || found_dockerfiles.len() > 1 {
        missing_fields.push("build_context".to_string());
        warnings.push("Repoda bir neçə tətbiq/Dockerfile namizədi tapıldı. Hansı xidmətin yığılacağını seçin.".to_string());
        return Ok(BuildPlan {
            deploy_type: "git".to_string(),
            requested_mode: requested_mode.as_str().to_string(),
            resolved_mode: "needs_selection".to_string(),
            project_kind: ProjectKind::Unknown.as_str().to_string(),
            service_kind: service_kind.as_str().to_string(),
            package_manager: "none".to_string(),
            dockerfile_path: None,
            build_context: req_context,
            work_dir: req.work_dir.clone().filter(|s| !s.trim().is_empty()),
            build_command: None,
            start_command: None,
            target: None,
            host_port: req.host_port,
            container_port: req.container_port.or(req.host_port),
            expose_hint: None,
            port_env_hint: None,
            health_path,
            health_expected_status: health_expected,
            commit_sha: None,
            image_digest: None,
            compose_services,
            candidates,
            reasons,
            warnings,
            missing_fields,
            legacy_conflict,
            recommended_mode: if legacy_conflict { Some("dockerfile".to_string()) } else { None },
            recommended_dockerfile: if legacy_conflict { Some("Dockerfile".to_string()) } else { None },
            supports_https_link: service_kind == ServiceKind::Web,
        });
    }

    // Single sub-app candidate (no root manifest): recommend it explicitly instead of guessing static!
    if manifest_dirs.len() == 1 {
        let (dir, kind, pm, start_hint) = &manifest_dirs[0];
        if requested_mode == BuildMode::Buildpack && legacy_conflict {
            warnings.push(format!(
                "Kökdə manifest yoxdur, '{}' altında {} tapıldı, həmçinin kökdə Dockerfile var. Dockerfile planı tövsiyə olunur.",
                dir, kind.as_str()
            ));
        } else {
            warnings.push(format!(
                "Kökdə manifest yoxdur, lakin '{}' alt qovluğunda {} layihəsi tapıldı. Yığım kontekstini seçin və ya təsdiqləyin.",
                dir, kind.as_str()
            ));
        }
        missing_fields.push("build_context".to_string());
        return Ok(BuildPlan {
            deploy_type: "git".to_string(),
            requested_mode: requested_mode.as_str().to_string(),
            resolved_mode: "needs_selection".to_string(),
            project_kind: kind.as_str().to_string(),
            service_kind: service_kind.as_str().to_string(),
            package_manager: pm.as_str().to_string(),
            dockerfile_path: None,
            build_context: dir.clone(),
            work_dir: req.work_dir.clone().filter(|s| !s.trim().is_empty()),
            build_command: None,
            start_command: start_hint.clone(),
            target: None,
            host_port: req.host_port,
            container_port: req.container_port.or(req.host_port),
            expose_hint: root_df_hints.as_ref().and_then(|h| h.expose_port),
            port_env_hint: root_df_hints.as_ref().and_then(|h| h.port_env),
            health_path,
            health_expected_status: health_expected,
            commit_sha: None,
            image_digest: None,
            compose_services,
            candidates,
            reasons,
            warnings,
            missing_fields,
            legacy_conflict,
            recommended_mode: if legacy_conflict { Some("dockerfile".to_string()) } else { None },
            recommended_dockerfile: if legacy_conflict { Some("Dockerfile".to_string()) } else { None },
            supports_https_link: service_kind == ServiceKind::Web,
        });
    }

    // Pure root static site ONLY (root index.html + zero server manifests + zero multi-service compose)
    if has_root_index_html && manifest_dirs.is_empty() && compose_services.is_empty() {
        reasons.push("Kök qovluqda yalnız index.html aşkarlandı — statik Nginx sayt planı seçildi.".to_string());
        return Ok(BuildPlan {
            deploy_type: "git".to_string(),
            requested_mode: requested_mode.as_str().to_string(),
            resolved_mode: "buildpack".to_string(),
            project_kind: ProjectKind::Static.as_str().to_string(),
            service_kind: service_kind.as_str().to_string(),
            package_manager: "none".to_string(),
            dockerfile_path: None,
            build_context: ".".to_string(),
            work_dir: None,
            build_command: None,
            start_command: Some("nginx -g 'daemon off;'".to_string()),
            target: None,
            host_port: req.host_port,
            container_port: req.container_port.or(Some(8080)),
            expose_hint: Some(8080),
            port_env_hint: None,
            health_path,
            health_expected_status: health_expected,
            commit_sha: None,
            image_digest: None,
            compose_services,
            candidates,
            reasons,
            warnings,
            missing_fields,
            legacy_conflict,
            recommended_mode: None,
            recommended_dockerfile: None,
            supports_https_link: service_kind == ServiceKind::Web,
        });
    }

    // Unknown repo: NEVER claim static, NEVER generate sleep 3600!
    missing_fields.push("build_mode".to_string());
    warnings.push("Qurucu seçilməlidir: uyğun Dockerfile və ya dəstəklənən layihə manifesti tapılmadı (saxta 'sleep' imici yaradılmır).".to_string());
    Ok(BuildPlan {
        deploy_type: "git".to_string(),
        requested_mode: requested_mode.as_str().to_string(),
        resolved_mode: "needs_selection".to_string(),
        project_kind: if !compose_services.is_empty() {
            ProjectKind::Compose.as_str().to_string()
        } else {
            ProjectKind::Unknown.as_str().to_string()
        },
        service_kind: service_kind.as_str().to_string(),
        package_manager: "none".to_string(),
        dockerfile_path: None,
        build_context: req_context,
        work_dir: None,
        build_command: None,
        start_command: None,
        target: None,
        host_port: req.host_port,
        container_port: req.container_port.or(req.host_port),
        expose_hint: None,
        port_env_hint: None,
        health_path,
        health_expected_status: health_expected,
        commit_sha: None,
        image_digest: None,
        compose_services,
        candidates,
        reasons,
        warnings,
        missing_fields,
        legacy_conflict: false,
        recommended_mode: None,
        recommended_dockerfile: None,
        supports_https_link: service_kind == ServiceKind::Web,
    })
}

/// Generates a clean, secret-free Dockerfile (zero runtime ENV baked into layers, zero Cargo.lock deletion, zero sleep 3600).
pub fn build_safe_generated_dockerfile(
    kind: ProjectKind,
    pm: PackageManager,
    container_port: i64,
    build_command: &str,
    run_command: &str,
    has_build_script: bool,
    cargo_bin: Option<&str>,
    use_buildkit_cache: bool,
) -> Result<String, String> {
    let port = if (1..=65535).contains(&container_port) {
        container_port
    } else {
        8080
    };
    let cmd_directive = |c: &str| -> String {
        let j = serde_json::to_string(c).unwrap_or_else(|_| "\"sh\"".to_string());
        format!("CMD [\"sh\", \"-c\", {}]", j)
    };
    let bc = build_command.trim();
    let rc = run_command.trim();

    match kind {
        ProjectKind::Node => {
            let install_cmd = match pm {
                PackageManager::Pnpm => "corepack enable && pnpm install --frozen-lockfile",
                PackageManager::Yarn => "corepack enable && yarn install --frozen-lockfile",
                PackageManager::Bun => "npm install -g bun && bun install --frozen-lockfile",
                PackageManager::NpmCi => "npm ci",
                _ => "npm install",
            };
            let run_build = if !bc.is_empty() {
                bc.to_string()
            } else if has_build_script {
                match pm {
                    PackageManager::Pnpm => format!("{} && pnpm run build", install_cmd),
                    PackageManager::Yarn => format!("{} && yarn build", install_cmd),
                    PackageManager::Bun => format!("{} && bun run build", install_cmd),
                    _ => format!("{} && npm run build", install_cmd),
                }
            } else {
                install_cmd.to_string()
            };
            let start = if !rc.is_empty() {
                cmd_directive(rc)
            } else {
                match pm {
                    PackageManager::Pnpm => "CMD [\"pnpm\", \"start\"]".to_string(),
                    PackageManager::Yarn => "CMD [\"yarn\", \"start\"]".to_string(),
                    PackageManager::Bun => "CMD [\"bun\", \"run\", \"start\"]".to_string(),
                    _ => "CMD [\"npm\", \"start\"]".to_string(),
                }
            };
            Ok(format!(
                "FROM node:20-alpine AS builder\nWORKDIR /app\nCOPY . .\nRUN {run_build}\n\
                 FROM node:20-alpine\nWORKDIR /app\nCOPY --from=builder /app .\n\
                 EXPOSE {port}\n{start}\n"
            ))
        }
        ProjectKind::Python => {
            let run_build = if !bc.is_empty() {
                bc.to_string()
            } else {
                "pip install --no-cache-dir -r requirements.txt".to_string()
            };
            if rc.is_empty() {
                return Err("Python layihəsi üçün başlanğıc əmri (run_command) tələb olunur (təxmin edilmir).".to_string());
            }
            let start = cmd_directive(rc);
            Ok(format!(
                "FROM python:3.12-slim\nWORKDIR /app\nCOPY . .\nRUN {run_build}\n\
                 EXPOSE {port}\n{start}\n"
            ))
        }
        ProjectKind::Go => {
            let run_build = if !bc.is_empty() {
                bc.to_string()
            } else {
                "CGO_ENABLED=0 go build -o /app/main .".to_string()
            };
            let start = if !rc.is_empty() {
                cmd_directive(rc)
            } else {
                "CMD [\"./main\"]".to_string()
            };
            Ok(format!(
                "FROM golang:1.22-alpine AS builder\nWORKDIR /app\nCOPY . .\nRUN {run_build}\n\
                 FROM alpine:latest\nRUN apk add --no-cache ca-certificates\nWORKDIR /app\n\
                 COPY --from=builder /app/main ./main\nEXPOSE {port}\n{start}\n"
            ))
        }
        ProjectKind::Rust => {
            let run_build = if !bc.is_empty() {
                bc.to_string()
            } else if let Some(bin) = cargo_bin.filter(|b| !b.trim().is_empty()) {
                format!("cargo build --release --locked --bin {}", crate::utils::shell_escape(bin.trim()))
            } else {
                "cargo build --release --locked".to_string()
            };
            let bin_name = cargo_bin
                .map(|b| b.trim().to_string())
                .filter(|b| !b.is_empty())
                .ok_or_else(|| "Rust layihəsi üçün binary hədəfi dəqiqləşdirilməlidir (workspace/multi-bin).".to_string())?;
            let cache_prefix = if use_buildkit_cache {
                "--mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/app/target "
            } else {
                ""
            };
            let copy_bin = format!(
                "cp ./target/release/{} /app/app_bin",
                crate::utils::shell_escape(&bin_name)
            );
            let start = if !rc.is_empty() {
                cmd_directive(rc)
            } else {
                "CMD [\"./app_bin\"]".to_string()
            };
            Ok(format!(
                "FROM rust:1-slim AS builder\nRUN apt-get update && apt-get install -y pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*\n\
                 WORKDIR /app\nCOPY . .\nRUN {cache_prefix}{run_build} && {copy_bin}\n\
                 FROM debian:bookworm-slim\nRUN apt-get update && apt-get install -y libssl3 ca-certificates && rm -rf /var/lib/apt/lists/*\n\
                 WORKDIR /app\nCOPY --from=builder /app/app_bin ./app_bin\nEXPOSE {port}\n{start}\n"
            ))
        }
        ProjectKind::Static => Ok(format!(
            "FROM nginx:stable-alpine\n\
             COPY . /usr/share/nginx/html\n\
             RUN printf 'server {{\\n  listen {port};\\n  root /usr/share/nginx/html;\\n  index index.html;\\n  location / {{ try_files $uri $uri/ /index.html; }}\\n}}\\n' > /etc/nginx/conf.d/default.conf\n\
             EXPOSE {port}\n\
             CMD [\"nginx\", \"-g\", \"daemon off;\"]\n"
        )),
        ProjectKind::Compose => Err("Çoxservisli Compose özbaşına işə salınmır — Dockerfile və ya tək xidmət seçin.".to_string()),
        ProjectKind::Unknown => Err("Qurucu seçilməlidir: dəstəklənən layihə tipi aşkarlanmadı.".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_repo(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("md_bp_{}_{}", label, nanos));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lechek_layout_prefers_root_dockerfile_and_reports_compose() {
        let root = make_temp_repo("lechek");
        fs::create_dir_all(root.join("server/public")).unwrap();
        fs::write(
            root.join("Dockerfile"),
            "FROM node:20-alpine\nUSER node\nENV PORT=8080\nEXPOSE 8080\nHEALTHCHECK CMD node -e \"fetch('http://127.0.0.1:8080/api/health')\"\nCMD [\"node\",\"main.mjs\"]\n",
        )
        .unwrap();
        fs::write(
            root.join("compose.yaml"),
            "services:\n  app:\n    build: .\n    ports:\n      - \"8082:8080\"\n",
        )
        .unwrap();
        fs::write(
            root.join("server/package.json"),
            r#"{"name":"lechek-synth","scripts":{"start":"node main.mjs"}}"#,
        )
        .unwrap();
        fs::write(root.join("server/package-lock.json"), "{}").unwrap();
        fs::write(root.join("server/public/index.html"), "<html></html>").unwrap();

        let plan = analyze_local_repo(
            &root,
            &PlanRequest {
                build_mode: Some("auto".into()),
                host_port: Some(8082),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(plan.resolved_mode, "dockerfile");
        assert_eq!(plan.dockerfile_path.as_deref(), Some("Dockerfile"));
        assert_eq!(plan.build_context, ".");
        assert_eq!(plan.expose_hint, Some(8080));
        assert_eq!(plan.container_port, Some(8080));
        assert_eq!(plan.health_path, "/api/health");
        assert_eq!(plan.compose_services, vec!["app"]);
        assert!(!plan.legacy_conflict);
        assert!(plan.reasons.iter().any(|r| r.contains("Compose")));

        // Legacy explicit buildpack must warn and recommend Dockerfile WITHOUT silently switching
        let legacy = analyze_local_repo(
            &root,
            &PlanRequest {
                build_mode: Some("buildpack".into()),
                host_port: Some(8082),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(legacy.legacy_conflict);
        assert_eq!(legacy.recommended_mode.as_deref(), Some("dockerfile"));
        assert_eq!(legacy.resolved_mode, "needs_selection");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sub_index_html_never_misclassified_as_static() {
        let root = make_temp_repo("subindex");
        fs::create_dir_all(root.join("web")).unwrap();
        fs::write(root.join("web/index.html"), "<h1>hi</h1>").unwrap();
        let plan = analyze_local_repo(&root, &PlanRequest::default()).unwrap();
        assert_eq!(plan.resolved_mode, "needs_selection");
        assert_eq!(plan.project_kind, "unknown");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_path_traversal_and_external_health_url() {
        assert!(validate_relative_repo_path("../etc/passwd", "df").is_err());
        assert!(validate_relative_repo_path("/abs/Dockerfile", "df").is_err());
        assert!(validate_health_path("https://evil.example/health").is_err());
        assert!(validate_health_path("/api/../secret").is_err());
        assert_eq!(validate_health_path("/api/health").unwrap(), "/api/health");
        assert!(status_matches_expectation(200, "2xx"));
        assert!(!status_matches_expectation(302, "2xx"));
        assert!(!status_matches_expectation(404, "2xx"));
        assert!(!status_matches_expectation(503, "2xx"));
        assert!(status_matches_expectation(204, "200,204"));
        assert!(validate_expected_status("500").is_err());
        assert!(validate_expected_status("503").is_err());
        assert!(validate_expected_status("500-599").is_err());
        assert!(validate_expected_status("000").is_err());
        assert!(!status_matches_expectation(500, "500"));
        assert!(!status_matches_expectation(0, "000"));
    }

    #[test]
    fn generated_dockerfiles_have_no_sleep_no_env_leak_and_preserve_cargo_lock() {
        let node_df = build_safe_generated_dockerfile(
            ProjectKind::Node,
            PackageManager::Pnpm,
            8080,
            "",
            "",
            true,
            None,
            false,
        )
        .unwrap();
        assert!(node_df.contains("pnpm install --frozen-lockfile"));
        assert!(!node_df.contains("sleep"));

        let rust_classic = build_safe_generated_dockerfile(
            ProjectKind::Rust,
            PackageManager::Cargo,
            8080,
            "",
            "",
            false,
            Some("my-app"),
            false,
        )
        .unwrap();
        assert!(rust_classic.contains("--locked"));
        assert!(!rust_classic.contains("rm -f Cargo.lock"));
        assert!(!rust_classic.contains("--mount=type=cache"));

        let rust_bk = build_safe_generated_dockerfile(
            ProjectKind::Rust,
            PackageManager::Cargo,
            8080,
            "",
            "",
            false,
            Some("my-app"),
            true,
        )
        .unwrap();
        assert!(rust_bk.contains("--mount=type=cache"));

        assert!(build_safe_generated_dockerfile(
            ProjectKind::Unknown,
            PackageManager::None,
            8080,
            "",
            "",
            false,
            None,
            false,
        )
        .is_err());
    }
}

#[cfg(test)]
mod docker_port_tests {
    use super::*;
    #[test]
    fn only_unambiguous_runtime_tcp_ports_are_hints() {
        let hints = extract_dockerfile_hints("FROM base\nEXPOSE 3000\nFROM node\nENV DB_PORT=5432\nEXPOSE 8080/tcp 53/udp\nHEALTHCHECK CMD curl http://localhost:8080/api/health");
        assert_eq!(hints.expose_port, Some(8080));
        assert_eq!(hints.port_env, None);
        assert_eq!(hints.health_path.as_deref(), Some("/api/health"));
        assert_eq!(extract_dockerfile_hints("EXPOSE 80 443").expose_port, None);
        assert_eq!(extract_dockerfile_hints("EXPOSE 8080/udp").expose_port, None);
        assert_eq!(extract_dockerfile_hints("ENV PORT=8181").port_env, Some(8181));
    }
}
