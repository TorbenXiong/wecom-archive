use crate::collector_config::EnterpriseCollectorConfig;
use crate::state::{AppState, CommandError, internal_error};
use archive_domain::ClientExportV1;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use zeroize::Zeroizing;

pub(super) fn message_fingerprints(export: &ClientExportV1) -> BTreeMap<String, String> {
    export
        .batches
        .iter()
        .flat_map(|batch| &batch.messages)
        .filter_map(|message| {
            let mut stable = message.clone();
            stable.collection_batch_id = uuid::Uuid::nil();
            serde_json::to_vec(&stable).ok().map(|bytes| {
                (
                    message.stable_message_id.clone(),
                    hex::encode(Sha256::digest(bytes)),
                )
            })
        })
        .collect()
}

pub(super) fn has_upload_changes(state: &AppState, export: &ClientExportV1) -> bool {
    if state
        .schedule_status
        .lock()
        .map_or(true, |status| status.last_success_at.is_none())
    {
        return true;
    }
    let current = message_fingerprints(export);
    state.uploaded_messages.lock().map_or(true, |uploaded| {
        current
            .iter()
            .any(|(id, fingerprint)| uploaded.get(id) != Some(fingerprint))
    })
}

pub(super) fn record_upload_success(state: &AppState, export: &ClientExportV1) {
    let current = message_fingerprints(export);
    if let (Ok(mut uploaded), Ok(mut status)) =
        (state.uploaded_messages.lock(), state.schedule_status.lock())
    {
        uploaded.extend(current);
        status.uploaded_count = uploaded.len() as u64;
    }
}

pub(super) fn post_enterprise_package(
    state: &AppState,
    endpoint: &str,
    token: &[u8],
    package: &[u8],
) -> Result<String, CommandError> {
    crate::collector_upload::upload(state, endpoint, token, package)
}

pub(super) fn create_enterprise_package(
    export: &ClientExportV1,
    config: &EnterpriseCollectorConfig,
) -> Result<Vec<u8>, CommandError> {
    if config.data_redaction {
        encrypt_enterprise_export(&redact_sensitive_export(export.clone())?, config)
    } else {
        encrypt_enterprise_export(export, config)
    }
}

pub(super) fn create_online_enterprise_package(
    export: &ClientExportV1,
    config: &EnterpriseCollectorConfig,
) -> Result<Vec<u8>, CommandError> {
    if config.data_redaction {
        encrypt_online_export(&redact_sensitive_export(export.clone())?, config)
    } else {
        encrypt_online_export(export, config)
    }
}

/// Only the online upload path negotiates reuse. The original local export
/// (including all embedded file bytes) remains available for offline export.
pub(super) fn encrypt_online_export(
    export: &ClientExportV1,
    config: &EnterpriseCollectorConfig,
) -> Result<Vec<u8>, CommandError> {
    let present = available_media(export, config);
    if present.is_empty() {
        return encrypt_enterprise_export(export, config);
    }
    encrypt_enterprise_export(&reuse_export(export, &present)?, config)
}

fn availability_endpoint(endpoint: &str) -> Option<String> {
    let mut url = tauri::Url::parse(endpoint).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let base = url
        .path()
        .trim_end_matches('/')
        .strip_suffix("/api/v1/imports/enterprise")?;
    let path = format!("{base}/api/v1/collector-media/availability");
    url.set_path(&path);
    Some(url.to_string())
}

fn available_media(
    export: &ClientExportV1,
    config: &EnterpriseCollectorConfig,
) -> BTreeSet<String> {
    use archive_transfer::media_reuse::{EncryptedManifest, SCHEMA};
    if export.media_blobs.is_empty() || config.collector_id.is_empty() {
        return BTreeSet::new();
    }
    let Some(endpoint) = availability_endpoint(&config.upload_url) else {
        return BTreeSet::new();
    };
    let Ok(public_key) = hex::decode(&config.public_key_hex) else {
        return BTreeSet::new();
    };
    negotiate_available_media(export, |manifest| {
        let plaintext = Zeroizing::new(serde_json::to_vec(manifest).ok()?);
        let encrypted = source_windows::enterprise_crypto::encrypt(&public_key, &plaintext).ok()?;
        let body = serde_json::to_vec(&EncryptedManifest {
            schema: SCHEMA.into(),
            wrapped_dek_hex: hex::encode(encrypted.wrapped_dek),
            nonce_hex: hex::encode(encrypted.nonce),
            ciphertext_hex: hex::encode(encrypted.ciphertext),
            authentication_tag_hex: hex::encode(encrypted.tag),
        })
        .ok()?;
        let response = crate::collector_http::post_json(
            &endpoint,
            &config.upload_token,
            &body,
            "application/json",
            5,
            15,
        )
        .ok()?;
        if !response.is_success() {
            return None;
        }
        serde_json::from_slice(&response.body).ok()
    })
}

