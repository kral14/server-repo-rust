use sqlx::SqlitePool;
use uuid::Uuid;

pub async fn add_activity_log_pro(
    db: &SqlitePool,
    message: &str,
    log_type: &str,
    module: Option<&str>,
    operator_name: Option<&str>,
    target_id: Option<&str>,
    ip_address: Option<&str>,
) {
    let id = Uuid::new_v4().to_string();
    let _ = sqlx::query(
        "INSERT INTO activity_logs (id, message, log_type, module, operator_name, target_id, ip_address) \
         VALUES (?, ?, ?, ?, ?, ?, ?)"
    )
    .bind(&id)
    .bind(message)
    .bind(log_type)
    .bind(module)
    .bind(operator_name)
    .bind(target_id)
    .bind(ip_address)
    .execute(db)
    .await;
}

pub fn format_github_repo_url(repo_url: &str, token: Option<&str>) -> String {
    let clean_url = if let Some(idx) = repo_url.find("@github.com/") {
        format!("https://github.com/{}", &repo_url[idx + "@github.com/".len()..])
    } else {
        repo_url.to_string()
    };

    if let Some(tok) = token {
        let tok = tok.trim();
        if !tok.is_empty() && clean_url.starts_with("https://github.com/") {
            return clean_url.replace("https://github.com/", &format!("https://x-access-token:{}@github.com/", tok));
        }
    }

    clean_url
}

pub fn validate_docker_name(name: &str) -> Result<(), &'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Tətbiq adı boş ola bilməz.");
    }
    if name.len() > 63 {
        return Err("Tətbiq adı 63 simvoldan uzun ola bilməz.");
    }
    let first = name.chars().next().unwrap();
    if !first.is_ascii_alphanumeric() {
        return Err("Tətbiq adı yalnız hərf və ya rəqəmlə başlamalıdır.");
    }
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() && c != '_' && c != '.' && c != '-' {
            return Err("Tətbiq adı yalnız hərf, rəqəm, '_', '.' və '-' simvollarından ibarət ola bilər.");
        }
    }
    Ok(())
}

pub fn validate_version_tag(version: &str) -> Result<(), &'static str> {
    let v = version.trim();
    if v.is_empty() {
        return Err("Versiya boş ola bilməz.");
    }
    if v.len() > 64 {
        return Err("Versiya 64 simvoldan uzun ola bilməz.");
    }
    let first = v.chars().next().unwrap();
    if !first.is_ascii_alphanumeric() {
        return Err("Versiya yalnız hərf və ya rəqəmlə başlamalıdır.");
    }
    for c in v.chars() {
        if !c.is_ascii_alphanumeric() && c != '.' && c != '-' && c != '_' {
            return Err("Versiya yalnız hərf, rəqəm, '.', '-' və '_' simvollarından ibarət ola bilər.");
        }
    }
    Ok(())
}

