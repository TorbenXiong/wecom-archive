use crate::{
    ApiError, AppState, MAX_CLIENT_EXPORT_BYTES, OpenDirectoryResponse, OpenMediaQuery,
    acquire_import_slot, authorize, is_valid_content_hash, persist_local_media_file,
    receive_supplement_file, require_super_admin, sha256_file,
};
use archive_domain::{
    LifecycleState, ManualMediaSupplementV1, MediaIntegrity, MediaRefV1, MessageType, MessageV1,
    valid_media_file_name,
};
use archive_store::ArchiveStore;
use axum::Json;
use axum::body::Body;
use axum::extract::Path as AxumPath;
use axum::extract::Query;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::Response;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;

pub(crate) async fn get_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(content_hash): AxumPath<String>,
) -> Result<Response, ApiError> {
    authorize(&headers, &state.token_sha256)?;
    require_super_admin(&state)?;
    if !is_valid_content_hash(&content_hash) {
        return Err(ApiError::invalid_query());
    }
    let media_path = state.data_root.join("media").join(&content_hash);
    let file = tokio::fs::File::open(&media_path)
        .await
        .map_err(|_| ApiError::not_found())?;
    let size = file.metadata().await.map_err(|_| ApiError::store())?.len();
    let archive_path = Arc::clone(&state.archive_path);
    let mime = tokio::task::spawn_blocking(move || {
        ArchiveStore::open_read_only(&archive_path)
            .and_then(|store| store.media_mime(&content_hash))
            .map_err(|_| ApiError::store())
    })
    .await
    .map_err(|_| ApiError::store())??
    .unwrap_or_else(|| "application/octet-stream".into());
    let stream = futures_util::stream::try_unfold(file, |mut file| async move {
        let mut bytes = vec![0; 64 * 1024];
        let read = file.read(&mut bytes).await?;
        if read == 0 {
            return Ok::<_, std::io::Error>(None);
        }
        bytes.truncate(read);
        Ok(Some((bytes, file)))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, size)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "private, no-store")
        .body(Body::from_stream(stream))
        .map_err(|_| ApiError::store())
}

#[derive(Debug, Deserialize)]
pub(crate) struct MediaSupplementQuery {
    name: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct MediaSupplementResponse {
    media: MediaRefV1,
    revision: u64,
}

pub(crate) async fn supplement_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((message_id, ordinal)): AxumPath<(String, usize)>,
    Query(query): Query<MediaSupplementQuery>,
    body: Body,
) -> Result<Json<MediaSupplementResponse>, ApiError> {
    authorize(&headers, &state.token_sha256)?;
    require_super_admin(&state)?;
    if !valid_media_file_name(&query.name) {
        return Err(ApiError::invalid_supplement_name());
    }
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|size| size > MAX_CLIENT_EXPORT_BYTES)
    {
        return Err(ApiError::supplement_receive_error(ApiError::too_large()));
    }
    let permit = acquire_import_slot(&state, Duration::from_secs(60)).await?;
    let archive_path = Arc::clone(&state.archive_path);
    let target_id = message_id.clone();
    tokio::task::spawn_blocking(move || {
        let store = ArchiveStore::open_read_only(&archive_path).map_err(ApiError::from_store)?;
        let message = store
            .get_message(&target_id)
            .map_err(ApiError::from_store)?
            .ok_or_else(ApiError::media_supplement_unavailable)?;
        supplement_target(&message, ordinal)?;
        Ok::<_, ApiError>(())
    })
    .await
    .map_err(|_| ApiError::store())??;

    let file = receive_supplement_file(&state.data_root, body)
        .await
        .map_err(ApiError::supplement_receive_error)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        authorize(&headers, &state.token_sha256)?;
        require_super_admin(&state)?;
        let mut store = ArchiveStore::open(&state.archive_path).map_err(ApiError::from_store)?;
        let message = store
            .get_message(&message_id)
            .map_err(ApiError::from_store)?
            .ok_or_else(ApiError::media_supplement_unavailable)?;
        let target = supplement_target(&message, ordinal)?;
        let size = std::fs::metadata(&file.0)
            .map_err(|_| ApiError::store())?
            .len();
        let mime = if message.message_type == MessageType::Image {
            image_mime(&file.0, size)
                .map_err(|_| ApiError::store())?
                .ok_or_else(ApiError::invalid_supplement_image)?
        } else {
            "application/octet-stream"
        };
        let hash = sha256_file(&file.0).map_err(|_| ApiError::store())?;
        if target
            .content_hash
            .as_ref()
            .is_some_and(|existing| existing != &hash)
        {
            return Err(ApiError::media_supplement_conflict());
        }
        let md5 = source_md5(&message, &file.0);
        persist_local_media_file(&state.data_root, &file.0, &hash, size)?;
        let media = MediaRefV1 {
            original_name: target.original_name.clone(),
            content_hash: Some(hash.clone()),
            mime_type: Some(mime.into()),
            size_bytes: Some(size),
            source_locator: format!("sha256:{hash}"),
            integrity: MediaIntegrity::Verified,
            missing_reason: None,
            manual_supplement: Some(ManualMediaSupplementV1 {
                uploaded_at: Utc::now(),
                file_name: query.name,
                source_verified: false,
            }),
        };
        let message = store
            .supplement_media(&message_id, ordinal, media, md5.as_deref())
            .map_err(ApiError::from_store)?;
        let revision = store.summary().map_err(ApiError::from_store)?.revision;
        state.advance_archive_revision(revision);
        let media = message
            .media
            .into_iter()
            .nth(ordinal)
            .ok_or_else(ApiError::store)?;
        Ok(Json(MediaSupplementResponse { media, revision }))
    })
    .await
    .map_err(|_| ApiError::store())?
}

