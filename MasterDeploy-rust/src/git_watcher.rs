use sqlx::SqlitePool;
use crate::utils::{add_activity_log_pro, mask_git_credentials};
use crate::deploy::{trigger_deployment_with_queue, DeployTriggerError};

pub fn should_skip_autodeploy_status(status: &str) -> bool {
    matches!(status, "deploying" | "building" | "queued")
}

pub async fn run_autodeploy_trigger(
    db: &SqlitePool,
    executor: &std::sync::Arc<dyn crate::executor::CommandExecutor>,
    deploy_queue: &std::sync::Arc<crate::deploy_queue::DeployQueueManager>,
    app: &crate::models::Application,
    new_ref: &str,
) -> Result<crate::models::Deployment, DeployTriggerError> {
    match trigger_deployment_with_queue(
        db.clone(),
        executor.clone(),
        deploy_queue.clone(),
        app.id.clone(),
        false,
    )
    .await
    {
        Ok(dep) => {
            let _ = sqlx::query("UPDATE applications SET last_commit_hash = ? WHERE id = ?")
                .bind(new_ref)
                .bind(&app.id)
                .execute(db)
                .await;
            Ok(dep)
        }
        Err(DeployTriggerError::QueueFull(q)) => {
            add_activity_log_pro(
                db,
                &format!(
                    "[Auto-Deploy Təxirə Salındı] '{}' üçün yeni versiya ({}) növbə dolu olduğu üçün gözlədilir: {}",
                    app.name, new_ref, q.message()
                ),
                "warning",
                Some("Auto-Deploy"),
                Some("system"),
                Some(&app.id),
                None,
            )
            .await;
            Err(DeployTriggerError::QueueFull(q))
        }
        Err(e) => {
            eprintln!("[AUTO-DEPLOY ERROR] Failed to trigger deployment for {}: {}", app.name, e);
            add_activity_log_pro(
                db,
                &format!(
                    "[Auto-Deploy Xətası] '{}' layihəsinin avtomatik yenilənməsi başlaya bilmədi: {}",
                    app.name, e
                ),
                "error",
                Some("Auto-Deploy"),
                Some("system"),
                Some(&app.id),
                None,
            )
            .await;
            Err(e)
        }
    }
}