pub fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn mask_github_token(token: &str) -> String {
    let t = token.trim();
    if t.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = t.chars().collect();
    if chars.len() <= 8 {
        return "******".to_string();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{}****{}", prefix, suffix)
}

pub fn mask_secrets(text: &str, secrets: &[&str]) -> String {
    let mut masked = mask_git_credentials(text);
    for secret in secrets {
        let s = secret.trim();
        if s.len() >= 4 && masked.contains(s) {
            masked = masked.replace(s, "******");
        }
    }
    masked
}

pub fn mask_git_credentials(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut remaining = text;

    while let Some(start_idx) = remaining.find("://") {
        result.push_str(&remaining[..start_idx + 3]);
        let after_scheme = &remaining[start_idx + 3..];
        if let Some(at_idx) = after_scheme.find('@') {
            let authority = &after_scheme[..at_idx];
            if !authority.contains(' ') && !authority.contains('\n') && !authority.contains('\r') && !authority.contains('/') {
                if let Some(colon_idx) = authority.find(':') {
                    let user = &authority[..colon_idx];
                    result.push_str(user);
                    result.push_str(":******@");
                } else {
                    result.push_str("******@");
                }
                remaining = &after_scheme[at_idx + 1..];
                continue;
            }
        }
        if let Some(first_char) = after_scheme.chars().next() {
            result.push(first_char);
            remaining = &after_scheme[first_char.len_utf8()..];
        } else {
            break;
        }
    }
    result.push_str(remaining);

    mask_known_tokens(&result)
}

fn mask_known_tokens(text: &str) -> String {
    let prefixes = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"];
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let mut matched = false;
        for prefix in &prefixes {
            if text[i..].starts_with(prefix) {
                out.push_str("******");
                i += prefix.len();
                while i < text.len() {
                    let c = text[i..].chars().next().unwrap();
                    if c.is_ascii_alphanumeric() || c == '_' {
                        i += c.len_utf8();
                    } else {
                        break;
                    }
                }
                matched = true;
                break;
            }
        }
        if !matched {
            let c = text[i..].chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

/// Chunk sərhədi boyunca bölünə bilən sirləri (`window_text` lookbehind + chunk + lookahead kontekstində)
/// aşkarlayır və yalnız `[chunk_rel_start..chunk_rel_end]` aralığı üçün maskalanmış mətn qaytarır.
pub fn mask_chunk_with_context(
    window_text: &str,
    chunk_rel_start: usize,
    chunk_rel_end: usize,
    secrets: &[&str],
) -> String {
    if chunk_rel_start >= chunk_rel_end || chunk_rel_end > window_text.len() {
        return String::new();
    }

    let mut spans: Vec<(usize, usize, &'static str)> = Vec::new();

    // 1. Git / HTTP URL credentials: scheme://user:pass@host -> :******@
    let mut cursor_url = 0;
    while let Some(rel) = window_text[cursor_url..].find("://") {
        let scheme_end = cursor_url + rel + 3;
        let after_scheme = &window_text[scheme_end..];
        if let Some(at_idx) = after_scheme.find('@') {
            let authority = &after_scheme[..at_idx];
            if !authority.is_empty()
                && !authority.contains(' ')
                && !authority.contains('\n')
                && !authority.contains('\r')
                && !authority.contains('/')
            {
                if let Some(colon_idx) = authority.find(':') {
                    spans.push((scheme_end + colon_idx, scheme_end + at_idx + 1, ":******@"));
                } else {
                    spans.push((scheme_end, scheme_end + at_idx + 1, "******@"));
                }
                cursor_url = scheme_end + at_idx + 1;
                continue;
            }
        }
        if let Some(c) = after_scheme.chars().next() {
            cursor_url = scheme_end + c.len_utf8();
        } else {
            break;
        }
    }

    // 2. Tanınan token prefiksləri
    let prefixes = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"];
    let mut i = 0;
    while i < window_text.len() {
        let mut matched = false;
        for prefix in &prefixes {
            if window_text[i..].starts_with(prefix) {
                let mut end = i + prefix.len();
                while end < window_text.len() {
                    let c = window_text[end..].chars().next().unwrap();
                    if c.is_ascii_alphanumeric() || c == '_' {
                        end += c.len_utf8();
                    } else {
                        break;
                    }
                }
                spans.push((i, end, "******"));
                i = end;
                matched = true;
                break;
            }
        }
        if !matched {
            let c = window_text[i..].chars().next().unwrap();
            i += c.len_utf8();
        }
    }

    // 3. Açıq konfiqurasiya edilmiş sirr sətirləri
    for secret in secrets {
        let s = secret.trim();
        if s.len() >= 4 {
            for (idx, _) in window_text.match_indices(s) {
                spans.push((idx, idx + s.len(), "******"));
            }
        }
    }

    if spans.is_empty() {
        return window_text[chunk_rel_start..chunk_rel_end].to_string();
    }

    spans.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    let mut merged: Vec<(usize, usize, &'static str)> = Vec::with_capacity(spans.len());
    for (s, e, rep) in spans {
        if let Some(last) = merged.last_mut() {
            if s < last.1 {
                if e > last.1 {
                    last.1 = e;
                    last.2 = "******";
                }
                continue;
            }
        }
        merged.push((s, e, rep));
    }

    let mut out = String::with_capacity(chunk_rel_end - chunk_rel_start);
    let mut cursor = chunk_rel_start;
    for (s, e, rep) in merged {
        if e <= chunk_rel_start {
            continue;
        }
        if s >= chunk_rel_end {
            break;
        }
        if s > cursor {
            out.push_str(&window_text[cursor..s]);
        }
        if s >= chunk_rel_start {
            out.push_str(rep);
        }
        cursor = e.min(chunk_rel_end);
        if cursor >= chunk_rel_end {
            break;
        }
    }
    if cursor < chunk_rel_end {
        out.push_str(&window_text[cursor..chunk_rel_end]);
    }
    out
}

fn has_control_or_shell_meta(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(
                c,
                ';' | '|' | '&' | '$' | '`' | '\'' | '"' | '<' | '>' | '(' | ')' | '\\' | '{' | '}' | '*' | '?' | '!'
            )
    })
}

pub fn validate_git_branch(branch: &str) -> Result<(), &'static str> {
    let b = branch.trim();
    if b.is_empty() {
        return Err("Git branch adı boş ola bilməz.");
    }
    if b.len() > 128 {
        return Err("Git branch adı 128 simvoldan uzun ola bilməz.");
    }
    if b.starts_with('-') || b.starts_with('.') || b.starts_with('/') || b.ends_with('/') || b.ends_with(".lock") {
        return Err("Etibarsız Git branch başlanğıcı və ya sonluğu.");
    }
    if b.contains("..") || b.contains("//") || b.contains("@{") {
        return Err("Git branch adında qadağan edilmiş ardıcıllıq ('..', '//', '@{') var.");
    }
    if !b.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')) {
        return Err("Git branch adında etibarsız simvol var (yalnız hərf, rəqəm, '.', '_', '-', '/' icazəlidir).");
    }
    Ok(())
}

pub fn validate_git_repo_url(repo_url: &str) -> Result<(), &'static str> {
    let u = repo_url.trim();
    if u.is_empty() {
        return Err("Git repository URL boş ola bilməz.");
    }
    if u.len() > 512 {
        return Err("Git repository URL 512 simvoldan uzun ola bilməz.");
    }
    if u.starts_with('-') {
        return Err("Git repository URL '-' ilə başlaya bilməz.");
    }
    if has_control_or_shell_meta(u) {
        return Err("Git repository URL-də boşluq, kontrol və ya təhlükəli shell simvolu var.");
    }
    if u.contains("..") || u.contains("::") {
        return Err("Git repository URL-də təhlükəli protokol və ya yol keçidi var.");
    }
    if u.contains("://") {
        let valid_scheme = u.starts_with("https://")
            || u.starts_with("http://")
            || u.starts_with("ssh://")
            || u.starts_with("git://");
        if !valid_scheme {
            return Err("Git repository URL yalnız https://, http://, ssh:// və ya git:// sxemlərini dəstəkləyir.");
        }
        return Ok(());
    }
    if u.contains('@') && u.contains(':') {
        return Ok(());
    }
    if !u.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')) {
        return Err("Git repository URL-də etibarsız simvol var.");
    }
    Ok(())
}

