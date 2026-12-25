use crate::sql::{enum_text, execute_cached};
use crate::{ArchiveStore, IngestSummary, StoreError};
use archive_domain::{LifecycleState, MediaIntegrity, MediaRefV1, MessageType, MessageV1};
use chrono::Utc;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};

impl ArchiveStore {
    pub fn supplement_media(
        &mut self,
        message_id: &str,
        ordinal: usize,
        mut media: MediaRefV1,
        md5: Option<&str>,
    ) -> Result<MessageV1, StoreError> {
        let Some(hash) = media.content_hash.clone() else {
            return Err(StoreError::Invalid("invalid supplement hash".into()));
        };
        let Some(supplement) = &mut media.manual_supplement else {
            return Err(StoreError::Invalid("missing supplement provenance".into()));
        };
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let payload: String = transaction
            .query_row(
                "SELECT payload_json FROM messages WHERE stable_message_id = ?1",
                [message_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(StoreError::MediaSupplementTargetUnavailable)?;
        let mut message: MessageV1 = serde_json::from_str(&payload)?;
        if message.lifecycle != LifecycleState::Active
            || !matches!(message.message_type, MessageType::Image | MessageType::File)
        {
            return Err(StoreError::MediaSupplementTargetUnavailable);
        }
        let current = message
            .media
            .get(ordinal)
            .ok_or(StoreError::MediaSupplementTargetUnavailable)?;
        if current.manual_supplement.is_some()
            && current.integrity == MediaIntegrity::Verified
            && current.content_hash.as_deref() == Some(hash.as_str())
        {
            return Ok(message);
        }
        if current.integrity != MediaIntegrity::Missing || current.content_hash.is_some() {
            return Err(StoreError::MediaSupplementConflict);
        }
        media.original_name.clone_from(&current.original_name);
        media.source_locator = format!("sha256:{hash}");
        supplement.source_verified = source_digest_matches(&message, &hash, md5);
        let detail = serde_json::json!({
            "ordinal": ordinal,
            "content_hash": hash,
            "source_verified": supplement.source_verified,
        });
        message.media[ordinal] = media;
        message
            .validate()
            .map_err(|_| StoreError::Invalid("invalid manual media supplement".into()))?;
        let mut summary = IngestSummary {
            inserted: 0,
            unchanged: 0,
            revised: 0,
        };
        merge_message(&transaction, &message, &mut summary)?;
        if summary.revised != 1 {
            return Err(StoreError::MediaSupplementConflict);
        }
        transaction.execute(
            "INSERT INTO audit_events (event_id, occurred_at, event_type, actor_kind, subject_id, detail_json)
             VALUES (lower(hex(randomblob(16))), ?1, 'media_supplemented', 'local_user', ?2, ?3)",
            params![Utc::now().to_rfc3339(), message_id, serde_json::to_string(&detail)?],
        )?;
        transaction.commit()?;
        Ok(message)
    }
}

fn source_digest_matches(message: &MessageV1, sha256: &str, md5: Option<&str>) -> bool {
    // The message-level identifiers do not identify a particular attachment
    // in a message containing multiple media references.
    if message.media.len() != 1 {
        return false;
    }
    let md5 =
        md5.filter(|digest| digest.len() == 32 && digest.bytes().all(|b| b.is_ascii_hexdigit()));
    let matches_sha = |value: &serde_json::Value| {
        value
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case(sha256))
    };
    let matches_md5 = |value: &serde_json::Value| {
        md5.is_some_and(|digest| {
            value
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case(digest))
        })
    };
    message
        .raw_payload
        .get("media_sha256")
        .is_some_and(matches_sha)
        || message
            .raw_payload
            .get("media_md5")
            .is_some_and(matches_md5)
        || message
            .raw_payload
            .get("media_lookup_hints")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|hints| {
                hints
                    .iter()
                    .any(|hint| matches_sha(hint) || matches_md5(hint))
            })
}