pub async fn git_polling_loop(
    db: SqlitePool,
    executor: std::sync::Arc<dyn crate::executor::CommandExecutor>,
    deploy_queue: std::sync::Arc<crate::deploy_queue::DeployQueueManager>,
) {
    println!("[INFO] Git Auto-Deploy Polling Service is running... 🕵️");
    let mut _loop_tick: u64 = 0;
    loop {
        tokio::time::sleep(tokio::time::Duration::from_secs(30)).await;
        _loop_tick += 1;

        // 1. Köhnə deployment loqlarının tənzimlənə bilən həddə əsasən avtomatik təmizlənməsi
        let autoclean_enabled: String = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'bg_autoclean_enabled'")
            .fetch_optional(&db).await.unwrap_or_default().unwrap_or_else(|| "1".to_string());

        if autoclean_enabled == "1" || autoclean_enabled == "true" {
            let autoclean_days_str: String = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'bg_autoclean_days'")
                .fetch_optional(&db).await.unwrap_or_default().unwrap_or_else(|| "30".to_string());
            let days: i32 = autoclean_days_str.parse().unwrap_or(30);
            let query_str = format!("DELETE FROM deployments WHERE created_at < datetime('now', '-{} days')", days);
            let _ = sqlx::query(&query_str).execute(&db).await;

            // 1 ay saxlama qaydası: 30 gündən köhnə fəaliyyət loqlarını avtomatik təmizləyirik
            let act_query = format!("DELETE FROM activity_logs WHERE created_at < datetime('now', '-{} days')", days);
            let _ = sqlx::query(&act_query).execute(&db).await;
        }


        // 2. Qlobal Auto-Deploy Yoxlanışı: Əgər qlobal olaraq söndürülübsə, resurs sərf etmədən ötürürük
        let autodeploy_global_enabled: String = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'bg_autodeploy_enabled'")
            .fetch_optional(&db).await.unwrap_or_default().unwrap_or_else(|| "1".to_string());

        if autodeploy_global_enabled != "1" && autodeploy_global_enabled != "true" {
            continue;
        }

        let apps = match crate::applications::fetch_applications_where(&db, "WHERE auto_deploy_enabled = 1").await {

            Ok(list) => list,
            Err(e) => {
                eprintln!("[ERROR] Polling loop DB error: {}", e);
                continue;
            }
        };

        for app in apps {
            if should_skip_autodeploy_status(&app.status) {
                continue;
            }

            let interval_mins = app.auto_deploy_interval.unwrap_or(15).max(1);
            let should_check: bool = match sqlx::query_as::<_, (i32,)>(
                "SELECT CASE WHEN last_auto_deploy_check IS NULL OR (julianday('now') - julianday(last_auto_deploy_check)) * 1440.0 >= ? THEN 1 ELSE 0 END FROM applications WHERE id = ?"
            )
            .bind(interval_mins)
            .bind(&app.id)
            .fetch_one(&db)
            .await {
                Ok((val,)) => val == 1,
                Err(_) => true,
            };

            if !should_check {
                continue;
            }

            let _ = sqlx::query("UPDATE applications SET last_auto_deploy_check = CURRENT_TIMESTAMP WHERE id = ?")
                .bind(&app.id)
                .execute(&db)
                .await;

            let timeout_secs = app.auto_deploy_timeout.unwrap_or(10).max(3).min(60) as u64;
            let deploy_type = app.deploy_type.clone().unwrap_or_else(|| "git".to_string());

            if deploy_type == "image" {
                let reg_image = match app.registry_image.clone() {
                    Some(img) if !img.is_empty() => img,
                    _ => continue,
                };

                if !reg_image.contains('/') {
                    continue;
                }

                let inspect_output = tokio::time::timeout(
                    tokio::time::Duration::from_secs(timeout_secs),
                    tokio::process::Command::new("docker")
                        .args(["manifest", "inspect", &reg_image])
                        .output()
                ).await;

                match inspect_output {
                    Ok(Ok(out)) if out.status.success() => {
                        let inspect_json = String::from_utf8_lossy(&out.stdout);
                        let mut remote_digest = String::new();
                        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&inspect_json) {
                            if let Some(digest) = parsed.pointer("/config/digest").and_then(|v| v.as_str()) {
                                remote_digest = digest.to_string();
                            } else if let Some(manifests) = parsed.pointer("/manifests").and_then(|v| v.as_array()) {
                                if let Some(first) = manifests.first() {
                                    if let Some(digest) = first.pointer("/digest").and_then(|v| v.as_str()) {
                                        remote_digest = digest.to_string();
                                    }
                                }
                            }
                        }

                        if !remote_digest.is_empty() {
                            match app.last_commit_hash {
                                None => {
                                    let _ = sqlx::query("UPDATE applications SET last_commit_hash = ? WHERE id = ?")
                                        .bind(&remote_digest)
                                        .bind(&app.id)
                                        .execute(&db)
                                        .await;
                                    add_activity_log_pro(&db, &format!("[Auto-Deploy] '{}' layihəsinin ilkin imic imzası qeyd edildi: {}", app.name, remote_digest), "info", Some("Auto-Deploy"), Some("system"), Some(&app.id), None).await;
                                }
                                Some(ref local_digest) if local_digest != &remote_digest => {
                                    println!("[AUTO-DEPLOY] Yeni registry image versiyası tapıldı ({} -> {}), layihə: {}", local_digest, remote_digest, app.name);
                                    add_activity_log_pro(&db, &format!("[Auto-Deploy] '{}' layihəsi üçün yeni registry imici tapıldı ({} -> {}). Avtomatik yenilənmə başladılır...", app.name, local_digest, remote_digest), "success", Some("Auto-Deploy"), Some("system"), Some(&app.id), None).await;
                                    let _ = run_autodeploy_trigger(&db, &executor, &deploy_queue, &app, &remote_digest).await;
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            } else {
                if app.repo_url.is_empty() || app.repo_url.starts_with("DOCKER_IMAGE:") {
                    continue;
                }

                let gh_token: Option<(String,)> = sqlx::query_as("SELECT value FROM settings WHERE key = 'github_token'")
                    .fetch_optional(&db)
                    .await
                    .unwrap_or_default();

                let token_str = gh_token.as_ref().map(|t| t.0.as_str());
                let final_repo_url = crate::utils::format_github_repo_url(&app.repo_url, token_str);

                let mut _git_key_guard: Option<crate::ssh::TempKeyGuard> = None;
                let mut cmd = tokio::process::Command::new("git");
                cmd.kill_on_drop(true);
                cmd.env("GIT_TERMINAL_PROMPT", "0");
                if final_repo_url.starts_with("git@") || final_repo_url.starts_with("ssh://") {
                    if let Some((guard, ssh_cmd)) = crate::ssh::prepare_git_ssh_env(&db, &app.server_id, "git_check").await {
                        cmd.env("GIT_SSH_COMMAND", ssh_cmd);
                        _git_key_guard = Some(guard);
                    }
                }
                cmd.args(["ls-remote", &final_repo_url, &app.branch])
                   .stdout(std::process::Stdio::piped())
                   .stderr(std::process::Stdio::piped());

                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("[AUTO-DEPLOY ERROR] Failed to spawn git command for {}: {}", app.name, e);
                        continue;
                    }
                };

                let mut stdout = child.stdout.take().unwrap();
                let mut stderr = child.stderr.take().unwrap();

                let wait_fut = async {
                    use tokio::io::AsyncReadExt;
                    let status = child.wait().await;
                    let mut out_buf = Vec::new();
                    let mut err_buf = Vec::new();
                    let _ = stdout.read_to_end(&mut out_buf).await;
                    let _ = stderr.read_to_end(&mut err_buf).await;
                    (status, out_buf, err_buf)
                };

                match tokio::time::timeout(tokio::time::Duration::from_secs(timeout_secs), wait_fut).await {
                    Ok((Ok(status), out_bytes, err_bytes)) => {
                        if status.success() {
                            let result_str = String::from_utf8_lossy(&out_bytes);
                            if let Some(remote_sha) = result_str.split_whitespace().next() {
                                let remote_sha = remote_sha.to_string();
                                match app.last_commit_hash {
                                    None => {
                                        let _ = sqlx::query("UPDATE applications SET last_commit_hash = ? WHERE id = ?")
                                            .bind(&remote_sha)
                                            .bind(&app.id)
                                            .execute(&db)
                                            .await;
                                        add_activity_log_pro(&db, &format!("[Auto-Deploy] '{}' layihəsinin ilkin Git commit imzası qeyd edildi: {}", app.name, remote_sha), "info", Some("Auto-Deploy"), Some("system"), Some(&app.id), None).await;
                                    }
                                    Some(ref local_sha) if local_sha != &remote_sha => {
                                        println!("[AUTO-DEPLOY] Yeni commit tapıldı ({} -> {}), layihə: {}", local_sha, remote_sha, app.name);
                                        add_activity_log_pro(&db, &format!("[Auto-Deploy] '{}' layihəsi üçün yeni commit tapıldı ({} -> {}). Avtomatik yenilənmə başladılır...", app.name, local_sha, remote_sha), "success", Some("Auto-Deploy"), Some("system"), Some(&app.id), None).await;
                                        let _ = run_autodeploy_trigger(&db, &executor, &deploy_queue, &app, &remote_sha).await;
                                    }
                                     _ => {
                                         if _loop_tick % 120 == 0 {
                                             add_activity_log_pro(&db, &format!("[Auto-Deploy] '{}' yoxlanıldı. Yenilik yoxdur.", app.name), "info", Some("Auto-Deploy"), Some("system"), Some(&app.id), None).await;
                                         }
                                     }
                                }
                            }
                        } else {
                            let raw_err = String::from_utf8_lossy(&err_bytes);
                            let err_str = mask_git_credentials(&raw_err);
                            eprintln!("[AUTO-DEPLOY ERROR] git ls-remote failed for {}: {}", app.name, err_str.trim());
                            add_activity_log_pro(&db, &format!("[Auto-Deploy Xətası] '{}' üçün git ls-remote uğursuz oldu: {}", app.name, err_str.trim()), "error", Some("Auto-Deploy"), Some("system"), Some(&app.id), None).await;
                        }
                    }
                    Ok((Err(e), _, _)) => {
                        let err_str = mask_git_credentials(&e.to_string());
                        eprintln!("[AUTO-DEPLOY ERROR] Failed to wait for git command for {}: {}", app.name, err_str);
                        add_activity_log_pro(&db, &format!("[Auto-Deploy Xətası] '{}' üçün Git yoxlanışı uğursuz oldu: {}", app.name, err_str), "error", Some("Auto-Deploy"), Some("system"), Some(&app.id), None).await;
                    }
                    Err(_) => {
                        crate::executor::terminate_process_tree(&mut child).await;
                        eprintln!("[AUTO-DEPLOY ERROR] git ls-remote timed out ({}s limit) for {}. Process forcefully killed.", timeout_secs, app.name);
                        add_activity_log_pro(&db, &format!("[Auto-Deploy Xətası] '{}' üçün Git sorğusu vaxt aşımına uğradı ({}s). Proses məcburi dayandırıldı.", app.name, timeout_secs), "error", Some("Auto-Deploy"), Some("system"), Some(&app.id), None).await;
                    }
                }
            }
        }
    }
}