pub fn validate_dockerfile_path(path: &str) -> Result<(), &'static str> {
    let p = path.trim();
    if p.is_empty() {
        return Ok(());
    }
    if p.len() > 255 {
        return Err("Dockerfile yolu 255 simvoldan uzun ola bilməz.");
    }
    if p.starts_with('-') || p.starts_with('/') {
        return Err("Dockerfile yolu nisbi olmalı və '-' və ya '/' ilə başlamamalıdır.");
    }
    if has_control_or_shell_meta(p) {
        return Err("Dockerfile yolunda təhlükəli simvol və ya boşluq var.");
    }
    if p.split('/').any(|seg| seg == "..") || p.contains("..") {
        return Err("Dockerfile yolunda '..' keçidi qadağandır.");
    }
    if !p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')) {
        return Err("Dockerfile yolunda yalnız təhlükəsiz yol simvolları icazəlidir.");
    }
    Ok(())
}

pub fn validate_docker_target(target: &str) -> Result<(), &'static str> {
    let t = target.trim();
    if t.is_empty() {
        return Ok(());
    }
    if t.len() > 64 {
        return Err("Docker build target 64 simvoldan uzun ola bilməz.");
    }
    let first = t.chars().next().unwrap();
    if !first.is_ascii_alphanumeric() {
        return Err("Docker build target yalnız hərf və ya rəqəmlə başlamalıdır.");
    }
    if !t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
        return Err("Docker build target yalnız hərf, rəqəm, '.', '_' və '-' simvollarından ibarət ola bilər.");
    }
    Ok(())
}