fn negotiate_available_media(
    export: &ClientExportV1,
    mut query: impl FnMut(
        &archive_transfer::media_reuse::Manifest,
    ) -> Option<archive_transfer::media_reuse::Availability>,
) -> BTreeSet<String> {
    use archive_transfer::media_reuse::{MAX_ITEMS, Manifest, MediaItem, SCHEMA};
    let mut present = BTreeSet::new();
    for chunk in export.media_blobs.chunks(MAX_ITEMS) {
        let request_id = uuid::Uuid::new_v4();
        let manifest = Manifest {
            schema: SCHEMA.into(),
            request_id,
            items: chunk
                .iter()
                .map(|blob| MediaItem {
                    content_hash: blob.content_hash.clone(),
                    size_bytes: blob.size_bytes,
                })
                .collect(),
        };
        // Older servers, malformed replies or a busy server keep the original
        // bytes; this read-only probe never advances upload/checkpoint state.
        let Some(availability) = query(&manifest) else {
            break;
        };
        if availability.schema != SCHEMA
            || availability.request_id != request_id
            || availability
                .present
                .iter()
                .any(|index| *index >= chunk.len())
        {
            break;
        }
        present.extend(
            availability
                .present
                .into_iter()
                .map(|index| chunk[index].content_hash.clone()),
        );
    }
    present
}

fn reuse_export(
    export: &ClientExportV1,
    present: &BTreeSet<String>,
) -> Result<ClientExportV1, CommandError> {
    let mut reduced = ClientExportV1 {
        schema_version: export.schema_version.clone(),
        export_id: export.export_id,
        generated_at: export.generated_at,
        client_version: export.client_version.clone(),
        media_transport: "embedded_hex_reuse_v1".into(),
        media_blobs: export
            .media_blobs
            .iter()
            .map(|blob| archive_domain::MediaBlobV1 {
                content_hash: blob.content_hash.clone(),
                original_name: blob.original_name.clone(),
                mime_type: blob.mime_type.clone(),
                size_bytes: blob.size_bytes,
                content_hex: if present.contains(&blob.content_hash) {
                    String::new()
                } else {
                    blob.content_hex.clone()
                },
            })
            .collect(),
        conversations: export.conversations.clone(),
        participants: export.participants.clone(),
        batches: export.batches.clone(),
        message_count: export.message_count,
        media_count: export.media_count,
        missing_media_count: export.missing_media_count,
        content_sha256: String::new(),
    };
    reduced.content_sha256 = archive_transfer::json_sha256(&(
        &reduced.conversations,
        &reduced.participants,
        &reduced.batches,
        &reduced.media_blobs,
    ))
    .map_err(|_| internal_error())?;
    Ok(reduced)
}

pub(super) fn encrypt_enterprise_export(
    export: &ClientExportV1,
    config: &EnterpriseCollectorConfig,
) -> Result<Vec<u8>, CommandError> {
    let public_key = hex::decode(&config.public_key_hex).map_err(|_| internal_error())?;
    let plaintext = Zeroizing::new(serde_json::to_vec(export).map_err(|_| internal_error())?);
    let encrypted =
        source_windows::enterprise_crypto::encrypt(&public_key, &plaintext).map_err(|_| {
            CommandError {
                code: "ENTERPRISE_ENCRYPTION_FAILED",
                message: "企业加密包生成失败；不会降级为明文导出。".into(),
                recoverable: true,
            }
        })?;
    // The envelope encoder hashes JSON incrementally. It does not need to keep
    // the plaintext while emitting the much larger hexadecimal ciphertext.
    drop(plaintext);
    archive_transfer::create_enterprise_package(
        export,
        &config.organization_id,
        &config.key_id,
        &encrypted.wrapped_dek,
        &encrypted.nonce,
        &encrypted.ciphertext,
        &encrypted.tag,
    )
    .map_err(|_| CommandError {
        code: "ENTERPRISE_ENCRYPTION_FAILED",
        message: "企业加密包生成失败；不会降级为明文导出。".into(),
        recoverable: true,
    })
}