pub(super) fn merge_message(
    transaction: &Transaction<'_>,
    message: &MessageV1,
    summary: &mut IngestSummary,
) -> Result<bool, StoreError> {
    let existing: Option<(String, String)> = transaction
        .prepare_cached(
            "SELECT content_sha256, payload_json FROM messages WHERE stable_message_id = ?1",
        )?
        .query_row([message.stable_message_id.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let mut merged = std::borrow::Cow::Borrowed(message);
    if (message.media.iter().any(|media| {
        (media.integrity == MediaIntegrity::Missing && media.content_hash.is_none())
            || media.manual_supplement.is_some()
    }) || (message.is_forwarded_chat() && !message.media.is_empty()))
        && let Some((_, payload)) = &existing
        && let Ok(previous) = serde_json::from_str::<MessageV1>(payload)
    {
        retain_collected_media(merged.to_mut(), &previous);
    }
    let message = merged.as_ref();
    let payload_json = serde_json::to_string(message)?;
    let mut content_message = message.clone();
    content_message.collection_batch_id = uuid::Uuid::nil();
    let content_json = serde_json::to_vec(&content_message)?;
    let content_hash = hex::encode(Sha256::digest(&content_json));
    let duplicate: Option<String> = transaction
        .prepare_cached(
            "SELECT payload_json
             FROM messages
             WHERE conversation_id = ?1
               AND source_message_id = ?2
               AND sender_id IS ?3
               AND sent_at = ?4
             LIMIT 1",
        )?
        .query_row(
            params![
                message.conversation_id,
                message.source_message_id,
                message.sender_id,
                message.sent_at.to_rfc3339(),
            ],
            |row| row.get(0),
        )
        .optional()?;
    if duplicate.as_deref().is_some_and(|payload| {
        serde_json::from_str::<MessageV1>(payload)
            .ok()
            .and_then(|existing| canonical_message_hash(&existing).ok())
            .is_some_and(|hash| hash == canonical_message_hash(message).unwrap_or_default())
    }) {
        summary.unchanged += 1;
        return Ok(false);
    }
    let inserted = existing.is_none();
    match existing {
        None => {
            execute_cached(
                transaction,
                "INSERT OR IGNORE INTO conversations (conversation_id, last_message_at)
                 VALUES (?1, ?2)",
                params![message.conversation_id, message.sent_at.to_rfc3339()],
            )?;
            if let Some(sender_id) = &message.sender_id {
                execute_cached(
                    transaction,
                    "INSERT OR IGNORE INTO participants (participant_id) VALUES (?1)",
                    [sender_id],
                )?;
                execute_cached(transaction,
                    "INSERT OR IGNORE INTO conversation_participants (conversation_id, participant_id)
                     VALUES (?1, ?2)",
                    params![message.conversation_id, sender_id],
                )?;
            }
            execute_cached(transaction,
                "INSERT INTO messages (
                    stable_message_id, source_kind, source_instance_id, source_message_id,
                    conversation_id, sender_id, sent_at, direction, message_type, body_text,
                    quoted_message_id, lifecycle, raw_type, parser_version, first_batch_id,
                    last_batch_id, content_sha256, payload_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15, ?16, ?17)",
                params![
                    message.stable_message_id,
                    message.source_kind,
                    message.source_instance_id,
                    message.source_message_id,
                    message.conversation_id,
                    message.sender_id,
                    message.sent_at.to_rfc3339(),
                    enum_text(&message.direction)?,
                    enum_text(&message.message_type)?,
                    message.body_text,
                    message.quoted_message_id,
                    enum_text(&message.lifecycle)?,
                    message.raw_type,
                    message.parser_version,
                    message.collection_batch_id.to_string(),
                    content_hash,
                    payload_json,
                ],
            )?;
            crate::derived::insert_fts(transaction, message)?;
            summary.inserted += 1;
        }
        Some((previous_hash, _)) if previous_hash == content_hash => {
            execute_cached(
                transaction,
                "UPDATE messages SET last_batch_id = ?2 WHERE stable_message_id = ?1",
                params![
                    message.stable_message_id,
                    message.collection_batch_id.to_string()
                ],
            )?;
            summary.unchanged += 1;
        }
        Some((previous_hash, previous_payload)) => {
            // History retains each distinct content version once. Revisiting an
            // archived version must still update the projection and commit the batch.
            execute_cached(
                transaction,
                "INSERT INTO message_revisions (
                    stable_message_id, observed_batch_id, observed_at, content_sha256, payload_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(stable_message_id, content_sha256) DO NOTHING",
                params![
                    message.stable_message_id,
                    message.collection_batch_id.to_string(),
                    Utc::now().to_rfc3339(),
                    previous_hash,
                    previous_payload,
                ],
            )?;
            // Capture/delete FTS rows before the messages UPDATE invalidates the
            // mapping. The deletion and replacement commit with the batch.
            execute_cached(
                transaction,
                "DELETE FROM message_fts WHERE rowid IN (
                    SELECT fts_rowid FROM archive_fts_rows WHERE stable_message_id = ?1
                 )",
                [message.stable_message_id.as_str()],
            )?;
            execute_cached(
                transaction,
                "UPDATE messages SET body_text = ?2, lifecycle = ?3, last_batch_id = ?4,
                    content_sha256 = ?5, payload_json = ?6, message_type = ?7,
                    raw_type = ?8, parser_version = ?9
                 WHERE stable_message_id = ?1",
                params![
                    message.stable_message_id,
                    message.body_text,
                    enum_text(&message.lifecycle)?,
                    message.collection_batch_id.to_string(),
                    content_hash,
                    payload_json,
                    enum_text(&message.message_type)?,
                    message.raw_type,
                    message.parser_version,
                ],
            )?;
            crate::derived::insert_fts(transaction, message)?;
            summary.revised += 1;
        }
    }

    execute_cached(
        transaction,
        "DELETE FROM message_media WHERE stable_message_id = ?1",
        [message.stable_message_id.as_str()],
    )?;
    for (ordinal, media) in message.media.iter().enumerate() {
        // A supplemental file's generic MIME must not replace a more specific
        // content type already known for the same shared content hash.
        let mime_type = media.mime_type.as_deref().filter(|mime| {
            media.manual_supplement.is_none() || *mime != "application/octet-stream"
        });
        let media_id = if let Some(hash) = &media.content_hash {
            format!("sha256:{hash}")
        } else {
            let identity = serde_json::to_vec(&(
                &message.stable_message_id,
                ordinal,
                &media.original_name,
                &media.mime_type,
                &media.source_locator,
            ))?;
            format!("missing:{}", hex::encode(Sha256::digest(identity)))
        };
        execute_cached(transaction,
            "INSERT INTO media (
                media_id, content_sha256, original_name, mime_type, size_bytes, archive_relative_path, source_locator,
                integrity, missing_reason, first_batch_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(media_id) DO UPDATE SET
                original_name = coalesce(excluded.original_name, media.original_name),
                mime_type = coalesce(excluded.mime_type, media.mime_type),
                size_bytes = coalesce(excluded.size_bytes, media.size_bytes),
                archive_relative_path = coalesce(excluded.archive_relative_path, media.archive_relative_path),
                integrity = excluded.integrity,
                missing_reason = excluded.missing_reason",
            params![
                media_id,
                media.content_hash,
                media.original_name,
                mime_type,
                media.size_bytes.map(|value| value as i64),
                media.content_hash.as_ref().map(|hash| format!("media/{hash}")),
                media.source_locator,
                enum_text(&media.integrity)?,
                media.missing_reason,
                message.collection_batch_id.to_string(),
            ],
        )?;
        execute_cached(
            transaction,
            "INSERT INTO message_media (stable_message_id, media_id, ordinal)
             VALUES (?1, ?2, ?3)",
            params![message.stable_message_id, media_id, ordinal as i64],
        )?;
    }
    Ok(inserted)
}