pub fn validate_work_dir(work_dir: &str) -> Result<(), &'static str> {
    let w = work_dir.trim();
    if w.is_empty() {
        return Ok(());
    }
    if w.len() > 255 {
        return Err("Work dir 255 simvoldan uzun ola bilməz.");
    }
    if w.starts_with('-') || has_control_or_shell_meta(w) || w.contains("..") {
        return Err("Work dir dəyərində təhlükəli simvol və ya '..' keçidi var.");
    }
    if !w.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')) {
        return Err("Work dir yalnız hərf, rəqəm, '.', '_', '-' və '/' simvollarından ibarət ola bilər.");
    }
    Ok(())
}

pub fn validate_registry_image(image: &str) -> Result<(), &'static str> {
    let img = image.trim();
    if img.is_empty() {
        return Err("Registry imic adı boş ola bilməz.");
    }
    if img.len() > 255 {
        return Err("Registry imic adı 255 simvoldan uzun ola bilməz.");
    }
    if img.starts_with('-') || img.contains("..") || has_control_or_shell_meta(img) {
        return Err("Registry imic adında etibarsız başlanğıc və ya təhlükəli simvol var.");
    }
    if !img.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':' | '@')) {
        return Err("Registry imic adında icazəsiz simvol var.");
    }
    Ok(())
}

pub fn validate_memory_limit(mem: &str) -> Result<(), &'static str> {
    let m = mem.trim();
    if m.is_empty() {
        return Ok(());
    }
    if m.len() > 16 {
        return Err("Memory limit 16 simvoldan uzun ola bilməz.");
    }
    let bytes = m.as_bytes();
    let last = *bytes.last().unwrap() as char;
    let num_part = if matches!(last, 'b' | 'B' | 'k' | 'K' | 'm' | 'M' | 'g' | 'G') {
        &m[..m.len() - 1]
    } else {
        m
    };
    if num_part.is_empty() || !num_part.chars().all(|c| c.is_ascii_digit()) {
        return Err("Memory limit formatı etibarsızdır (məs: 512m, 1g).");
    }
    Ok(())
}

pub fn validate_cpu_limit_f64(cpu: f64) -> Result<(), &'static str> {
    if !cpu.is_finite() || cpu <= 0.0 || cpu > 1024.0 {
        return Err("CPU limit 0-dan böyük və 1024-dən kiçik sonlu rəqəm olmalıdır.");
    }
    Ok(())
}

pub fn validate_env_vars(env_vars: &str) -> Result<(), String> {
    if env_vars.contains('\0') || env_vars.contains('\r') {
        return Err("Mühit dəyişənlərində qadağan edilmiş kontrol simvolu (\\0 və ya \\r) var.".to_string());
    }
    for (idx, line) in env_vars.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let eq_idx = trimmed
            .find('=')
            .ok_or_else(|| format!("Mühit dəyişəni sətir {} '=' simvolu olmadan yazıla bilməz.", idx + 1))?;
        let key = trimmed[..eq_idx].trim();
        let val = &trimmed[eq_idx + 1..];
        if key.is_empty() {
            return Err(format!("Mühit dəyişəni açarı sətir {}-də boşdur.", idx + 1));
        }
        let first = key.chars().next().unwrap();
        if !first.is_ascii_alphabetic() && first != '_' {
            return Err(format!("Etibarsız mühit dəyişəni açarı '{}': hərf və ya '_' ilə başlamalıdır.", key));
        }
        if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!("Etibarsız mühit dəyişəni açarı '{}': yalnız [A-Za-z0-9_] icazəlidir.", key));
        }
        if val.contains("__MD_DOCKERFILE__") {
            return Err("Mühit dəyişəni dəyərində qorunan marker ('__MD_DOCKERFILE__') istifadə edilə bilməz.".to_string());
        }
    }
    Ok(())
}

pub fn validate_single_line_command(cmd: &str, field_name: &str) -> Result<(), String> {
    if cmd.chars().any(|c| c == '\n' || c == '\r' || c == '\0' || (c.is_control() && c != '\t')) {
        return Err(format!("{} sahəsində yeni sətir və ya kontrol simvolları qadağandır.", field_name));
    }
    if cmd.contains("__MD_DOCKERFILE__") {
        return Err(format!("{} sahəsində qorunan heredoc markeri qadağandır.", field_name));
    }
    Ok(())
}

