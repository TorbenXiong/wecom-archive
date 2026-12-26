use crate::{ApiError, AppState, authorize, encode_hex, require_super_admin};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, header},
    response::Response,
};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek};
use tokio::io::AsyncReadExt;

pub(crate) async fn export(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    authorize(&headers, &state.token_sha256)?;
    require_super_admin(&state)?;
    let receipt = state
        .task_history
        .get(&id)?
        .filter(|r| r.status == "completed" && r.kind == "export")
        .and_then(|r| r.output)
        .ok_or_else(ApiError::not_found)?;
    download(
        state.data_root.join("exports"),
        receipt.file_name,
        receipt.sha256,
    )
    .await
}

pub(crate) async fn collector(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    authorize(&headers, &state.token_sha256)?;
    let (name, hash) = {
        let config = state
            .enterprise_config
            .lock()
            .map_err(|_| ApiError::store())?;
        let device = config
            .collectors
            .iter()
            .find(|c| c.collector_id == id && c.enabled && c.revoked_at.is_none())
            .ok_or_else(ApiError::not_found)?;
        (
            device.file_name.clone(),
            device
                .executable_sha256
                .clone()
                .ok_or_else(ApiError::not_found)?,
        )
    };
    download(state.data_root.join("collectors"), name, hash).await
}

async fn download(
    root: std::path::PathBuf,
    name: String,
    hash: String,
) -> Result<Response, ApiError> {
    if name.is_empty()
        || name.starts_with('.')
        || name.ends_with(".partial")
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
    {
        return Err(ApiError::not_found());
    }
    let path = root.join(&name);
    let (file, size) = tokio::task::spawn_blocking(move || {
        if !std::fs::symlink_metadata(root).is_ok_and(|m| m.is_dir())
            || !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
        {
            return Err(ApiError::not_found());
        }
        let mut file = std::fs::File::open(path).map_err(|_| ApiError::not_found())?;
        let mut digest = Sha256::new();
        let mut buf = [0; 65536];
        let mut size = 0;
        loop {
            let count = file.read(&mut buf).map_err(|_| ApiError::store())?;
            if count == 0 {
                break;
            }
            digest.update(&buf[..count]);
            size += count;
        }
        if encode_hex(&digest.finalize()) != hash {
            return Err(ApiError::store());
        }
        file.rewind().map_err(|_| ApiError::store())?;
        Ok((tokio::fs::File::from_std(file), size))
    })
    .await
    .map_err(|_| ApiError::store())??;
    let stream = futures_util::stream::try_unfold(file, |mut file| async move {
        let mut bytes = vec![0; 65536];
        let count = file.read(&mut bytes).await?;
        bytes.truncate(count);
        Ok::<_, std::io::Error>((count > 0).then_some((bytes, file)))
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::CONTENT_DISPOSITION, "attachment")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_LENGTH, size)
        .body(Body::from_stream(stream))
        .map_err(|_| ApiError::store())
}