fn supplement_target(message: &MessageV1, ordinal: usize) -> Result<&MediaRefV1, ApiError> {
    if message.lifecycle != LifecycleState::Active
        || !matches!(message.message_type, MessageType::Image | MessageType::File)
    {
        return Err(ApiError::media_supplement_unavailable());
    }
    let media = message
        .media
        .get(ordinal)
        .ok_or_else(ApiError::media_supplement_unavailable)?;
    if (media.integrity == MediaIntegrity::Missing && media.content_hash.is_none())
        || (media.integrity == MediaIntegrity::Verified
            && media.content_hash.is_some()
            && media.manual_supplement.is_some())
    {
        return Ok(media);
    }
    Err(ApiError::media_supplement_conflict())
}

#[cfg(windows)]
fn source_md5(message: &MessageV1, path: &Path) -> Option<String> {
    let is_md5 = |value: &serde_json::Value| {
        value.as_str().is_some_and(|text| {
            text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    };
    if message.media.len() != 1
        || !(message.raw_payload.get("media_md5").is_some_and(is_md5)
            || message
                .raw_payload
                .get("media_lookup_hints")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|hints| hints.iter().any(is_md5)))
    {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    source_windows::voice::media_md5(&mut file).ok()
}

#[cfg(not(windows))]
fn source_md5(_: &MessageV1, _: &Path) -> Option<String> {
    None
}

fn image_mime(path: &Path, size: u64) -> std::io::Result<Option<&'static str>> {
    let mut file = std::fs::File::open(path)?;
    let mut header = [0_u8; 32];
    let used = size.min(header.len() as u64) as usize;
    file.read_exact(&mut header[..used])?;
    let mime = if size >= 57
        && header.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")
        && header[16..20] != [0; 4]
        && header[20..24] != [0; 4]
        && file_ends_with(&mut file, b"\0\0\0\0IEND\xaeB`\x82")?
    {
        Some("image/png")
    } else if size >= 16
        && header.starts_with(&[0xff, 0xd8, 0xff])
        && file_ends_with(&mut file, &[0xff, 0xd9])?
    {
        Some("image/jpeg")
    } else if size >= 14
        && (header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a"))
        && header[6..8] != [0; 2]
        && header[8..10] != [0; 2]
        && file_ends_with(&mut file, &[0x3b])?
    {
        Some("image/gif")
    } else if size >= 20
        && header.starts_with(b"RIFF")
        && &header[8..12] == b"WEBP"
        && matches!(&header[12..16], b"VP8 " | b"VP8L" | b"VP8X")
        && u64::from(u32::from_le_bytes(header[4..8].try_into().unwrap())) + 8 == size
    {
        let chunk_size = u64::from(u32::from_le_bytes(header[16..20].try_into().unwrap()));
        (chunk_size > 0 && 20 + chunk_size + chunk_size % 2 <= size).then_some("image/webp")
    } else if size >= 26 && header.starts_with(b"BM") {
        let declared = u64::from(u32::from_le_bytes(header[2..6].try_into().unwrap()));
        let pixels = u64::from(u32::from_le_bytes(header[10..14].try_into().unwrap()));
        let dib_size = u64::from(u32::from_le_bytes(header[14..18].try_into().unwrap()));
        (declared == size && dib_size >= 12 && pixels >= 14 + dib_size && pixels < size)
            .then_some("image/bmp")
    } else {
        None
    };
    Ok(mime)
}

fn file_ends_with(file: &mut std::fs::File, suffix: &[u8]) -> std::io::Result<bool> {
    let mut tail = [0_u8; 12];
    let tail = &mut tail[..suffix.len()];
    file.seek(SeekFrom::End(-(tail.len() as i64)))?;
    file.read_exact(tail)?;
    Ok(tail == suffix)
}

pub(crate) async fn open_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(content_hash): AxumPath<String>,
    Query(query): Query<OpenMediaQuery>,
) -> Result<Json<OpenDirectoryResponse>, ApiError> {
    authorize(&headers, &state.token_sha256)?;
    require_super_admin(&state)?;
    if !is_valid_content_hash(&content_hash) {
        return Err(ApiError::invalid_query());
    }
    let data_root = Arc::clone(&state.data_root);
    let opened_path = tokio::task::spawn_blocking(move || {
        prepare_media_copy(&data_root, &content_hash, &query.name)
    })
    .await
    .map_err(|_| ApiError::store())??;
    open_file_with_default_application(&opened_path)?;
    Ok(Json(OpenDirectoryResponse { opened: true }))
}

pub(crate) fn prepare_media_copy(
    data_root: &Path,
    content_hash: &str,
    name: &str,
) -> Result<PathBuf, ApiError> {
    if !is_valid_content_hash(content_hash) || !valid_media_file_name(name) {
        return Err(ApiError::invalid_query());
    }
    let source = data_root.join("media").join(content_hash);
    if !source.is_file() {
        return Err(ApiError::not_found());
    }
    let extension = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 10
                && value
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric())
        })
        .map(str::to_ascii_lowercase);
    let Some(_) = extension else {
        return Err(ApiError::invalid_query());
    };
    let opened_root = data_root.join("opened-media");
    std::fs::create_dir_all(&opened_root).map_err(|_| ApiError::store())?;
    let run_root = opened_root.join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&run_root).map_err(|_| ApiError::store())?;
    let partial = run_root.join("content.partial");
    let opened_path = run_root.join(name);
    let result = (|| {
        // A hard link would let external editors modify the archived original.
        std::fs::copy(&source, &partial).map_err(|_| ApiError::store())?;
        if sha256_file(&partial).map_err(|_| ApiError::store())?
            != content_hash.to_ascii_lowercase()
        {
            return Err(ApiError::media_open_failed(
                "附件校验失败，请重新采集附件内容。",
            ));
        }
        std::fs::rename(&partial, &opened_path).map_err(|_| ApiError::store())?;
        Ok(opened_path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
        let _ = std::fs::remove_dir(&run_root);
    }
    result
}

#[cfg(windows)]
pub(crate) fn open_file_with_default_application(path: &Path) -> Result<(), ApiError> {
    source_windows::desktop::open_file(path).map_err(|_| {
        ApiError::media_open_failed("Windows 无法打开此附件。请先保存附件，再选择合适的应用打开。")
    })
}

#[cfg(not(windows))]
pub(crate) fn open_file_with_default_application(_: &Path) -> Result<(), ApiError> {
    Err(ApiError::invalid_query())
}
