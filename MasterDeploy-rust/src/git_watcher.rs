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
    let mut loop_tick: u64 = 0;
    loop {
        tokio::time::sleep(tokio::time::Duration::from_secs(30)).await;
        loop_tick = loop_tick.wrapping_add(1);

        // Bütün arxa-plan ayarlarını 1 tək SQL sorğusu ilə oxuyuruq (N+1 qarşısı alınır)
        let cfg_rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT key, value FROM settings WHERE key IN ('bg_autoclean_enabled', 'bg_autoclean_days', 'bg_autodeploy_enabled', 'github_token')"
        )
        .fetch_all(&db)
        .await
        .unwrap_or_default();
        let cfg_get = |k: &str| -> Option<&str> {
            cfg_rows.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str())
        };

        // 1. Köhnə loqların təmizlənməsi: hər 30 san (gündə 2880 dəfə) deyil, saatda 1 dəfə
        if loop_tick == 1 || loop_tick % 120 == 0 {
            let autoclean_enabled = cfg_get("bg_autoclean_enabled").unwrap_or("1");
            if autoclean_enabled == "1" || autoclean_enabled == "true" {
                let days: i32 = cfg_get("bg_autoclean_days")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(30)
                    .clamp(1, 3650);
                let query_str = format!("DELETE FROM deployments WHERE created_at < datetime('now', '-{} days')", days);
                let _ = sqlx::query(&query_str).execute(&db).await;

                let act_query = format!("DELETE FROM activity_logs WHERE created_at < datetime('now', '-{} days')", days);
                let _ = sqlx::query(&act_query).execute(&db).await;
            }
        }

        // 2. Qlobal Auto-Deploy Yoxlanışı: söndürülübsə sıfır əlavə SQL/proses
        let autodeploy_global_enabled = cfg_get("bg_autodeploy_enabled").unwrap_or("1");
        if autodeploy_global_enabled != "1" && autodeploy_global_enabled != "true" {
            continue;
        }

        // Yalnız vaxtı çatmış tətbiqləri 1 tək SQL sorğusu ilə seçirik (100 app-da 200+ sorğu -> 1 sorğu!)
        let apps = match crate::applications::fetch_applications_where(
            &db,
            "WHERE auto_deploy_enabled = 1 AND status NOT IN ('deploying','building','queued') \
             AND (last_auto_deploy_check IS NULL OR (julianday('now') - julianday(last_auto_deploy_check)) * 1440.0 >= MAX(COALESCE(auto_deploy_interval, 15), 1))"
        ).await {
            Ok(list) => list,
            Err(e) => {
                eprintln!("[ERROR] Polling loop DB error: {}", e);
                continue;
            }
        };

        if apps.is_empty() {
            continue;
        }


        for app in apps {
            if should_skip_autodeploy_status(&app.status) {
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

                let selected = crate::github::for_app(&db, &app.id).await;
                let token_str = selected.as_deref();
                let final_repo_url = crate::utils::format_github_repo_url(&app.repo_url, token_str);

                let mut _git_key_guard: Option<crate::ssh::TempKeyGuard> = None;
                let mut cmd = tokio::process::Command::new("git");
                cmd.kill_on_drop(true);
                cmd.env("GIT_TERMINAL_PROMPT", "0");
                cmd.env("GCM_INTERACTIVE", "never");
                cmd.env("GIT_ASKPASS", "");
                cmd.env("SSH_ASKPASS", "");
                cmd.env("SSH_ASKPASS_REQUIRE", "never");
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
                                         if loop_tick % 120 == 0 {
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