fn retain_collected_media(incoming: &mut MessageV1, previous: &MessageV1) {
    // Text-only recollection and expired source caches do not remove bytes
    // already archived for the same unchanged media message. Changed media
    // identity must still replace the old projection. A new voice transcription
    // does not change bytes identified by the same source content digest.
    if incoming.message_type != previous.message_type
        || incoming.raw_type != previous.raw_type
        || incoming.source_kind != previous.source_kind
        || incoming.source_instance_id != previous.source_instance_id
        || incoming.source_message_id != previous.source_message_id
        || incoming.conversation_id != previous.conversation_id
        || incoming.sender_id != previous.sender_id
        || incoming.sent_at != previous.sent_at
        || incoming.lifecycle != previous.lifecycle
    {
        return;
    }
    if incoming.is_forwarded_chat() && previous.is_forwarded_chat() {
        retain_forwarded_files(incoming, previous);
        retain_forwarded_images(incoming, previous);
        return;
    }
    if !matches!(
        incoming.message_type,
        MessageType::Image | MessageType::File | MessageType::Audio
    ) || (incoming.body_text != previous.body_text
        && !(incoming.message_type == archive_domain::MessageType::Audio
            && incoming
                .raw_payload
                .get("media_md5")
                .and_then(serde_json::Value::as_str)
                .is_some()))
        || incoming.media.len() != previous.media.len()
        || [
            "media_path",
            "file_path",
            "local_path",
            "path",
            "media_md5",
            "media_sha256",
            "media_lookup_hints",
            "name",
            "filename",
            "file_name",
            "size",
        ]
        .iter()
        .any(|key| incoming.raw_payload.get(*key) != previous.raw_payload.get(*key))
    {
        return;
    }
    for (media, old) in incoming.media.iter_mut().zip(&previous.media) {
        let missing = media.integrity == MediaIntegrity::Missing && media.content_hash.is_none();
        let manual_over_source =
            media.manual_supplement.is_some() && old.manual_supplement.is_none();
        if (missing || manual_over_source)
            && media.original_name == old.original_name
            && old.integrity == archive_domain::MediaIntegrity::Verified
            && old.content_hash.is_some()
        {
            *media = old.clone();
        }
    }
}