pub fn validate_application_fields(
    name: &str,
    repo_url: &str,
    branch: &str,
    deploy_type: Option<&str>,
    registry_image: Option<&str>,
    dockerfile_path: Option<&str>,
    target: Option<&str>,
    work_dir: Option<&str>,
    build_command: Option<&str>,
    run_command: Option<&str>,
    entrypoint: Option<&str>,
    command: Option<&str>,
    memory_limit: Option<&str>,
    cpu_limit: Option<f64>,
    env_vars: Option<&str>,
) -> Result<(), String> {
    validate_docker_name(name).map_err(|e| e.to_string())?;

    let is_image = deploy_type.unwrap_or("git") == "image";
    if !is_image || !repo_url.trim().is_empty() {
        validate_git_repo_url(repo_url).map_err(|e| e.to_string())?;
    }
    if !branch.trim().is_empty() {
        validate_git_branch(branch).map_err(|e| e.to_string())?;
    }
    if let Some(reg) = registry_image {
        if !reg.trim().is_empty() || is_image {
            validate_registry_image(reg).map_err(|e| e.to_string())?;
        }
    }
    if let Some(df) = dockerfile_path {
        validate_dockerfile_path(df).map_err(|e| e.to_string())?;
    }
    if let Some(t) = target {
        validate_docker_target(t).map_err(|e| e.to_string())?;
    }
    if let Some(wd) = work_dir {
        validate_work_dir(wd).map_err(|e| e.to_string())?;
    }
    if let Some(bc) = build_command {
        validate_single_line_command(bc, "build_command")?;
    }
    if let Some(rc) = run_command {
        validate_single_line_command(rc, "run_command")?;
    }
    if let Some(ep) = entrypoint {
        validate_single_line_command(ep, "entrypoint")?;
    }
    if let Some(cmd) = command {
        validate_single_line_command(cmd, "command")?;
    }
    if let Some(mem) = memory_limit {
        validate_memory_limit(mem).map_err(|e| e.to_string())?;
    }
    if let Some(cpu) = cpu_limit {
        validate_cpu_limit_f64(cpu).map_err(|e| e.to_string())?;
    }
    if let Some(env) = env_vars {
        validate_env_vars(env)?;
    }
    Ok(())
}

pub fn validate_pg_identifier(ident: &str) -> Result<(), &'static str> {
    let s = ident.trim();
    if s.is_empty() || s.len() > 63 {
        return Err("PostgreSQL identifikatoru 1-63 simvol arasında olmalıdır.");
    }
    let first = s.chars().next().unwrap();
    if !first.is_ascii_alphabetic() && first != '_' {
        return Err("PostgreSQL identifikatoru hərf və ya '_' ilə başlamalıdır.");
    }
    if !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("PostgreSQL identifikatorunda yalnız [A-Za-z0-9_] icazəlidir.");
    }
    Ok(())
}

pub fn mask_postgres_connection_string(conn_str: &str) -> String {
    if let Some(scheme_end) = conn_str.find("://") {
        let rest = &conn_str[scheme_end + 3..];
        if let Some(at_pos) = rest.find('@') {
            let userinfo = &rest[..at_pos];
            let host_part = &rest[at_pos..];
            if let Some(colon_pos) = userinfo.find(':') {
                let user = &userinfo[..colon_pos];
                return format!("{}://{}:********{}", &conn_str[..scheme_end], user, host_part);
            }
        }
    }
    conn_str.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn test_add_activity_log() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .expect("Failed to create in-memory db");

        sqlx::query(
            "CREATE TABLE activity_logs (
                id TEXT PRIMARY KEY,
                message TEXT NOT NULL,
                log_type TEXT NOT NULL,
                module TEXT,
                operator_name TEXT,
                target_id TEXT,
                ip_address TEXT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP
            )"
        )
        .execute(&pool)
        .await
        .expect("Failed to create table");

        add_activity_log_pro(
            &pool,
            "Sistem testi uğurla keçdi",
            "info",
            Some("System"),
            Some("test_runner"),
            None,
            Some("127.0.0.1"),
        )
        .await;

        let row: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM activity_logs")
            .fetch_one(&pool)
            .await
            .expect("Fetch failed");

        assert_eq!(row.0, 1);
    }
}