pub(super) fn redact_sensitive_export(
    mut redacted: ClientExportV1,
) -> Result<ClientExportV1, CommandError> {
    for batch in &mut redacted.batches {
        archive_transfer::redact_sensitive_messages(&mut batch.messages);
        batch.content_sha256 =
            archive_transfer::json_sha256(&batch.messages).map_err(|_| internal_error())?;
    }
    let checksum_value = if redacted.media_transport != "metadata_only" {
        archive_transfer::json_sha256(&(
            &redacted.conversations,
            &redacted.participants,
            &redacted.batches,
            &redacted.media_blobs,
        ))
    } else {
        archive_transfer::json_sha256(&(
            &redacted.conversations,
            &redacted.participants,
            &redacted.batches,
        ))
    };
    redacted.content_sha256 = checksum_value.map_err(|_| internal_error())?;
    Ok(redacted)
}

#[cfg(test)]
pub(super) fn redact_sensitive_text(value: &str) -> String {
    archive_transfer::redact_sensitive_text(value)
}

#[cfg(test)]
pub(super) fn redact_sensitive_json(value: &mut serde_json::Value) {
    archive_transfer::redact_sensitive_json(value);
}

#[cfg(test)]
mod media_reuse_tests {
    use super::*;
    use archive_domain::MediaBlobV1;

    #[test]
    fn reuse_preserves_local_export_and_only_elides_confirmed_bytes() {
        let blob = |value: &[u8]| MediaBlobV1 {
            content_hash: hex::encode(Sha256::digest(value)),
            original_name: Some("synthetic.bin".into()),
            mime_type: None,
            size_bytes: value.len() as u64,
            content_hex: hex::encode(value),
        };
        let known = blob(b"already available");
        let new = blob(b"not available yet");
        let original = archive_transfer::create_export_with_media(
            "synthetic",
            vec![],
            vec![],
            vec![],
            vec![known.clone(), new.clone()],
        )
        .unwrap();
        let reduced =
            reuse_export(&original, &BTreeSet::from([known.content_hash.clone()])).unwrap();
        assert_eq!(reduced.export_id, original.export_id);
        assert_eq!(reduced.media_transport, "embedded_hex_reuse_v1");
        assert_eq!(original.media_transport, "embedded_hex_v1");
        assert_ne!(reduced.content_sha256, original.content_sha256);
        assert_eq!(
            reduced
                .media_blobs
                .iter()
                .find(|blob| blob.content_hash == known.content_hash)
                .unwrap()
                .content_hex,
            ""
        );
        assert_eq!(
            reduced
                .media_blobs
                .iter()
                .find(|blob| blob.content_hash == new.content_hash)
                .unwrap(),
            &new
        );
        assert!(original.media_blobs.contains(&known));
        reduced.validate().unwrap();
        use archive_transfer::media_reuse::{Availability, SCHEMA};
        // Unavailable/old servers or malformed responses cannot suppress bytes.
        assert!(negotiate_available_media(&original, |_| None).is_empty());
        assert!(
            negotiate_available_media(&original, |manifest| Some(Availability {
                schema: SCHEMA.into(),
                request_id: manifest.request_id,
                present: vec![manifest.items.len()],
            }))
            .is_empty()
        );
        assert!(
            negotiate_available_media(&original, |_| Some(Availability {
                schema: SCHEMA.into(),
                request_id: uuid::Uuid::nil(),
                present: vec![0],
            }))
            .is_empty()
        );
        assert_eq!(
            negotiate_available_media(&original, |manifest| Some(Availability {
                schema: SCHEMA.into(),
                request_id: manifest.request_id,
                present: manifest
                    .items
                    .iter()
                    .enumerate()
                    .filter_map(
                        |(index, item)| (item.content_hash == known.content_hash).then_some(index)
                    )
                    .collect(),
            })),
            BTreeSet::from([known.content_hash.clone()])
        );
        let mut invalid = reduced;
        invalid.media_transport = "embedded_hex_v1".into();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn negotiation_endpoint_stays_on_configured_product_origin() {
        assert_eq!(
            availability_endpoint("http://127.0.0.1:9812/prefix/api/v1/imports/enterprise")
                .as_deref(),
            Some("http://127.0.0.1:9812/prefix/api/v1/collector-media/availability")
        );
        assert!(availability_endpoint("http://127.0.0.1:9812/other").is_none());
        assert!(
            availability_endpoint("http://127.0.0.1:9812/api/v1/imports/enterprise?other=1")
                .is_none()
        );
    }
}
