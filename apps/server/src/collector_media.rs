use crate::{ApiError, AppState, authorize_enterprise_upload, decode_hex, is_valid_content_hash};
use crate::{enterprise_crypto, secrets};
use archive_transfer::media_reuse::{Availability, EncryptedManifest, MAX_ITEMS, Manifest, SCHEMA};
use axum::{Json, extract::State, http::HeaderMap};
use std::{collections::BTreeSet, path::Path, time::Duration};
use zeroize::Zeroizing;

/// Only enabled, authenticated devices can check supplied content hashes. The
/// encrypted request contains no filenames, messages or source paths.
pub(crate) async fn availability(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<EncryptedManifest>,
) -> Result<Json<Availability>, ApiError> {
    let owner =
        authorize_enterprise_upload(&headers, &state.token_sha256, &state.enterprise_config)?
            .ok_or_else(ApiError::unauthorized)?;
    if request.schema != SCHEMA {
        return Err(ApiError::invalid_query());
    }
    let protected_key = {
        let config = state
            .enterprise_config
            .lock()
            .map_err(|_| ApiError::store())?;
        config
            .collectors
            .iter()
            .find(|record| {
                record.collector_id == owner && record.enabled && record.revoked_at.is_none()
            })
            .map(|record| config.encryption_key(&record.key_id))
            .ok_or_else(ApiError::unauthorized)?
            .ok_or_else(ApiError::store)?
            .protected
            .to_owned()
    };
    // Use the existing import admission limit so checks cannot run unbounded
    // alongside archive writes; a busy server can safely fall back to full uploads.
    let permit = crate::service::acquire_import_slot(&state, Duration::from_secs(2)).await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let decode = |value: &str| decode_hex(value).map_err(|_| ApiError::invalid_query());
        let key = Zeroizing::new(
            secrets::unprotect(&decode(&protected_key)?).map_err(|_| ApiError::store())?,
        );
        let plaintext = Zeroizing::new(
            enterprise_crypto::decrypt(
                &key,
                &decode(&request.wrapped_dek_hex)?,
                &decode(&request.nonce_hex)?,
                &decode(&request.ciphertext_hex)?,
                &decode(&request.authentication_tag_hex)?,
            )
            .map_err(|_| ApiError::invalid_query())?,
        );
        let manifest: Manifest =
            serde_json::from_slice(&plaintext).map_err(|_| ApiError::invalid_query())?;
        check_manifest(&state.data_root, manifest).map(Json)
    })
    .await
    .map_err(|_| ApiError::store())?
}

fn check_manifest(root: &Path, manifest: Manifest) -> Result<Availability, ApiError> {
    let mut hashes = BTreeSet::new();
    if manifest.schema != SCHEMA
        || manifest.request_id.is_nil()
        || manifest.items.is_empty()
        || manifest.items.len() > MAX_ITEMS
        || manifest.items.iter().any(|item| {
            !is_valid_content_hash(&item.content_hash)
                || item
                    .content_hash
                    .bytes()
                    .any(|byte| byte.is_ascii_uppercase())
                || !hashes.insert(&item.content_hash)
        })
    {
        return Err(ApiError::invalid_query());
    }
    // Bound disk work per request, even when the supplied hashes are valid.
    let mut budget = 512 * 1024 * 1024_u64;
    let mut present = Vec::new();
    for (index, item) in manifest.items.iter().enumerate() {
        let path = root.join("media").join(&item.content_hash);
        if item.size_bytes > budget
            || !std::fs::metadata(&path)
                .is_ok_and(|info| info.is_file() && info.len() == item.size_bytes)
        {
            continue;
        }
        budget -= item.size_bytes;
        if crate::service::verify_persisted_media(&path, &item.content_hash, item.size_bytes)
            .is_ok()
        {
            present.push(index);
        }
    }
    Ok(Availability {
        schema: SCHEMA.into(),
        request_id: manifest.request_id,
        present,
    })
}
