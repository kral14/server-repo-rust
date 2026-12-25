use masterdeploy_rust::executor::{CommandExecutor, RealCommandExecutor};
use masterdeploy_rust::models::Server;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
struct RunProductionMetric {
    iteration: usize,
    duration_ms: u128,
    total_lines: usize,
    actual_db_writes_count: usize,
    sql_select_reads_count: usize,
    sql_select_p50_latency_ms: f64,
    sql_select_p95_latency_ms: f64,
    lock_errors_count: usize,
    log_completeness_verified: bool,
    sampled_markers_verified: bool,
}

#[derive(serde::Serialize, serde::Deserialize, Debug)]
struct ProductionBenchmarkReport {
    benchmark_type: String,
    mode: String,
    is_baseline_emulation: bool,
    journal_mode: String,
    has_indexes: bool,
    runs: Vec<RunProductionMetric>,
    avg_duration_ms: f64,
    min_duration_ms: u128,
    max_duration_ms: u128,
    avg_sql_select_p50_ms: f64,
    avg_sql_select_p95_ms: f64,
    total_lock_errors: usize,
    all_runs_complete: bool,
}

fn calculate_percentile(mut latencies: Vec<f64>, percentile: f64) -> f64 {
    if latencies.is_empty() {
        return 0.0;
    }
    latencies.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((latencies.len() as f64) * percentile / 100.0).round() as usize;
    let clamped = idx.min(latencies.len() - 1);
    latencies[clamped]
}