fn retain_forwarded_files(incoming: &mut MessageV1, previous: &MessageV1) {
    let old = &previous.raw_payload["forwarded_chat"];
    let new = &incoming.raw_payload["forwarded_chat"];
    let (Some(old_files), Some(new_files)) = (
        old["file_sources"].as_array(),
        new["file_sources"].as_array(),
    ) else {
        return;
    };
    let offset = |chat: &serde_json::Value| chat["image_sources"].as_array().map_or(0, Vec::len);
    let mut stored = std::collections::BTreeMap::new();
    for (source, media) in old_files
        .iter()
        .zip(previous.media.iter().skip(offset(old)))
    {
        if media.integrity == MediaIntegrity::Verified
            && media.content_hash.is_some()
            && let Some(id) = content_identity(&source["original"])
            && media.size_bytes == Some(id.1)
            && let Some(name) = source["name"].as_str()
            && media.original_name.as_deref() == Some(name)
        {
            stored.insert((id, name), media);
        }
    }
    for (source, media) in new_files
        .iter()
        .zip(incoming.media.iter_mut().skip(offset(new)))
    {
        if media.integrity == MediaIntegrity::Missing
            && media.content_hash.is_none()
            && let Some(id) = content_identity(&source["original"])
            && let Some(name) = source["name"].as_str()
            && media.original_name.as_deref() == Some(name)
            && let Some(&old) = stored.get(&(id, name))
        {
            *media = old.clone();
        }
    }
}

fn retain_forwarded_images(incoming: &mut MessageV1, previous: &MessageV1) {
    let (Some(old), Some(new)) = (
        previous.raw_payload["forwarded_chat"]["image_sources"].as_array(),
        incoming
            .raw_payload
            .get_mut("forwarded_chat")
            .and_then(|chat| chat.get_mut("image_sources"))
            .and_then(serde_json::Value::as_array_mut),
    ) else {
        return;
    };
    // Repeated originals can carry different thumbnails, or none at all.
    // Retain only the variant actually identified by the new entry.
    let mut originals = std::collections::BTreeMap::new();
    let mut thumbnails = std::collections::BTreeMap::new();
    let mut previews = std::collections::BTreeMap::new();
    for (source, media) in old.iter().zip(&previous.media) {
        if media.integrity != MediaIntegrity::Verified || media.content_hash.is_none() {
            continue;
        }
        let original = content_identity(&source["original"]);
        let thumbnail = content_identity(&source["thumbnail"]);
        if source["linked_preview"] == true {
            if let Some(key) = original
                && media.size_bytes.is_some_and(|size| size < key.1)
            {
                previews.insert(key, media);
            }
        } else if let Some(key) = original
            && media.size_bytes == Some(key.1)
            && thumbnail.is_none_or(|thumb| thumb.1 != key.1)
        {
            originals.insert(key, media);
        } else if let Some(key) = thumbnail
            && media.size_bytes == Some(key.1)
        {
            thumbnails.insert((original, key), media);
        }
    }
    for (source, media) in new.iter_mut().zip(&mut incoming.media) {
        let original = content_identity(&source["original"]);
        let missing = media.integrity == MediaIntegrity::Missing && media.content_hash.is_none();
        let linked = source["linked_preview"] == true;
        let retained = original
            .and_then(|id| originals.get(&id))
            .filter(|old| missing || media.size_bytes != old.size_bytes)
            .or_else(|| {
                if !missing && !linked {
                    return None;
                }
                let thumb = content_identity(&source["thumbnail"])?;
                thumbnails.get(&(original, thumb))
            });
        if let Some(&old) = retained {
            *media = old.clone();
            if let Some(object) = source.as_object_mut() {
                object.remove("linked_preview");
            }
        } else if missing
            && source["allow_linked_preview"] == true
            && let Some(&old) = original.and_then(|id| previews.get(&id))
        {
            *media = old.clone();
            source["linked_preview"] = true.into();
        }
    }
}

fn content_identity(variant: &serde_json::Value) -> Option<([u8; 32], u64)> {
    let fingerprint = serde_json::from_value(variant.get("fingerprint")?.clone()).ok()?;
    let size = variant["size"].as_u64()?;
    (size > 0).then_some((fingerprint, size))
}

fn canonical_message_hash(message: &MessageV1) -> Result<String, serde_json::Error> {
    let mut canonical = message.clone();
    canonical.source_instance_id.clear();
    canonical.source_message_id.clear();
    canonical.stable_message_id.clear();
    canonical.collection_batch_id = uuid::Uuid::nil();
    let bytes = serde_json::to_vec(&canonical)?;
    Ok(hex::encode(Sha256::digest(bytes)))
}
