use axum::{extract::State, http::StatusCode, Json};
use serde::Serialize;
use std::{io, path::{Path, PathBuf}, time::UNIX_EPOCH};
use uuid::Uuid;

use crate::{db, AppState};

static BACKUP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const MAX_BACKUPS: usize = 10;

#[derive(Serialize)]
pub(crate) struct Backup {
    name: String,
    size_bytes: u64,
    created_at: u64,
}

fn directory() -> PathBuf {
    db::database_path().with_extension("db.backups")
}

async fn read_history(directory: &Path) -> io::Result<Vec<Backup>> {
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut backups = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.strip_suffix(".sqlite").is_some_and(|id| Uuid::parse_str(id).is_ok())
            || !entry.file_type().await?.is_file()
        {
            continue;
        }
        let metadata = entry.metadata().await?;
        let created_at = metadata.modified()?.duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?.as_secs();
        backups.push(Backup { name, size_bytes: metadata.len(), created_at });
    }
    backups.sort_unstable_by(|left, right| right.created_at.cmp(&left.created_at));
    Ok(backups)
}

fn storage_error(error: impl std::fmt::Display) -> StatusCode {
    eprintln!("[ERROR] Backup storage: {error}");
    StatusCode::INTERNAL_SERVER_ERROR
}

pub(crate) async fn list() -> Result<Json<Vec<Backup>>, StatusCode> {
    read_history(&directory()).await.map(Json).map_err(storage_error)
}

pub(crate) async fn create(
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<Vec<Backup>>), StatusCode> {
    let _guard = BACKUP_LOCK.try_lock().map_err(|_| StatusCode::CONFLICT)?;
    let directory = directory();
    if read_history(&directory).await.map_err(storage_error)?.len() >= MAX_BACKUPS {
        return Err(StatusCode::INSUFFICIENT_STORAGE);
    }

    let builder = tokio::fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    match builder.create(&directory).await {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(storage_error(error)),
    }
    let destination = directory.join(format!("{}.sqlite", Uuid::new_v4()));
    let destination = destination.to_str().ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    db::backup_database(&state.db, destination).await.map_err(storage_error)?;
    Ok((StatusCode::CREATED, list().await?))
}