async fn run_production_stream_workload(
    mode: &str,
    pool: &SqlitePool,
    fake_ssh_bin: &str,
    iteration: usize,
    num_lines: usize,
) -> RunProductionMetric {
    let dep_id = format!("prod-dep-{}-{}", mode, Uuid::new_v4());
    let app_id = format!("prod-app-{}-{}", mode, Uuid::new_v4());

    sqlx::query("INSERT INTO deployments (id, application_id, status, logs, created_at) VALUES (?, ?, 'building', '', CURRENT_TIMESTAMP)")
        .bind(&dep_id)
        .bind(&app_id)
        .execute(pool)
        .await
        .unwrap();

    // Dəqiq DB yazma sayğacı üçün başlanğıc sayını qeyd edirik
    let initial_writes: i64 = sqlx::query_scalar("SELECT count FROM write_counter WHERE id = 1")
        .fetch_one(pool)
        .await
        .unwrap_or(0);

    let server = Server {
        id: "srv-bench".to_string(),
        name: "bench-srv".to_string(),
        ip: "127.0.0.1".to_string(),
        ssh_user: "root".to_string(),
        ssh_key: String::new(),
        ssh_key_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    let temp_key = std::env::temp_dir().join(format!("bench_key_{}.pem", Uuid::new_v4()));
    fs::write(&temp_key, "BENCHMARK_SSH_KEY").unwrap();

    let logs = Arc::new(tokio::sync::Mutex::new(String::new()));
    let is_streaming = Arc::new(AtomicBool::new(true));
    let sql_select_latencies = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let lock_errors = Arc::new(AtomicUsize::new(0));

    // Parallel fon SELECT oxuyucuları (İstifadəçi interfeysi / polling sorğularını simulyasiya edir)
    let mut reader_handles = Vec::new();
    for _ in 0..3 {
        let pool_c = pool.clone();
        let dep_id_c = dep_id.clone();
        let is_streaming_c = is_streaming.clone();
        let sql_select_latencies_c = sql_select_latencies.clone();
        let lock_errors_c = lock_errors.clone();

        let handle = tokio::spawn(async move {
            while is_streaming_c.load(Ordering::Relaxed) {
                let start_read = Instant::now();
                match sqlx::query_scalar::<_, String>("SELECT logs FROM deployments WHERE id = ?")
                    .bind(&dep_id_c)
                    .fetch_optional(&pool_c)
                    .await 
                {
                    Ok(_) => {
                        let lat = start_read.elapsed().as_secs_f64() * 1000.0;
                        sql_select_latencies_c.lock().await.push(lat);
                    }
                    Err(e) => {
                        let err_str = e.to_string();
                        if err_str.contains("busy") || err_str.contains("locked") || err_str.contains("timed out") {
                            lock_errors_c.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        });
        reader_handles.push(handle);
    }

    let start = Instant::now();

    if mode == "optimized" {
        // Real istehsalat icraçısı: batching (həcm + zaman), WAL və snapshot lock relizi
        let executor = RealCommandExecutor::with_ssh_binary(fake_ssh_bin.to_string());
        let cmd = format!("command_stream_{}", num_lines);
        let res = executor.run_ssh_stream(
            &server,
            &temp_key.to_string_lossy(),
            &cmd,
            logs.clone(),
            &dep_id,
            Some(pool.clone()),
        ).await;
        assert!(res.is_ok(), "Optimized streaming failed: {:?}", res);
    } else {
        // Baseline emulyasiyası: hər gələn sətirdə unbatched birbaşa UPDATE
        let mut unflushed_logs = String::new();
        for i in 1..=num_lines {
            unflushed_logs.push_str(&format!("[PROD STREAM LINE {:05}] Build log entry\n", i));
            sqlx::query("UPDATE deployments SET logs = ? WHERE id = ?")
                .bind(&unflushed_logs)
                .bind(&dep_id)
                .execute(pool)
                .await
                .unwrap();
        }
    }

    let duration_ms = start.elapsed().as_millis();

    is_streaming.store(false, Ordering::Relaxed);
    for h in reader_handles {
        let _ = h.await;
    }
    let _ = fs::remove_file(&temp_key);

    // Faktiki DB yazma sayını hesablayırıq (formul deyil, trigger tərəfindən sayılmış real rəqəm)
    let final_writes: i64 = sqlx::query_scalar("SELECT count FROM write_counter WHERE id = 1")
        .fetch_one(pool)
        .await
        .unwrap_or(0);
    let actual_db_writes_count = (final_writes - initial_writes) as usize;

    let final_db_logs: String = sqlx::query_scalar("SELECT logs FROM deployments WHERE id = ?")
        .bind(&dep_id)
        .fetch_one(pool)
        .await
        .unwrap();

    let lines_count = final_db_logs.lines().count();
    let log_completeness = lines_count >= num_lines;

    // Aralıq markerlərin yoxlanışı: 1, 2500, 5000, 7500, 10000
    let m1 = final_db_logs.contains("[PROD STREAM LINE 1]") || final_db_logs.contains("[PROD STREAM LINE 00001]");
    let m2500 = final_db_logs.contains("[PROD STREAM LINE 2500]") || final_db_logs.contains("[PROD STREAM LINE 02500]");
    let m5000 = final_db_logs.contains("[PROD STREAM LINE 5000]") || final_db_logs.contains("[PROD STREAM LINE 05000]");
    let m7500 = final_db_logs.contains("[PROD STREAM LINE 7500]") || final_db_logs.contains("[PROD STREAM LINE 07500]");
    let m10000 = final_db_logs.contains(&format!("[PROD STREAM LINE {}]", num_lines)) || final_db_logs.contains("[PROD STREAM LINE 10000]");
    let sampled_markers_verified = m1 && m2500 && m5000 && m7500 && m10000;

    let latencies = sql_select_latencies.lock().await.clone();
    let sql_select_reads_count = latencies.len();
    let p50 = calculate_percentile(latencies.clone(), 50.0);
    let p95 = calculate_percentile(latencies, 95.0);

    RunProductionMetric {
        iteration,
        duration_ms,
        total_lines: num_lines,
        actual_db_writes_count,
        sql_select_reads_count,
        sql_select_p50_latency_ms: p50,
        sql_select_p95_latency_ms: p95,
        lock_errors_count: lock_errors.load(Ordering::Relaxed),
        log_completeness_verified: log_completeness,
        sampled_markers_verified,
    }
}

#[tokio::main]
async fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "optimized".to_string());
    let is_baseline = mode != "optimized";
    println!("=== MasterDeploy Paket 2 İstehsalat Streaming Benchmark ({}) ===", mode);
    if is_baseline {
        println!("[QEYD] Baseline rejimi emulyasiyadır (hər sətir üçün unbatched UPDATE icra edilir).");
    }

    let test_db_path = format!("proofs/stream_bench_{}.db", mode);
    if Path::new(&test_db_path).exists() {
        let _ = fs::remove_file(&test_db_path);
    }
    fs::create_dir_all("proofs").unwrap();

    // Create fake ssh script capable of streaming 10,000 lines (cross-platform)
    let temp_dir = std::env::temp_dir();
    #[cfg(windows)]
    let fake_ssh_path = {
        let p = temp_dir.join(format!("fake_ssh_stream_bench_{}.bat", Uuid::new_v4()));
        let script_content = r#"@echo off
setlocal
set CMD=
:loop
if "%~1"=="" goto after_loop
if "%~1"=="-i" (
    shift
    shift
    goto loop
)
set CMD=%~1
shift
goto loop
:after_loop

if "%CMD%"=="command_stream_10000" (
    for /L %%i in (1,1,10000) do (
        echo [PROD STREAM LINE %%i] Build log entry stdout
    )
    exit /b 0
)
exit /b 1
"#;
        fs::write(&p, script_content).unwrap();
        p
    };
    #[cfg(not(windows))]
    let fake_ssh_path = {
        use std::os::unix::fs::PermissionsExt;
        let p = temp_dir.join(format!("fake_ssh_stream_bench_{}.sh", Uuid::new_v4()));
        let script_content = r#"#!/bin/sh
CMD=""
while [ "$#" -gt 0 ]; do
    if [ "$1" = "-i" ]; then
        shift 2
    else
        CMD="$1"
        shift
    fi
done
if [ "$CMD" = "command_stream_10000" ]; then
    for i in $(seq 1 10000); do
        echo "[PROD STREAM LINE $i] Build log entry stdout"
    done
    exit 0
fi
exit 1
"#;
        fs::write(&p, script_content).unwrap();
        let mut perms = fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&p, perms).unwrap();
        p
    };

    let journal_mode = if mode == "optimized" {
        SqliteJournalMode::Wal
    } else {
        SqliteJournalMode::Delete
    };

    let connect_options = SqliteConnectOptions::new()
        .filename(&test_db_path)
        .create_if_missing(true)
        .journal_mode(journal_mode)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(30));

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(connect_options)
        .await
        .expect("Failed to connect to benchmark db");

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS deployments (
            id TEXT PRIMARY KEY,
            application_id TEXT NOT NULL,
            status TEXT NOT NULL,
            logs TEXT,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            finished_at DATETIME
        )"
    ).execute(&pool).await.unwrap();

    // Dəqiq DB yazma sayını izləmək üçün trigger və sayğac cədvəli
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS write_counter (
            id INTEGER PRIMARY KEY,
            count INTEGER NOT NULL
        )"
    ).execute(&pool).await.unwrap();

    sqlx::query("INSERT OR REPLACE INTO write_counter (id, count) VALUES (1, 0)").execute(&pool).await.unwrap();

    sqlx::query(
        "CREATE TRIGGER IF NOT EXISTS trg_count_deployments_updates 
         AFTER UPDATE ON deployments
         BEGIN
             UPDATE write_counter SET count = count + 1 WHERE id = 1;
         END;"
    ).execute(&pool).await.unwrap();

    let has_indexes = mode == "optimized";
    if has_indexes {
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_deployments_app_status ON deployments (application_id, status)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_deployments_app_created ON deployments (application_id, created_at DESC)")
            .execute(&pool)
            .await
            .unwrap();
    }

    let num_lines = 10000;
    let mut runs = Vec::new();

    println!("[INFO] 5 təkrarlı sınaq başladılır (Workload: 10,000 sətir stdout + 3 paralel SELECT oxucu)...");

    for it in 1..=5 {
        println!("  -> Təkrar {}/5 icra edilir...", it);
        let metric = run_production_stream_workload(
            &mode,
            &pool,
            fake_ssh_path.to_str().unwrap(),
            it,
            num_lines,
        ).await;
        println!(
            "     Nəticə: {} ms | Real DB Yazma: {} | SQL SELECT Oxu: {} | SELECT p50: {:.2} ms, p95: {:.2} ms | Lock Xətası: {} | Loq Tamlığı: {} (Markerlər: {})",
            metric.duration_ms,
            metric.actual_db_writes_count,
            metric.sql_select_reads_count,
            metric.sql_select_p50_latency_ms,
            metric.sql_select_p95_latency_ms,
            metric.lock_errors_count,
            metric.log_completeness_verified,
            metric.sampled_markers_verified
        );
        runs.push(metric);
    }

    let _ = fs::remove_file(&fake_ssh_path);

    let durations: Vec<u128> = runs.iter().map(|r| r.duration_ms).collect();
    let min_dur = *durations.iter().min().unwrap();
    let max_dur = *durations.iter().max().unwrap();
    let avg_dur = durations.iter().sum::<u128>() as f64 / durations.len() as f64;
    let avg_p50 = runs.iter().map(|r| r.sql_select_p50_latency_ms).sum::<f64>() as f64 / runs.len() as f64;
    let avg_p95 = runs.iter().map(|r| r.sql_select_p95_latency_ms).sum::<f64>() as f64 / runs.len() as f64;
    let total_lock_err: usize = runs.iter().map(|r| r.lock_errors_count).sum();
    let all_complete = runs.iter().all(|r| r.log_completeness_verified && r.sampled_markers_verified);

    let report = ProductionBenchmarkReport {
        benchmark_type: if is_baseline {
            "Emulyasiya edilmiş unbatched baseline (10,000 birbaşa SQL UPDATE + Paralel Oxu)".to_string()
        } else {
            "İstehsalat Real Streaming Yolu (10,000 sətir batching + Snapshot mutex + WAL)".to_string()
        },
        mode: mode.clone(),
        is_baseline_emulation: is_baseline,
        journal_mode: format!("{:?}", journal_mode),
        has_indexes,
        runs,
        avg_duration_ms: avg_dur,
        min_duration_ms: min_dur,
        max_duration_ms: max_dur,
        avg_sql_select_p50_ms: avg_p50,
        avg_sql_select_p95_ms: avg_p95,
        total_lock_errors: total_lock_err,
        all_runs_complete: all_complete,
    };

    let json_path = format!("proofs/batch2_production_{}.json", mode);
    let json_content = serde_json::to_string_pretty(&report).unwrap();
    fs::write(&json_path, &json_content).unwrap();

    println!("\n=== {} İSTEHSALAT BENCHMARK NƏTİCƏLƏRİ ===", mode.to_uppercase());
    println!("Orta Müddət: {:.2} ms (Min: {} ms, Max: {} ms)", avg_dur, min_dur, max_dur);
    println!("SQL SELECT Sorğu Gecikməsi (Orta): p50 = {:.2} ms, p95 = {:.2} ms", avg_p50, avg_p95);
    println!("Ümumi Lock Xətaları: {}", total_lock_err);
    println!("Loq Tamlığı və Markerlər: {}", if all_complete { "100% Təsdiqləndi" } else { "XƏTA" });
    println!("Hesabat saxlandı: {}", json_path);
}
