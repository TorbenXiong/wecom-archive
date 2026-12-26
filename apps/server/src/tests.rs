use crate::enterprise_crypto;
use archive_domain::ClientExportV1;
use archive_export::{ExportFormat, ExportScope};
use archive_store::ArchiveStore;
use archive_transfer::read_json;
use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use chrono::{Local, NaiveTime, TimeDelta, TimeZone};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use uuid::Uuid;

use super::*;

mod archive_operations;
mod collector_uploads;
mod export_queue;
mod export_retention;
mod long_tasks;
mod maintenance;
mod settings;

#[tokio::test]
async fn failed_multibatch_import_preserves_visible_archive_and_allows_retry() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let existing: ClientExportV1 =
        serde_json::from_slice(&export_bytes("original", Uuid::new_v4(), "original")).unwrap();
    let _ = ingest_export(&app_state, existing.clone()).await.unwrap();
    let before = ArchiveStore::open_read_only(&app_state.archive_path)
        .unwrap()
        .summary()
        .unwrap();
    let notified = *app_state.archive_update.borrow();
    let mut first = existing.batches[0].clone();
    first.batch_id = Uuid::new_v4();
    first.messages[0].body_text = Some("revised in failing import".into());
    first.messages[0].collection_batch_id = first.batch_id;
    first.content_sha256 = archive_transfer::json_sha256(&first.messages).unwrap();
    let mut conflict = existing.batches[0].clone();
    conflict.content_sha256 = "conflict".into();
    let mut export = existing.clone();
    export.batches = vec![first.clone(), conflict];
    assert!(ingest_export(&app_state, export).await.is_err());
    let store = ArchiveStore::open_read_only(&app_state.archive_path).unwrap();
    assert_eq!(store.summary().unwrap(), before);
    assert_eq!(*app_state.archive_update.borrow(), notified);
    assert_eq!(
        store
            .query_messages(&archive_store::MessageQuery {
                limit: 10,
                ..Default::default()
            })
            .unwrap(),
        existing.batches[0].messages
    );
    drop(store);
    let mut retry = existing;
    retry.batches = vec![first];
    assert_eq!(
        ingest_export(&app_state, retry.clone())
            .await
            .unwrap()
            .0
            .revised,
        1
    );
    assert_eq!(
        ingest_export(&app_state, retry).await.unwrap().0.unchanged,
        1
    );
}

#[test]
fn existing_media_with_equal_size_but_wrong_hash_is_not_accepted_or_overwritten() {
    let directory = TestDirectory::new();
    let bytes = b"verified media";
    let hash = encode_hex(&Sha256::digest(bytes));
    let blob = MediaBlobV1 {
        content_hash: hash.clone(),
        original_name: None,
        mime_type: None,
        size_bytes: bytes.len() as u64,
        content_hex: encode_hex(bytes),
    };
    persist_media_blobs(&directory.0, std::slice::from_ref(&blob)).unwrap();
    let path = directory.0.join("media").join(&hash);
    let corrupted = vec![b'x'; bytes.len()];
    std::fs::write(&path, &corrupted).unwrap();
    assert!(persist_media_blobs(&directory.0, std::slice::from_ref(&blob)).is_err());
    let source = directory.0.join("synthetic-media");
    std::fs::write(&source, bytes).unwrap();
    assert!(persist_local_media_file(&directory.0, &source, &hash, bytes.len() as u64).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), corrupted);
}

#[test]
fn only_source_discovery_failures_offer_a_custom_root_retry() {
    assert!(is_local_source_not_found(
        "未发现可支持的本机企业微信数据，请确认客户端已登录。"
    ));
    assert!(is_local_source_not_found(
        "这个文件夹里没找到企业微信数据库，请填企业微信实际存放聊天记录的那一层目录。"
    ));
    assert!(!is_local_source_not_found("读取授权失败。"));
    assert_eq!(
        local_collection_error(
            "数据目录无效或无法访问，请填写本机磁盘上的企业微信存储目录（不能是盘符根目录）。"
                .to_owned()
        )
        .body
        .code,
        "LOCAL_SOURCE_NOT_FOUND"
    );
}
use archive_domain::{
    ArchiveBatchV1, BATCH_SCHEMA_VERSION, CollectionScope, ConversationV1, EmployeeNoticeEvidence,
    ExternalContactConsent, LifecycleState, MESSAGE_SCHEMA_VERSION, MediaBlobV1, MessageDirection,
    MessageType, MessageV1, ParticipantV1, RetentionDirective,
};
use archive_transfer::create_export;
use chrono::{DateTime, Utc};
use serde_json::json;

const TEST_TOKEN: &str = "0123456789abcdefghijklmnop";

#[cfg(windows)]
#[tokio::test]
async fn failed_setting_save_preserves_runtime_and_disk_until_retry_succeeds() {
    use std::os::windows::fs::OpenOptionsExt;
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let before = app_state.enterprise_config.lock().unwrap().clone();
    persist_enterprise_config(&directory.0, &before).unwrap();
    let path = directory.0.join(ENTERPRISE_CONFIG_FILE);
    let disk_before = std::fs::read(&path).unwrap();
    let locked = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let error = update_super_admin(
        State(app_state.clone()),
        authorized_headers(),
        Json(SuperAdminRequest { enabled: false }),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        app_state
            .enterprise_config
            .lock()
            .unwrap()
            .super_admin_enabled,
        "failed save changed the active setting"
    );
    assert!(std::fs::read(&path).unwrap() == disk_before);
    drop(locked);
    let response = update_super_admin(
        State(app_state.clone()),
        authorized_headers(),
        Json(SuperAdminRequest { enabled: false }),
    )
    .await
    .unwrap();
    assert!(!response.super_admin_enabled);
    assert!(
        !app_state
            .enterprise_config
            .lock()
            .unwrap()
            .super_admin_enabled
    );
    assert!(
        !load_enterprise_config(&directory.0)
            .unwrap()
            .super_admin_enabled
    );
}

#[test]
fn enterprise_config_initialization_and_recovery_preserve_identity() {
    let directory = TestDirectory::new();
    let path = directory.0.join(ENTERPRISE_CONFIG_FILE);
    let backup = path.with_extension("json.bak");
    let first = load_enterprise_config(&directory.0).unwrap();
    assert!(path.is_file());
    assert!(backup.is_file());
    let mut changed = first.clone();
    changed.organization_name = "synthetic organization".into();
    persist_enterprise_config(&directory.0, &changed).unwrap();
    let reloaded = load_enterprise_config(&directory.0).unwrap();
    assert_eq!(reloaded.organization_id, first.organization_id);
    assert_eq!(reloaded.organization_name, changed.organization_name);
    let recovery: EnterpriseConfig =
        serde_json::from_slice(&std::fs::read(&backup).unwrap()).unwrap();
    assert_eq!(recovery.organization_name, first.organization_name);
    assert!(recovery.private_key_protected_hex == first.private_key_protected_hex);
    let recovery_bytes = std::fs::read(&backup).unwrap();
    std::fs::write(&path, b"invalid configuration").unwrap();
    assert!(load_enterprise_config(&directory.0).is_err());
    assert!(persist_enterprise_config(&directory.0, &changed).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"invalid configuration");
    assert!(std::fs::read(&backup).unwrap() == recovery_bytes);
    // Recovery is explicit, so startup cannot silently restore stale settings.
    source_windows::atomic_file::write(&path, &recovery_bytes).unwrap();
    let restored = load_enterprise_config(&directory.0).unwrap();
    assert_eq!(restored.organization_id, first.organization_id);
    assert!(restored.private_key_protected_hex == first.private_key_protected_hex);
}

#[test]
fn missing_or_unreadable_configuration_is_not_treated_as_a_new_installation() {
    for marker in [
        "enterprise-config.json.bak",
        "enterprise-config.json.partial",
        "collectors",
    ] {
        let directory = TestDirectory::new();
        std::fs::write(directory.0.join(marker), b"synthetic recovery marker").unwrap();
        assert!(load_enterprise_config(&directory.0).is_err());
        assert!(!directory.0.join(ENTERPRISE_CONFIG_FILE).exists());
    }
    let directory = TestDirectory::new();
    std::fs::create_dir(directory.0.join(ENTERPRISE_CONFIG_FILE)).unwrap();
    assert!(load_enterprise_config(&directory.0).is_err());
    assert!(!directory.0.join("enterprise-config.json.bak").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn standalone_archive_never_recreates_a_missing_configuration() {
    for marker in ["archive.db", ACCESS_TOKEN_FILE] {
        let directory = TestDirectory::new();
        let path = directory.0.join(marker);
        std::fs::write(&path, b"synthetic archive marker").unwrap();
        assert!(load_enterprise_config(&directory.0).is_err());
        assert!(!directory.0.join(ENTERPRISE_CONFIG_FILE).exists());
        assert_eq!(std::fs::read(path).unwrap(), b"synthetic archive marker");
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn legacy_local_archive_can_initialize_a_persistent_default_configuration() {
    let directory = TestDirectory::new();
    let archive = directory.0.join("archive.db");
    drop(ArchiveStore::open(&archive).unwrap());
    let original = std::fs::read(&archive).unwrap();
    let first = load_enterprise_config(&directory.0).unwrap();
    let second = load_enterprise_config(&directory.0).unwrap();
    assert_eq!(first.organization_id, second.organization_id);
    assert!(first.private_key_protected_hex == second.private_key_protected_hex);
    assert!(std::fs::read(&archive).unwrap() == original);
}

#[test]
fn missing_or_corrupted_access_token_does_not_reset_an_existing_archive() {
    let directory = TestDirectory::new();
    let path = directory.0.join(ACCESS_TOKEN_FILE);
    std::fs::write(directory.0.join("archive.db"), b"synthetic archive marker").unwrap();
    assert!(load_or_generate_access_token(&path).is_err());
    assert!(!path.exists());
    std::fs::write(&path, b"invalid protected token").unwrap();
    assert!(load_or_generate_access_token(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"invalid protected token");
}

#[cfg(windows)]
#[test]
fn failed_configuration_and_token_replacement_preserve_readable_files() {
    use std::os::windows::fs::OpenOptionsExt;
    let directory = TestDirectory::new();
    let mut config = load_enterprise_config(&directory.0).unwrap();
    let path = directory.0.join(ENTERPRISE_CONFIG_FILE);
    let original = std::fs::read(&path).unwrap();
    let locked = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    config.organization_name = "synthetic rejected change".into();
    assert!(persist_enterprise_config(&directory.0, &config).is_err());
    assert!(std::fs::read(&path).unwrap() == original);
    assert!(
        load_enterprise_config(&directory.0)
            .unwrap()
            .organization_name
            .is_empty()
    );
    drop(locked);

    let token_path = directory.0.join(ACCESS_TOKEN_FILE);
    persist_access_token(&token_path, TEST_TOKEN.as_bytes()).unwrap();
    let locked = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&token_path)
        .unwrap();
    assert!(persist_access_token(&token_path, b"synthetic-replacement-token-value").is_err());
    assert!(load_or_generate_access_token(&token_path).unwrap().as_str() == TEST_TOKEN);
    drop(locked);
    assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 3);
}

#[tokio::test]
async fn import_queue_timeout_preserves_the_active_slot_and_allows_retry() {
    use std::time::Duration;
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let active = acquire_import_slot(&app_state, Duration::from_secs(1))
        .await
        .unwrap();
    let error = acquire_import_slot(&app_state, Duration::from_millis(40))
        .await
        .unwrap_err();
    assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error.body.code, "IMPORT_BUSY");
    assert!(error.body.recoverable);
    assert_eq!(app_state.import_slots.available_permits(), 0);
    assert!(!directory.0.join("imports").exists());
    drop(active);
    let retry = acquire_import_slot(&app_state, Duration::from_secs(1))
        .await
        .unwrap();
    drop(retry);
    assert_eq!(app_state.import_slots.available_permits(), 1);
}

#[tokio::test]
async fn import_receive_timeouts_clean_partial_files_and_release_the_slot() {
    use axum::body::Bytes;
    use futures_util::StreamExt;
    use std::time::Duration;
    for extension in ["json", "wca"] {
        for total_timeout in [false, true] {
            let directory = TestDirectory::new();
            let app_state = state(&directory);
            let body = if total_timeout {
                Body::from_stream(futures_util::stream::unfold((), |_| async {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    Some((Ok::<_, std::io::Error>(Bytes::from_static(b"progress")), ()))
                }))
            } else {
                Body::from_stream(
                    futures_util::stream::once(async {
                        Ok::<_, std::io::Error>(Bytes::from_static(b"partial"))
                    })
                    .chain(futures_util::stream::pending()),
                )
            };
            let result = tokio::time::timeout(Duration::from_secs(5), async {
                let _permit = acquire_import_slot(&app_state, Duration::from_secs(1)).await?;
                receive_file(
                    &directory.0,
                    body,
                    extension,
                    1024 * 1024,
                    if total_timeout {
                        Duration::from_secs(5)
                    } else {
                        Duration::from_millis(60)
                    },
                    if total_timeout {
                        Duration::from_millis(75)
                    } else {
                        Duration::from_secs(5)
                    },
                )
                .await
            })
            .await
            .unwrap();
            let error = result.unwrap_err();
            assert_eq!(error.status, StatusCode::REQUEST_TIMEOUT);
            assert_eq!(error.body.code, "IMPORT_RECEIVE_TIMEOUT");
            assert!(error.body.recoverable);
            assert_eq!(app_state.import_slots.available_permits(), 1);
            assert_eq!(
                std::fs::read_dir(directory.0.join("imports"))
                    .unwrap()
                    .count(),
                0
            );
            let retry = receive_json(&directory.0, Body::from("retry body"))
                .await
                .unwrap();
            assert_eq!(std::fs::read(&retry).unwrap(), b"retry body");
            std::fs::remove_file(retry).unwrap();
        }
    }
}

#[test]
fn opening_media_uses_verified_independent_copies_and_preserves_names() {
    let directory = TestDirectory::new();
    let bytes = b"synthetic attachment; never executable";
    let hash = encode_hex(&Sha256::digest(bytes));
    let media_root = directory.0.join("media");
    std::fs::create_dir_all(&media_root).unwrap();
    let source = media_root.join(&hash);
    std::fs::write(&source, bytes).unwrap();
    let name = "测试附件-setup.exe";
    let first = prepare_media_copy(&directory.0, &hash, name).unwrap();
    let second = prepare_media_copy(&directory.0, &hash, name).unwrap();
    assert_ne!(first, second);
    assert_eq!(first.file_name().unwrap(), name);
    assert_eq!(std::fs::read(&first).unwrap(), bytes);
    std::fs::write(first, b"edited externally").unwrap();
    assert_eq!(std::fs::read(source).unwrap(), bytes);
    assert_eq!(std::fs::read(second).unwrap(), bytes);
    for invalid in [
        "../bad.exe",
        r"..\bad.exe",
        r"C:\bad.exe",
        "bad.exe:extra",
        "CON.exe",
        "LPT1.txt",
        "bad.exe.",
    ] {
        assert_eq!(
            prepare_media_copy(&directory.0, &hash, invalid)
                .unwrap_err()
                .status,
            StatusCode::BAD_REQUEST
        );
    }
    // Only prepare copies; never invoke the Windows application launcher here.
}

#[test]
fn media_copy_rejects_corrupted_content_and_removes_partial_files() {
    let directory = TestDirectory::new();
    let hash = "a".repeat(64);
    std::fs::create_dir_all(directory.0.join("media")).unwrap();
    std::fs::write(directory.0.join("media").join(&hash), b"invalid content").unwrap();
    assert_eq!(
        prepare_media_copy(&directory.0, &hash, "report.pdf")
            .unwrap_err()
            .body
            .code,
        "MEDIA_OPEN_FAILED"
    );
    assert_eq!(
        std::fs::read_dir(directory.0.join("opened-media"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn private_collector_url_selects_listener_address() {
    assert_eq!(
        configured_private_listen_address("http://10.10.1.202:9812"),
        Some("10.10.1.202:9812".parse().unwrap())
    );
    assert_eq!(
        configured_private_listen_address("http://192.168.1.20:9812/api/v1/imports/enterprise"),
        Some("192.168.1.20:9812".parse().unwrap())
    );
    assert_eq!(
        configured_private_listen_address("http://[fd12:3456::20]:9812/api"),
        Some("[fd12:3456::20]:9812".parse().unwrap())
    );
    assert_eq!(
        configured_private_listen_address("http://127.0.0.1:9812"),
        None
    );
    assert_eq!(
        configured_private_listen_address("http://8.8.8.8:9812"),
        None
    );
    assert_eq!(
        configured_private_listen_address("http://archive.example:9812"),
        None
    );
    assert_eq!(
        configured_private_listen_address("http://10.10.1.202"),
        None
    );
}

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("archive-server-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn state(directory: &TestDirectory) -> AppState {
    AppState {
        _data_lock: None,
        data_root: Arc::new(directory.0.clone()),
        archive_path: Arc::new(directory.0.join("archive.db")),
        token_sha256: Arc::new(Mutex::new(Sha256::digest(TEST_TOKEN.as_bytes()).into())),
        access_token_path: Arc::new(directory.0.join(ACCESS_TOKEN_FILE)),
        enterprise_config: Arc::new(Mutex::new(new_enterprise_config())),
        collector_template: None,
        local_collector: None,
        local_collection_progress: Arc::new(Mutex::new(LocalCollectionProgress::default())),
        local_collection_running: Arc::new(AtomicBool::new(false)),
        archive_update: watch::channel(0).0,
        network_mode: "loopback_only",
        listen_address: "127.0.0.1:9812".into(),
        export_tasks: Arc::new(Mutex::new(std::collections::HashMap::new())),
        export_slots: Arc::new(tokio::sync::Semaphore::new(1)),
        import_slots: Arc::new(tokio::sync::Semaphore::new(1)),
        tasks: Arc::new(Mutex::new(Default::default())),
        task_history: crate::task_history::TaskHistory::open(&directory.0).unwrap(),
        health_check_running: Arc::new(AtomicBool::new(false)),
        collector_uploads: Arc::new(Mutex::new(Default::default())),
    }
}

fn authorized_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {TEST_TOKEN}").parse().unwrap(),
    );
    headers
}

fn enable_super_admin(state: &AppState) {
    state.enterprise_config.lock().unwrap().super_admin_enabled = true;
}

#[tokio::test]
async fn background_export_confirms_cleanup_and_cannot_cancel_a_completed_file() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let data: ClientExportV1 =
        serde_json::from_slice(&export_bytes("合成导出测试", Uuid::new_v4(), "synthetic")).unwrap();
    let mut store = ArchiveStore::open(&app_state.archive_path).unwrap();
    store.ingest_batch(&data.batches[0]).unwrap();
    drop(store);
    let export_request = || {
        serde_json::from_value::<ExportRequest>(
            json!({ "scope": "entire_archive", "format": "json" }),
        )
        .unwrap()
    };
    // Queue behind a writer, request cancellation, and ensure we only acknowledge
    // cleanup after the worker exits. Uses synthetic data and the actual handlers.
    let guard = Arc::clone(&app_state.export_slots)
        .acquire_owned()
        .await
        .unwrap();
    let started = start_export_job(
        State(app_state.clone()),
        authorized_headers(),
        Json(export_request()),
    )
    .await
    .unwrap()
    .0;
    let cancelling = cancel_export(
        State(app_state.clone()),
        authorized_headers(),
        AxumPath(started.task_id.clone()),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(cancelling.status, "cancelling");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let progress = export_status(
            State(app_state.clone()),
            authorized_headers(),
            AxumPath(started.task_id.clone()),
        )
        .await
        .unwrap()
        .0;
        if progress.status == "cancelled" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "synthetic cancellation deadline exceeded"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!directory.0.join("exports").exists());
    drop(guard);
    let completed = start_export_job(
        State(app_state.clone()),
        authorized_headers(),
        Json(export_request()),
    )
    .await
    .unwrap()
    .0;
    let response = loop {
        let progress = export_status(
            State(app_state.clone()),
            authorized_headers(),
            AxumPath(completed.task_id.clone()),
        )
        .await
        .unwrap()
        .0;
        if progress.status == "completed" {
            break progress.result.unwrap();
        }
        assert_ne!(progress.status, "failed");
        assert!(
            std::time::Instant::now() < deadline,
            "synthetic export deadline exceeded"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert_eq!(response.message_count, 1);
    let after_cancel = cancel_export(
        State(app_state.clone()),
        authorized_headers(),
        AxumPath(completed.task_id),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(after_cancel.status, "completed");
    assert!(
        directory
            .0
            .join("exports")
            .join(response.file_name)
            .is_file()
    );
    assert!(
        std::fs::read_dir(directory.0.join("exports"))
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".partial"))
    );
}

#[tokio::test]
async fn message_anchor_requests_preserve_offset_fallback_and_position_contract() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let mut export: ClientExportV1 =
        serde_json::from_slice(&export_bytes("synthetic", Uuid::new_v4(), "anchor")).unwrap();
    let template = export.batches[0].messages[0].clone();
    export.batches[0].messages = (0..81)
        .map(|index| {
            let mut message = template.clone();
            message.stable_message_id = format!("anchor-{index:03}");
            message.source_message_id = message.stable_message_id.clone();
            message.sent_at += chrono::TimeDelta::seconds(index / 3);
            message
        })
        .collect();
    let mut store = ArchiveStore::open(&app_state.archive_path).unwrap();
    store.ingest_batch(&export.batches[0]).unwrap();
    let revision = store.summary().unwrap().revision;
    drop(store);
    for ascending in [false, true] {
        let base = || MessagesQuery {
            conversation_id: "conversation-fixture".into(),
            limit: Some(7),
            offset: Some(14),
            sort: Some(if ascending { "asc" } else { "desc" }.into()),
            ..Default::default()
        };
        let expected = list_messages(
            State(app_state.clone()),
            authorized_headers(),
            Query(base()),
        )
        .await
        .unwrap()
        .0;
        let target = &expected[3].message.stable_message_id;
        let position = message_position(
            State(app_state.clone()),
            authorized_headers(),
            AxumPath(target.clone()),
            Query(PositionQuery { sort: base().sort }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(position.offset_in_conversation, 17);
        assert_eq!(
            serde_json::to_value(&position)
                .unwrap()
                .as_object()
                .unwrap()
                .len(),
            2
        );
        let anchored = || MessagesQuery {
            anchor_message_id: Some(target.clone()),
            anchor_shift: Some(-3),
            anchor_revision: Some(revision),
            ..base()
        };
        let actual = list_messages(
            State(app_state.clone()),
            authorized_headers(),
            Query(MessagesQuery {
                offset: Some(0),
                ..anchored()
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );
        for query in [
            MessagesQuery {
                anchor_revision: Some(revision + 1),
                ..anchored()
            },
            MessagesQuery {
                anchor_message_id: Some("missing".into()),
                ..anchored()
            },
        ] {
            let actual =
                list_messages(State(app_state.clone()), authorized_headers(), Query(query))
                    .await
                    .unwrap()
                    .0;
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(&expected).unwrap()
            );
        }
        for query in [
            MessagesQuery {
                anchor_shift: Some(2),
                ..anchored()
            },
            MessagesQuery {
                anchor_revision: None,
                ..anchored()
            },
        ] {
            let error = list_messages(State(app_state.clone()), authorized_headers(), Query(query))
                .await
                .unwrap_err();
            assert_eq!(error.status, StatusCode::BAD_REQUEST);
        }
        let error = list_messages(
            State(app_state.clone()),
            HeaderMap::new(),
            Query(anchored()),
        )
        .await
        .unwrap_err();
        assert_eq!(error.status, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn lightweight_search_combines_filters_and_locates_the_selected_message() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let data: ClientExportV1 =
        serde_json::from_slice(&export_bytes("项目合成记录", Uuid::new_v4(), "synthetic")).unwrap();
    let mut store = ArchiveStore::open(&app_state.archive_path).unwrap();
    store.ingest_batch(&data.batches[0]).unwrap();
    drop(store);
    for text in ["项目", ""] {
        let response = search_messages(
            State(app_state.clone()),
            authorized_headers(),
            Query(GlobalSearchQuery {
                q: text.into(),
                locate: Some(false),
                conversation_id: Some("conversation-fixture".into()),
                participant_id: Some("participant-fixture".into()),
                message_type: Some("text".into()),
                starts_at: Some("2026-01-01T00:00:00Z".into()),
                ends_at: Some("2026-01-03T00:00:00Z".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(response.len(), 1);
        assert_eq!(response[0].offset_in_conversation, None);
        assert!(
            serde_json::to_value(&response[0])
                .unwrap()
                .get("offset_in_conversation")
                .is_none()
        );
    }
    let position = message_position(
        State(app_state.clone()),
        authorized_headers(),
        AxumPath("stable-message-1".into()),
        Query(PositionQuery {
            sort: Some("desc".into()),
        }),
    )
    .await
    .unwrap()
    .0;
    let serialized = serde_json::to_value(position).unwrap();
    assert_eq!(serialized["conversation_id"], "conversation-fixture");
    assert_eq!(serialized["offset_in_conversation"], 0);
    let invalid = search_messages(
        State(app_state.clone()),
        authorized_headers(),
        Query(GlobalSearchQuery {
            q: "项目".into(),
            starts_at: Some("2026-01-03T00:00:00Z".into()),
            ends_at: Some("2026-01-01T00:00:00Z".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(invalid.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn super_admin_defaults_to_enabled_and_can_be_disabled_for_server_export() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    assert!(
        app_state
            .enterprise_config
            .lock()
            .unwrap()
            .super_admin_enabled
    );
    app_state
        .enterprise_config
        .lock()
        .unwrap()
        .super_admin_enabled = false;

    let message_error = list_messages(
        State(app_state.clone()),
        authorized_headers(),
        Query(MessagesQuery {
            conversation_id: "conversation".into(),
            participant_id: None,
            text: None,
            message_type: None,
            media_only: None,
            limit: None,
            offset: None,
            sort: None,
            ..Default::default()
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(message_error.status, StatusCode::FORBIDDEN);

    let error = create_export_job(
        State(app_state),
        authorized_headers(),
        Json(ExportRequest {
            scope: ExportScope::EntireArchive,
            format: ExportFormat::Json,
            conversation_id: None,
            conversation_ids: Vec::new(),
            start_date: None,
            end_date: None,
            participant_id: None,
            text: None,
            message_type: None,
            media_only: None,
            data_redaction: false,
            simplify: false,
            pretty: false,
            conversation_order: ExportOrder::Descending,
            message_order: ExportOrder::Descending,
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status, StatusCode::FORBIDDEN);
    assert_eq!(error.body.code, "SUPER_ADMIN_REQUIRED");
}

#[tokio::test]
async fn super_admin_setting_is_persisted() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let Json(response) = update_super_admin(
        State(app_state),
        authorized_headers(),
        Json(SuperAdminRequest { enabled: true }),
    )
    .await
    .unwrap();
    assert!(response.super_admin_enabled);
    assert!(
        load_enterprise_config(&directory.0)
            .unwrap()
            .super_admin_enabled
    );
}

#[test]
fn collection_schedule_calculates_interval_and_daily_runs() {
    let now = Local
        .with_ymd_and_hms(2026, 1, 15, 1, 30, 0)
        .single()
        .unwrap();
    let interval = CollectionSchedule {
        mode: CollectionScheduleMode::Interval,
        interval_minutes: 45,
        daily_time: "02:00".into(),
    };
    assert_eq!(
        interval.next_after(now).unwrap() - now,
        TimeDelta::minutes(45)
    );

    let daily = CollectionSchedule {
        mode: CollectionScheduleMode::Daily,
        interval_minutes: 60,
        daily_time: "02:00".into(),
    };
    let next = daily.next_after(now).unwrap();
    assert_eq!(next.date_naive(), now.date_naive());
    assert_eq!(next.time(), NaiveTime::from_hms_opt(2, 0, 0).unwrap());
    assert!(
        CollectionSchedule {
            mode: CollectionScheduleMode::Interval,
            interval_minutes: 1,
            daily_time: "02:00".into(),
        }
        .validate()
        .is_ok()
    );
    assert!(
        CollectionSchedule {
            mode: CollectionScheduleMode::Interval,
            interval_minutes: 0,
            daily_time: "02:00".into(),
        }
        .validate()
        .is_err()
    );
}

#[tokio::test]
async fn local_collection_plans_are_independent_and_persisted() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let first_schedule = CollectionSchedule {
        mode: CollectionScheduleMode::Daily,
        interval_minutes: 60,
        daily_time: "03:15".into(),
    };
    let second_schedule = CollectionSchedule {
        mode: CollectionScheduleMode::Interval,
        interval_minutes: 30,
        daily_time: "02:00".into(),
    };

    let Json(first_response) = create_local_collection_plan(
        State(app_state.clone()),
        authorized_headers(),
        Json(LocalCollectionPlanRequest {
            name: "早班采集".into(),
            schedule: first_schedule.clone(),
            include_media: true,
        }),
    )
    .await
    .unwrap();
    assert_eq!(first_response.local_plans.len(), 1);
    assert_eq!(first_response.local_plans[0].plan.schedule, first_schedule);

    let Json(second_response) = create_local_collection_plan(
        State(app_state.clone()),
        authorized_headers(),
        Json(LocalCollectionPlanRequest {
            name: "晚班采集".into(),
            schedule: second_schedule.clone(),
            include_media: false,
        }),
    )
    .await
    .unwrap();
    assert_eq!(second_response.local_plans.len(), 2);

    let persisted = load_enterprise_config(&directory.0).unwrap();
    assert_eq!(persisted.local_collection_plans.len(), 2);
    assert_eq!(
        persisted.local_collection_plans[1].schedule,
        second_schedule
    );
}

#[tokio::test]
async fn local_plan_cursor_uses_successful_start_time_and_survives_failures() {
    let directory = TestDirectory::new();
    let mut app_state = state(&directory);
    let cutoffs = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&cutoffs);
    app_state.local_collector = Some(Arc::new(move |_, _, since, _, _, _| {
        captured.lock().unwrap().push(since);
        Ok(serde_json::from_slice(&export_bytes("synthetic", Uuid::new_v4(), "cursor")).unwrap())
    }));
    let created = create_local_collection_plan(
        State(app_state.clone()),
        authorized_headers(),
        Json(LocalCollectionPlanRequest {
            name: "synthetic plan".into(),
            schedule: CollectionSchedule::default(),
            include_media: false,
        }),
    )
    .await
    .unwrap()
    .0;
    let id = created.local_plans[0].plan.id.clone();
    // A legacy completion timestamp is not a safe cursor. Its first upgraded run
    // must re-read all records, including any gap left by an earlier long task.
    app_state
        .enterprise_config
        .lock()
        .unwrap()
        .local_collection_plans[0]
        .last_run_at = Some(Utc::now().to_rfc3339());
    let first = run_local_collection_plan(&app_state, &id, false).await;
    assert!(first.is_ok());
    assert_eq!(cutoffs.lock().unwrap().as_slice(), &[None]);
    let started = Utc::now() - chrono::TimeDelta::minutes(10);
    update_local_plan_result(&app_state, &id, started, &first);
    let persisted = load_enterprise_config(&directory.0).unwrap();
    assert_eq!(
        persisted.local_collection_cursors.get(&id),
        Some(&started.to_rfc3339())
    );
    let completed = DateTime::parse_from_rfc3339(
        persisted.local_collection_plans[0]
            .last_run_at
            .as_ref()
            .unwrap(),
    )
    .unwrap();
    assert!(completed.timestamp_millis() - started.timestamp_millis() > 5 * 60 * 1000);
    let _ = run_local_collection_plan(&app_state, &id, false)
        .await
        .unwrap();
    assert_eq!(
        cutoffs.lock().unwrap()[1],
        Some(started.timestamp_millis() - 5 * 60 * 1000)
    );
    let before_failure = load_enterprise_config(&directory.0).unwrap();
    app_state.local_collector = Some(Arc::new(|_, _, _, _, _, _| Err("synthetic failure".into())));
    assert!(
        run_local_collection_plan(&app_state, &id, false)
            .await
            .is_err()
    );
    let after_failure = load_enterprise_config(&directory.0).unwrap();
    assert_eq!(
        after_failure.local_collection_cursors,
        before_failure.local_collection_cursors
    );
    assert_eq!(
        after_failure.local_collection_plans[0].last_run_at,
        before_failure.local_collection_plans[0].last_run_at
    );
    let _ =
        delete_local_collection_plan(State(app_state), AxumPath(id.clone()), authorized_headers())
            .await
            .unwrap();
    assert!(
        !load_enterprise_config(&directory.0)
            .unwrap()
            .local_collection_cursors
            .contains_key(&id)
    );
}

#[tokio::test]
async fn enterprise_config_update_without_schedules_preserves_existing_plans() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    {
        let mut config = app_state.enterprise_config.lock().unwrap();
        config.local_collection_plans.push(LocalCollectionPlan {
            id: "local-plan".into(),
            name: "已有计划".into(),
            include_media: true,
            schedule: CollectionSchedule::default(),
            created_at: Utc::now().to_rfc3339(),
            updated_at: Utc::now().to_rfc3339(),
            last_run_at: None,
            last_status: None,
            last_detail: None,
        });
        config.collector_schedule = CollectionSchedule {
            mode: CollectionScheduleMode::Interval,
            interval_minutes: 90,
            daily_time: "02:00".into(),
        };
    }

    let _ = update_enterprise_config(
        State(app_state.clone()),
        authorized_headers(),
        Json(EnterpriseConfigRequest {
            organization_name: "测试企业".into(),
            collection_notice: DEFAULT_COLLECTION_NOTICE.into(),
            upload_url: default_upload_url(),
            key_id: None,
            include_media: true,
            data_redaction: false,
            offline_export_enabled: false,
            hidden_mode_enabled: false,
            server_log_level: default_log_level(),
            collector_log_level: default_collector_log_level(),
            super_admin_enabled: None,
            server_schedule: None,
            collector_schedule: None,
        }),
    )
    .await
    .unwrap();

    let config = app_state.enterprise_config.lock().unwrap();
    assert_eq!(config.local_collection_plans.len(), 1);
    assert_eq!(config.collector_schedule.interval_minutes, 90);
}

#[tokio::test]
async fn local_collection_plan_rejects_an_invalid_interval() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);

    let error = create_local_collection_plan(
        State(app_state),
        authorized_headers(),
        Json(LocalCollectionPlanRequest {
            name: "无效计划".into(),
            include_media: false,
            schedule: CollectionSchedule {
                mode: CollectionScheduleMode::Interval,
                interval_minutes: 0,
                daily_time: "02:00".into(),
            },
        }),
    )
    .await
    .unwrap_err();

    assert_eq!(error.status, StatusCode::BAD_REQUEST);
}

#[test]
fn streams_local_media_to_the_content_addressed_store() {
    let directory = TestDirectory::new();
    let source = directory.0.join("source.bin");
    let bytes = b"streamed local media";
    std::fs::write(&source, bytes).unwrap();
    let hash = encode_hex(&Sha256::digest(bytes));

    persist_local_media_file(&directory.0, &source, &hash, bytes.len() as u64).unwrap();

    assert_eq!(
        std::fs::read(directory.0.join("media").join(hash)).unwrap(),
        bytes
    );
    assert!(
        std::fs::read_dir(directory.0.join("media"))
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".partial"))
    );
}

fn export_bytes(body: &str, batch_id: Uuid, batch_hash: &str) -> Vec<u8> {
    let sent_at = DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z")
        .unwrap()
        .with_timezone(&Utc);
    let batch = ArchiveBatchV1 {
        schema_version: BATCH_SCHEMA_VERSION.into(),
        batch_id,
        source_adapter: "synthetic_fixture".into(),
        source_instance_id: "source-fixture".into(),
        collected_at: sent_at,
        employee_notice: EmployeeNoticeEvidence {
            notice_version: "test-notice".into(),
            displayed_at: sent_at,
            acknowledged_at: Some(sent_at),
            evidence_hash: "test-evidence".into(),
        },
        external_contact_consent: ExternalContactConsent::NotApplicable,
        collection_scope: CollectionScope {
            source_ids: vec!["source-fixture".into()],
            conversation_ids: vec!["conversation-fixture".into()],
            starts_at: None,
            ends_at: None,
            message_types: vec![MessageType::Text],
        },
        cursor_before: None,
        cursor_after: Some("cursor-1".into()),
        messages: vec![MessageV1 {
            schema_version: MESSAGE_SCHEMA_VERSION.into(),
            source_kind: "synthetic_fixture".into(),
            source_instance_id: "source-fixture".into(),
            source_message_id: "message-1".into(),
            stable_message_id: "stable-message-1".into(),
            conversation_id: "conversation-fixture".into(),
            sender_id: Some("participant-fixture".into()),
            sent_at,
            direction: MessageDirection::Incoming,
            message_type: MessageType::Text,
            body_text: Some(body.into()),
            quoted_message_id: None,
            lifecycle: LifecycleState::Active,
            media: vec![],
            raw_type: "text".into(),
            raw_payload: json!({"text": body}),
            parser_version: "synthetic-fixture.v1".into(),
            collection_batch_id: batch_id,
        }],
        content_sha256: batch_hash.into(),
        retention: RetentionDirective {
            policy_id: None,
            expires_at: None,
            legal_hold: false,
        },
    };
    let export = create_export(
        "test-client",
        vec![batch],
        vec![ConversationV1 {
            conversation_id: "conversation-fixture".into(),
            display_name: Some("测试会话".into()),
            conversation_type: Some("direct".into()),
            participant_ids: vec!["participant-fixture".into()],
        }],
        vec![ParticipantV1 {
            participant_id: "participant-fixture".into(),
            display_name: Some("测试成员".into()),
            participant_kind: Some("employee".into()),
        }],
    )
    .unwrap();
    serde_json::to_vec(&export).unwrap()
}

#[tokio::test]
async fn global_search_pages_cjk_matches_and_keeps_message_locations() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    enable_super_admin(&app_state);
    let export: ClientExportV1 = serde_json::from_slice(&export_bytes(
        "我们讨论项目进度和验收结果",
        Uuid::new_v4(),
        "synthetic",
    ))
    .unwrap();
    let mut batch = export.batches[0].clone();
    let template = batch.messages[0].clone();
    batch.messages = (0..55)
        .map(|index| {
            let mut message = template.clone();
            message.stable_message_id = format!("search-{index:03}");
            message.source_message_id = format!("search-source-{index:03}");
            message.sent_at += TimeDelta::seconds(index / 3);
            message
        })
        .collect();
    let mut store = archive_store::ArchiveStore::open(&app_state.archive_path).unwrap();
    store.ingest_batch(&batch).unwrap();
    drop(store);
    for ascending in [false, true] {
        let mut ids = Vec::new();
        for offset in [0, 50] {
            let response = search_messages(
                State(app_state.clone()),
                authorized_headers(),
                Query(GlobalSearchQuery {
                    q: "项目进度".into(),
                    limit: Some(50),
                    offset: Some(offset),
                    sort: Some(if ascending { "asc" } else { "desc" }.into()),
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .0;
            assert_eq!(response.len(), if offset == 0 { 50 } else { 5 });
            for (index, result) in response.into_iter().enumerate() {
                assert_eq!(result.offset_in_conversation, Some(offset + index as u64));
                ids.push(result.message.message.stable_message_id);
            }
        }
        let mut expected: Vec<_> = (0..55).map(|index| format!("search-{index:03}")).collect();
        if !ascending {
            expected.reverse();
        }
        assert_eq!(ids, expected);
    }
}

#[tokio::test]
async fn rejects_missing_and_incorrect_tokens() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let missing = import_json(State(app_state.clone()), HeaderMap::new(), Body::from("{}"))
        .await
        .unwrap_err();
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);

    let mut wrong_headers = HeaderMap::new();
    wrong_headers.insert(
        "authorization",
        "Bearer 000000000000000000000000".parse().unwrap(),
    );
    let wrong = import_json(State(app_state), wrong_headers, Body::from("{}"))
        .await
        .unwrap_err();
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn local_collection_query_overrides_the_configured_media_mode() {
    let directory = TestDirectory::new();
    let mut app_state = state(&directory);
    app_state.enterprise_config.lock().unwrap().include_files = false;
    app_state.enterprise_config.lock().unwrap().include_images = false;
    let selected_modes = Arc::new(Mutex::new(Vec::new()));
    let captured_modes = Arc::clone(&selected_modes);
    let export: ClientExportV1 = serde_json::from_slice(&export_bytes(
        "本机消息",
        Uuid::new_v4(),
        "local-collection",
    ))
    .unwrap();
    app_state.local_collector = Some(Arc::new(
        move |include_media, data_redaction, _, source_root, reporter, _| {
            captured_modes
                .lock()
                .unwrap()
                .push((include_media, data_redaction, source_root));
            reporter(55, "解析消息", "正在解析测试消息。");
            Ok(export.clone())
        },
    ));

    let _ = collect_local(
        State(app_state.clone()),
        authorized_headers(),
        Query(LocalCollectionQuery {
            include_media: Some(true),
            data_redaction: Some(false),
            source_root: Some(r"D:\FixtureWXWork".to_owned()),
        }),
    )
    .await
    .unwrap();

    assert_eq!(
        *selected_modes.lock().unwrap(),
        vec![(true, false, Some(r"D:\FixtureWXWork".to_owned()))]
    );
    for override_value in [Some(true), None] {
        let _ = collect_local(
            State(app_state.clone()),
            authorized_headers(),
            Query(LocalCollectionQuery {
                include_media: Some(false),
                data_redaction: override_value,
                source_root: None,
            }),
        )
        .await
        .unwrap();
    }
    let configured_redaction = app_state.enterprise_config.lock().unwrap().data_redaction;
    assert_eq!(
        &selected_modes.lock().unwrap()[1..],
        &[(false, true, None), (false, configured_redaction, None)]
    );
    assert!(configured_redaction);
    let progress = app_state.local_collection_progress.lock().unwrap().clone();
    assert!(!progress.running);
    assert_eq!(progress.percent, 100);
    assert_eq!(progress.stage, "采集完成");
}

#[tokio::test]
async fn local_collection_failures_preserve_source_retry_and_release_the_run_lock() {
    let directory = TestDirectory::new();
    let mut app_state = state(&directory);
    for (message, expected_code) in [
        (
            "未发现可支持的本机企业微信数据，请确认客户端已登录。",
            "LOCAL_SOURCE_NOT_FOUND",
        ),
        ("读取授权失败。", "LOCAL_COLLECTION_FAILED"),
    ] {
        app_state.local_collector = Some(Arc::new(move |_, _, _, _, _, _| Err(message.into())));
        let error = collect_local(
            State(app_state.clone()),
            authorized_headers(),
            Query(LocalCollectionQuery {
                include_media: Some(true),
                data_redaction: Some(false),
                source_root: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.body.code, expected_code);
        assert!(
            !app_state
                .local_collection_running
                .load(std::sync::atomic::Ordering::Acquire)
        );
        let progress = app_state.local_collection_progress.lock().unwrap().clone();
        assert!(!progress.running);
        assert_eq!(progress.detail, message);
        let scheduled = run_local_collection_once(&app_state, true, None)
            .await
            .unwrap_err();
        assert_eq!(scheduled.body.code, expected_code);
    }
}

#[tokio::test]
async fn generated_collector_copies_the_configured_single_executable_template() {
    let directory = TestDirectory::new();
    let template = directory.0.join("enterprise-template.exe");
    std::fs::write(&template, b"single executable template").unwrap();
    let mut app_state = state(&directory);
    app_state.collector_template = Some(Arc::new(template));
    app_state
        .enterprise_config
        .lock()
        .unwrap()
        .organization_name = "测试企业".into();
    app_state
        .enterprise_config
        .lock()
        .unwrap()
        .collector_schedule = CollectionSchedule {
        mode: CollectionScheduleMode::Interval,
        interval_minutes: 45,
        daily_time: "02:00".into(),
    };

    let before = app_state.enterprise_config.lock().unwrap().clone();
    let Json(response) = generate_collector(State(app_state.clone()), authorized_headers())
        .await
        .unwrap();

    assert!(response.executable_generated);
    assert_eq!(response.key_id, before.key_id);
    assert!(
        response
            .file_name
            .starts_with(&format!("{}-", before.key_id))
    );
    assert!(response.file_name.ends_with(".exe"));
    #[cfg(target_os = "linux")]
    assert!(response.directory.is_empty());
    #[cfg(not(target_os = "linux"))]
    assert_eq!(
        response.directory,
        directory.0.join("collectors").display().to_string()
    );
    let artifact: serde_json::Value = serde_json::from_str(&response.artifact).unwrap();
    assert_eq!(artifact["keyId"], before.key_id);
    assert_eq!(artifact["publicKeyHex"], before.public_key_hex);
    assert_eq!(artifact["collectorLogLevel"], before.collector_log_level);
    assert_eq!(artifact["collectorSchedule"]["mode"], "interval");
    assert_eq!(artifact["collectorSchedule"]["intervalMinutes"], 45);
    let after = app_state.enterprise_config.lock().unwrap().clone();
    assert!(after.collectors.iter().any(|collector| {
        collector.collector_id == response.collector_id
            && collector.key_id == before.key_id
            && collector.file_name == response.file_name
            && collector.schedule.mode == CollectionScheduleMode::Interval
            && collector.private_key_protected_hex.is_empty()
    }));
    let executable = directory.0.join("collectors").join(&response.file_name);
    let executable_bytes = std::fs::read(&executable).unwrap();
    assert!(executable_bytes.starts_with(b"single executable template"));
    let embedded_config = archive_transfer::read_enterprise_collector_config(&executable).unwrap();
    assert_eq!(embedded_config, response.artifact.as_bytes());
    assert!(
        !directory
            .0
            .join("collectors")
            .join(format!("{}.wca-collector", response.file_name))
            .exists()
    );

    let Json(second) = generate_collector(State(app_state.clone()), authorized_headers())
        .await
        .unwrap();
    assert_ne!(second.file_name, response.file_name);
    let Json(list) = list_collectors(State(app_state), authorized_headers())
        .await
        .unwrap();
    assert_eq!(list.collectors.len(), 2);
    assert!(list.collectors.iter().all(|collector| {
        collector.schedule.mode == CollectionScheduleMode::Interval
            && collector.executable_available
    }));
}

#[tokio::test]
async fn regenerated_access_token_replaces_the_persisted_token_and_authentication_hash() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);

    let Json(response) = regenerate_access_token(State(app_state.clone()), authorized_headers())
        .await
        .unwrap();

    assert_eq!(response.access_token.len(), 64);
    assert!(authorize(&authorized_headers(), &app_state.token_sha256).is_err());
    let mut new_headers = HeaderMap::new();
    new_headers.insert(
        "authorization",
        format!("Bearer {}", response.access_token).parse().unwrap(),
    );
    assert!(authorize(&new_headers, &app_state.token_sha256).is_ok());
    assert!(app_state.access_token_path.is_file());
}

#[tokio::test]
async fn rotating_unused_enterprise_key_does_not_preserve_it() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let before = app_state.enterprise_config.lock().unwrap().clone();

    let Json(response) = rotate_enterprise_key(State(app_state.clone()), authorized_headers())
        .await
        .unwrap();
    let after = app_state.enterprise_config.lock().unwrap().clone();

    assert_ne!(response.key_id, before.key_id);
    assert_ne!(
        after.private_key_protected_hex,
        before.private_key_protected_hex
    );
    assert!(
        !after
            .key_history
            .iter()
            .any(|record| record.key_id == before.key_id)
    );
}

#[tokio::test]
async fn custom_enterprise_key_id_replaces_the_key_pair() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let before = app_state.enterprise_config.lock().unwrap().clone();
    let custom_key_id = "custom-enterprise-key-20260914".to_owned();

    let Json(response) = update_enterprise_config(
        State(app_state.clone()),
        authorized_headers(),
        Json(EnterpriseConfigRequest {
            organization_name: "测试企业".into(),
            collection_notice: DEFAULT_COLLECTION_NOTICE.into(),
            upload_url: default_upload_url(),
            key_id: Some(custom_key_id.clone()),
            include_media: false,
            data_redaction: false,
            offline_export_enabled: false,
            hidden_mode_enabled: false,
            server_log_level: default_log_level(),
            collector_log_level: default_collector_log_level(),
            super_admin_enabled: None,
            server_schedule: None,
            collector_schedule: None,
        }),
    )
    .await
    .unwrap();
    let after = app_state.enterprise_config.lock().unwrap().clone();

    assert_eq!(response.key_id, custom_key_id);
    assert_eq!(after.key_id, custom_key_id);
    assert_ne!(after.public_key_hex, before.public_key_hex);
    assert_ne!(
        after.private_key_protected_hex,
        before.private_key_protected_hex
    );
}

#[tokio::test]
async fn rotating_used_enterprise_key_preserves_it_for_existing_collectors() {
    let directory = TestDirectory::new();
    let template = directory.0.join("enterprise-template.exe");
    std::fs::write(&template, b"single executable template").unwrap();
    let mut app_state = state(&directory);
    app_state.collector_template = Some(Arc::new(template));
    app_state
        .enterprise_config
        .lock()
        .unwrap()
        .organization_name = "测试企业".into();
    let before = app_state.enterprise_config.lock().unwrap().clone();

    let Json(collector) = generate_collector(State(app_state.clone()), authorized_headers())
        .await
        .unwrap();
    let Json(response) = rotate_enterprise_key(State(app_state.clone()), authorized_headers())
        .await
        .unwrap();
    let after = app_state.enterprise_config.lock().unwrap().clone();

    assert_eq!(collector.key_id, before.key_id);
    assert_ne!(response.key_id, before.key_id);
    assert!(after.key_history.iter().any(|record| {
        record.key_id == before.key_id
            && record.private_key_protected_hex == before.private_key_protected_hex
    }));

    let artifact: serde_json::Value = serde_json::from_str(&collector.artifact).unwrap();
    let token = artifact["uploadToken"].as_str().unwrap();
    let pulse = serde_json::from_value(serde_json::json!({"currentConfigRevision":0})).unwrap();
    let Json(reply) = collector_heartbeat(
        State(app_state.clone()),
        AxumPath(collector.collector_id.clone()),
        ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 12345))),
        device_headers(token),
        Json(pulse),
    )
    .await
    .unwrap();
    let desired = reply.control.unwrap().config;
    assert_eq!(desired.key_id, before.key_id);
    assert!(desired.public_key_hex == before.public_key_hex);

    use archive_transfer::media_reuse::{EncryptedManifest, Manifest, MediaItem, SCHEMA};
    let media = b"synthetic repeated media";
    let hash = encode_hex(&Sha256::digest(media));
    std::fs::create_dir(directory.0.join("media")).unwrap();
    std::fs::write(directory.0.join("media").join(&hash), media).unwrap();
    let manifest = Manifest {
        schema: SCHEMA.into(),
        request_id: Uuid::new_v4(),
        items: vec![MediaItem {
            content_hash: hash,
            size_bytes: media.len() as u64,
        }],
    };
    let encrypted = enterprise_crypto::encrypt(
        &decode_hex(&desired.public_key_hex).unwrap(),
        &serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let Json(availability) = crate::collector_media::availability(
        State(app_state.clone()),
        device_headers(token),
        Json(EncryptedManifest {
            schema: SCHEMA.into(),
            wrapped_dek_hex: encode_hex(&encrypted.wrapped_dek),
            nonce_hex: encode_hex(&encrypted.nonce),
            ciphertext_hex: encode_hex(&encrypted.ciphertext),
            authentication_tag_hex: encode_hex(&encrypted.tag),
        }),
    )
    .await
    .unwrap();
    assert_eq!(availability.present, vec![0]);

    let plaintext = export_bytes("轮换后的历史密钥仍可解密", Uuid::new_v4(), "batch-history");
    let export: archive_domain::ClientExportV1 = serde_json::from_slice(&plaintext).unwrap();
    let encrypted =
        enterprise_crypto::encrypt(&decode_hex(&before.public_key_hex).unwrap(), &plaintext)
            .unwrap();
    let package = archive_transfer::create_enterprise_package(
        &export,
        &before.organization_id,
        &before.key_id,
        &encrypted.wrapped_dek,
        &encrypted.nonce,
        &encrypted.ciphertext,
        &encrypted.tag,
    )
    .unwrap();
    let Json(imported) =
        import_enterprise(State(app_state), authorized_headers(), Body::from(package))
            .await
            .unwrap();
    assert_eq!(imported.inserted, 1);
}

#[tokio::test]
async fn rejects_invalid_schema_and_modified_hash() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let bytes = export_bytes("原始内容", Uuid::new_v4(), "batch-a");

    let mut invalid_schema: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    invalid_schema["schema_version"] = json!("client-export.invalid");
    let schema_error = import_json(
        State(app_state.clone()),
        authorized_headers(),
        Body::from(serde_json::to_vec(&invalid_schema).unwrap()),
    )
    .await
    .unwrap_err();
    assert_eq!(schema_error.status, StatusCode::UNPROCESSABLE_ENTITY);

    let mut modified_hash: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    modified_hash["content_sha256"] = json!("00");
    let hash_error = import_json(
        State(app_state),
        authorized_headers(),
        Body::from(serde_json::to_vec(&modified_hash).unwrap()),
    )
    .await
    .unwrap_err();
    assert_eq!(hash_error.status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn repeated_import_is_idempotent() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let bytes = export_bytes("同一内容", Uuid::new_v4(), "batch-a");

    let first = import_json(
        State(app_state.clone()),
        authorized_headers(),
        Body::from(bytes.clone()),
    )
    .await
    .unwrap();
    assert_eq!(first.inserted, 1);
    let repeated = import_json(State(app_state), authorized_headers(), Body::from(bytes))
        .await
        .unwrap();
    assert_eq!(repeated.inserted, 0);
    assert_eq!(repeated.unchanged, 1);
    assert_eq!(repeated.revised, 0);
}

#[tokio::test]
async fn imports_share_a_slot_before_reading_bodies_and_release_it_after_failure() {
    use axum::body::Bytes;
    use std::time::Duration;
    use tokio::sync::oneshot;

    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let (entered, reading) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    let body = Body::from_stream(futures_util::stream::once(async move {
        let _ = entered.send(());
        let _ = wait.await;
        Ok::<_, std::io::Error>(Bytes::from_static(b"invalid encrypted package"))
    }));
    let first = tokio::spawn(import_enterprise(
        State(app_state.clone()),
        authorized_headers(),
        body,
    ));
    tokio::time::timeout(Duration::from_secs(5), reading)
        .await
        .unwrap()
        .unwrap();

    let (second_entered, mut second_reading) = oneshot::channel();
    let bytes = export_bytes("synthetic queued import", Uuid::new_v4(), "queued");
    let second_body = Body::from_stream(futures_util::stream::once(async move {
        let _ = second_entered.send(());
        Ok::<_, std::io::Error>(Bytes::from(bytes))
    }));
    let second = tokio::spawn(import_json(
        State(app_state.clone()),
        authorized_headers(),
        second_body,
    ));
    // Authentication and unrelated async work remain available while an
    // authenticated upload is holding the shared admission slot.
    let unauthorized = tokio::time::timeout(
        Duration::from_secs(1),
        import_json(State(app_state.clone()), HeaderMap::new(), Body::empty()),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(unauthorized.status, StatusCode::UNAUTHORIZED);
    tokio::task::yield_now().await;
    assert!(matches!(
        second_reading.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert_eq!(app_state.import_slots.available_permits(), 0);

    release.send(()).unwrap();
    assert_eq!(
        first.await.unwrap().unwrap_err().body.code,
        "INVALID_CLIENT_EXPORT"
    );
    let imported = tokio::time::timeout(Duration::from_secs(5), second)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(imported.inserted, 1);
    second_reading.await.unwrap();
    assert_eq!(app_state.import_slots.available_permits(), 1);
    assert_eq!(
        std::fs::read_dir(directory.0.join("imports"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn cancelling_a_receiving_import_cleans_partial_files_and_releases_its_slot() {
    for enterprise in [false, true] {
        let directory = TestDirectory::new();
        let app_state = state(&directory);
        let (entered, reading) = tokio::sync::oneshot::channel();
        let body = Body::from_stream(futures_util::stream::once(async move {
            let _ = entered.send(());
            std::future::pending::<Result<axum::body::Bytes, std::io::Error>>().await
        }));
        let import_state = app_state.clone();
        let task = tokio::spawn(async move {
            if enterprise {
                import_enterprise(State(import_state), authorized_headers(), body).await
            } else {
                import_json(State(import_state), authorized_headers(), body).await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), reading)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            std::fs::read_dir(directory.0.join("imports"))
                .unwrap()
                .count(),
            1
        );
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(app_state.import_slots.available_permits(), 1);
        assert_eq!(
            std::fs::read_dir(directory.0.join("imports"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[tokio::test]
async fn encrypted_import_keeps_integrity_checks_and_cleans_success_and_failure_files() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let bytes = export_bytes("synthetic encrypted import", Uuid::new_v4(), "encrypted");
    let export: ClientExportV1 = serde_json::from_slice(&bytes).unwrap();
    let config = app_state.enterprise_config.lock().unwrap().clone();
    let public_key = decode_hex(&config.public_key_hex).unwrap();
    let encrypted = enterprise_crypto::encrypt(&public_key, &bytes).unwrap();
    let package = archive_transfer::create_enterprise_package(
        &export,
        &config.organization_id,
        &config.key_id,
        &encrypted.wrapped_dek,
        &encrypted.nonce,
        &encrypted.ciphertext,
        &encrypted.tag,
    )
    .unwrap();
    let mut modified: serde_json::Value = serde_json::from_slice(&package).unwrap();
    modified["plaintext_sha256"] = json!("00");
    let error = import_enterprise(
        State(app_state.clone()),
        authorized_headers(),
        Body::from(serde_json::to_vec(&modified).unwrap()),
    )
    .await
    .unwrap_err();
    assert_eq!(error.body.code, "INVALID_CLIENT_EXPORT");
    let imported = import_enterprise(
        State(app_state.clone()),
        authorized_headers(),
        Body::from(package),
    )
    .await
    .unwrap();
    assert_eq!(imported.inserted, 1);
    assert_eq!(app_state.import_slots.available_permits(), 1);
    assert_eq!(
        std::fs::read_dir(directory.0.join("imports"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn rejects_conflicting_batch_identifier() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    let batch_id = Uuid::new_v4();
    let first = export_bytes("第一份内容", batch_id, "batch-a");
    let conflict = export_bytes("冲突内容", batch_id, "batch-b");
    let _ = import_json(
        State(app_state.clone()),
        authorized_headers(),
        Body::from(first),
    )
    .await
    .unwrap();
    let error = import_json(State(app_state), authorized_headers(), Body::from(conflict))
        .await
        .unwrap_err();
    assert_eq!(error.status, StatusCode::CONFLICT);
    assert_eq!(error.body.code, "BATCH_CONFLICT");
}

#[tokio::test]
async fn rejects_empty_and_oversized_bodies_without_partial_files() {
    let directory = TestDirectory::new();
    let empty = receive_json_with_limit(&directory.0, Body::empty(), 8)
        .await
        .unwrap_err();
    assert_eq!(empty.status, StatusCode::UNPROCESSABLE_ENTITY);
    let oversized = receive_json_with_limit(&directory.0, Body::from("123456789"), 8)
        .await
        .unwrap_err();
    assert_eq!(oversized.status, StatusCode::PAYLOAD_TOO_LARGE);
    let import_root = directory.0.join("imports");
    assert_eq!(std::fs::read_dir(import_root).unwrap().count(), 0);
}

#[tokio::test]
async fn creates_authenticated_server_export_file() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    enable_super_admin(&app_state);
    let bytes = export_bytes("服务端导出内容", Uuid::new_v4(), "batch-a");
    let _ = import_json(
        State(app_state.clone()),
        authorized_headers(),
        Body::from(bytes),
    )
    .await
    .unwrap();
    let result = create_export_job(
        State(app_state),
        authorized_headers(),
        Json(ExportRequest {
            scope: ExportScope::EntireArchive,
            format: ExportFormat::Json,
            conversation_id: None,
            conversation_ids: Vec::new(),
            start_date: None,
            end_date: None,
            participant_id: None,
            text: None,
            message_type: None,
            media_only: None,
            data_redaction: false,
            simplify: false,
            pretty: false,
            conversation_order: ExportOrder::Descending,
            message_order: ExportOrder::Descending,
        }),
    )
    .await
    .unwrap();
    assert_eq!(result.message_count, 1);
    assert!(
        directory
            .0
            .join("exports")
            .join(&result.file_name)
            .is_file()
    );
    assert_eq!(
        std::path::Path::new(&result.file_name)
            .extension()
            .and_then(|value| value.to_str()),
        Some("json")
    );
    assert!(
        !directory
            .0
            .join("exports")
            .join("checksums.sha256")
            .exists()
    );
    assert!(!result.manifest_sha256.is_empty());
}

#[test]
fn concurrent_media_persistence_is_idempotent() {
    let directory = TestDirectory::new();
    let bytes = b"shared media";
    let blob = MediaBlobV1 {
        content_hash: encode_hex(&Sha256::digest(bytes)),
        original_name: Some("shared.bin".into()),
        mime_type: Some("application/octet-stream".into()),
        size_bytes: bytes.len() as u64,
        content_hex: encode_hex(bytes),
    };
    let root = Arc::new(directory.0.clone());
    let barrier = Arc::new(std::sync::Barrier::new(8));
    let workers = (0..8)
        .map(|_| {
            let root = Arc::clone(&root);
            let barrier = Arc::clone(&barrier);
            let blob = blob.clone();
            std::thread::spawn(move || {
                barrier.wait();
                persist_media_blobs(&root, &[blob])
            })
        })
        .collect::<Vec<_>>();
    for worker in workers {
        worker.join().unwrap().unwrap();
    }
    assert_eq!(
        std::fs::read(directory.0.join("media").join(&blob.content_hash)).unwrap(),
        bytes
    );
    assert_eq!(
        std::fs::read_dir(directory.0.join("media"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn chunked_media_validates_boundaries_and_cleans_late_corruption() {
    let directory = TestDirectory::new();
    for size in [0, 1, 65_535, 65_536, 65_537, 131_073] {
        let bytes = (0..size).map(|index| index as u8).collect::<Vec<_>>();
        let blob = MediaBlobV1 {
            content_hash: encode_hex(&Sha256::digest(&bytes)),
            original_name: Some("synthetic.bin".into()),
            mime_type: None,
            size_bytes: size as u64,
            content_hex: encode_hex(&bytes),
        };
        persist_media_blobs(&directory.0, std::slice::from_ref(&blob)).unwrap();
        let target = directory.0.join("media").join(&blob.content_hash);
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        // Even an existing hash must not let a malformed incoming blob bypass validation.
        if size > 0 {
            let mut invalid = blob.clone();
            invalid
                .content_hex
                .replace_range(invalid.content_hex.len() - 2.., "zz");
            assert_eq!(
                persist_media_blobs(&directory.0, &[invalid])
                    .unwrap_err()
                    .body
                    .code,
                "INVALID_CLIENT_EXPORT"
            );
            assert_eq!(std::fs::read(target).unwrap(), bytes);
        }
    }
    let bytes = vec![42_u8; 131_073];
    let mut blob = MediaBlobV1 {
        content_hash: encode_hex(&Sha256::digest(&bytes)),
        original_name: Some("synthetic.bin".into()),
        mime_type: None,
        size_bytes: bytes.len() as u64,
        content_hex: encode_hex(&bytes),
    };
    let target = directory.0.join("media").join(&blob.content_hash);
    blob.content_hex
        .replace_range(blob.content_hex.len() - 2.., "zz");
    assert!(persist_media_blobs(&directory.0, std::slice::from_ref(&blob)).is_err());
    assert!(!target.exists());
    blob.content_hex = encode_hex(&bytes);
    blob.content_hex
        .replace_range(blob.content_hex.len() - 2.., "00");
    assert!(persist_media_blobs(&directory.0, std::slice::from_ref(&blob)).is_err());
    assert!(!target.exists());
    blob.content_hex.pop();
    assert!(persist_media_blobs(&directory.0, &[blob]).is_err());
    assert!(
        std::fs::read_dir(directory.0.join("media"))
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".partial"))
    );
}

#[tokio::test]
async fn export_options_reach_both_writers_and_keep_full_json_importable() {
    let directory = TestDirectory::new();
    let mut app_state = state(&directory);
    enable_super_admin(&app_state);
    let bytes = export_bytes("普通消息\n第二行", Uuid::new_v4(), "fixture");
    let export: ClientExportV1 = serde_json::from_slice(&bytes).unwrap();
    let selected_roots = Arc::new(Mutex::new(Vec::new()));
    let captured_roots = Arc::clone(&selected_roots);
    app_state.local_collector = Some(Arc::new(move |_, _, _, source_root, _, _| {
        captured_roots.lock().unwrap().push(source_root);
        let mut snapshot = export.clone();
        snapshot.export_id = Uuid::new_v4();
        Ok(snapshot)
    }));
    let _ = import_json(
        State(app_state.clone()),
        authorized_headers(),
        Body::from(bytes),
    )
    .await
    .unwrap();
    for simplify in [false, true] {
        for pretty in [false, true] {
            for local in [false, true] {
                let mut payload = json!({"scope": "entire_archive", "format": "json", "simplify": simplify, "pretty": pretty});
                if local {
                    payload["sourceRoot"] = json!(r"D:\FixtureWXWork");
                }
                let response = if local {
                    create_local_export(
                        State(app_state.clone()),
                        authorized_headers(),
                        Json(serde_json::from_value(payload).unwrap()),
                    )
                    .await
                    .unwrap()
                } else {
                    create_export_job(
                        State(app_state.clone()),
                        authorized_headers(),
                        Json(serde_json::from_value(payload).unwrap()),
                    )
                    .await
                    .unwrap()
                };
                let path = directory.0.join("exports").join(&response.file_name);
                let text = std::fs::read_to_string(&path).unwrap();
                assert_eq!(text.contains('\n'), pretty);
                assert_eq!(response.message_count, 1);
                let document: serde_json::Value = serde_json::from_str(&text).unwrap();
                if simplify {
                    let conversation = &document["conversations"][0];
                    assert_eq!(conversation["conversation"], "测试会话");
                    assert_eq!(conversation["messages"][0]["sender"], "测试成员");
                    assert_eq!(conversation["messages"][0]["content"], "普通消息\n第二行");
                    assert!(!text.contains("participant-fixture"));
                    assert!(!text.contains("raw_payload"));
                    assert!(!text.contains("participants"));
                } else {
                    assert_eq!(read_json(&path).unwrap().message_count, 1);
                    assert_eq!(
                        document["conversations"][0]["conversation_id"],
                        "conversation-fixture"
                    );
                    assert_eq!(
                        document["conversations"][0]["messages"][0]["stable_message_id"],
                        "stable-message-1"
                    );
                }
            }
        }
    }
    assert_eq!(
        *selected_roots.lock().unwrap(),
        vec![Some(r"D:\FixtureWXWork".to_owned()); 4]
    );
}

#[test]
fn legacy_export_requests_default_to_full_compact_output() {
    let local: LocalExportRequest = serde_json::from_value(json!({"format":"json"})).unwrap();
    let server: ExportRequest =
        serde_json::from_value(json!({"scope":"entire_archive", "format":"json"})).unwrap();
    assert!(!local.simplify && !local.pretty && !server.simplify && !server.pretty);
}

#[tokio::test]
async fn complete_server_json_roundtrips_filtered_batches_directory_and_precise_messages() {
    let directory = TestDirectory::new();
    let app_state = state(&directory);
    enable_super_admin(&app_state);
    let original: ClientExportV1 =
        serde_json::from_slice(&export_bytes("合成记录", Uuid::new_v4(), "original-batch"))
            .unwrap();
    let mut batch = original.batches[0].clone();
    let template = batch.messages[0].clone();
    batch.retention.legal_hold = true;
    batch.messages = (0..4205)
        .map(|i| {
            let mut m = template.clone();
            m.stable_message_id = format!("roundtrip-{i:05}");
            m.source_message_id = m.stable_message_id.clone();
            m.conversation_id = if i % 2 == 0 {
                "conversation-fixture"
            } else {
                "other-conversation"
            }
            .into();
            m.sent_at += TimeDelta::microseconds(i);
            m.raw_payload =
                json!({"local_path": r"D:\SyntheticFixture\file.txt", "text": "合成记录"});
            if i == 0 {
                m.body_text = Some("账号密码：synthetic-credential-for-test".into());
            }
            if i == 1 {
                m.media.push(archive_domain::MediaRefV1 {
                    content_hash: None,
                    original_name: Some("missing.txt".into()),
                    mime_type: Some("text/plain".into()),
                    size_bytes: None,
                    source_locator: "synthetic".into(),
                    integrity: archive_domain::MediaIntegrity::Missing,
                    missing_reason: Some("synthetic missing".into()),
                    manual_supplement: None,
                });
            }
            m
        })
        .collect();
    let mut conversations = original.conversations.clone();
    conversations[0]
        .participant_ids
        .push("silent-member".into());
    conversations.push(ConversationV1 {
        conversation_id: "other-conversation".into(),
        display_name: Some("另一个合成会话".into()),
        conversation_type: Some("group".into()),
        participant_ids: vec!["participant-fixture".into()],
    });
    let mut participants = original.participants;
    participants.push(ParticipantV1 {
        participant_id: "silent-member".into(),
        display_name: Some("未发言成员".into()),
        participant_kind: Some("employee".into()),
    });
    let export =
        create_export("fixture", vec![batch.clone()], conversations, participants).unwrap();
    let _ = import_json(
        State(app_state.clone()),
        authorized_headers(),
        Body::from(serde_json::to_vec(&export).unwrap()),
    )
    .await
    .unwrap();
    let mut revision = batch.clone();
    revision.batch_id = Uuid::new_v4();
    revision.content_sha256 = "revision-batch".into();
    revision.messages = vec![export.batches[0].messages[2].clone()];
    revision.messages[0].collection_batch_id = revision.batch_id;
    revision.messages[0].body_text = Some("合成修订记录".into());
    let update = create_export(
        "fixture",
        vec![revision.clone()],
        export.conversations.clone(),
        export.participants.clone(),
    )
    .unwrap();
    let _ = import_json(
        State(app_state.clone()),
        authorized_headers(),
        Body::from(serde_json::to_vec(&update).unwrap()),
    )
    .await
    .unwrap();
    for (scope, pretty, order, redaction) in [
        ("entire_archive", false, "ascending", false),
        ("current_conversation", true, "descending", false),
        ("current_filter", false, "ascending", false),
        ("selected_conversations", true, "descending", false),
        ("date_range", false, "ascending", true),
    ] {
        let request = json!({"scope":scope,"format":"json","simplify":false,"pretty":pretty,"dataRedaction":redaction,"messageOrder":order,"conversationId":"conversation-fixture","conversationIds":["other-conversation"],"participantId":"participant-fixture","text":if scope=="current_filter" {"修订"} else {""},"startDate":"2026-01-02","endDate":"2026-01-02"});
        let response = create_export_job(
            State(app_state.clone()),
            authorized_headers(),
            Json(serde_json::from_value(request).unwrap()),
        )
        .await
        .unwrap();
        let path = directory.0.join("exports").join(&response.file_name);
        let imported = read_json(&path).unwrap();
        let expected = match scope {
            "current_conversation" => 2103,
            "current_filter" => 1,
            "selected_conversations" => 2102,
            _ => 4205,
        };
        assert_eq!(imported.message_count, expected);
        assert_eq!(imported.message_count, response.message_count);
        assert!(imported.batches.iter().all(|b| b.retention.legal_hold
            && b.employee_notice == batch.employee_notice
            && b.cursor_after == batch.cursor_after));
        if scope != "selected_conversations" {
            assert!(
                imported
                    .participants
                    .iter()
                    .any(|p| p.participant_id == "silent-member"
                        && p.display_name.as_deref() == Some("未发言成员"))
            );
        }
        let document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            document["conversations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["messages"].as_array().unwrap().len() as u64)
                .sum::<u64>(),
            expected
        );
        for c in document["conversations"].as_array().unwrap() {
            let messages = c["messages"].as_array().unwrap();
            assert!(messages.windows(2).all(|pair| {
                let a = DateTime::parse_from_rfc3339(pair[0]["sent_at"].as_str().unwrap()).unwrap();
                let b = DateTime::parse_from_rfc3339(pair[1]["sent_at"].as_str().unwrap()).unwrap();
                if order == "ascending" { a <= b } else { a >= b }
            }));
        }
        let fresh = TestDirectory::new();
        let fresh_state = state(&fresh);
        let bytes = std::fs::read(&path).unwrap();
        let loaded = import_json(
            State(fresh_state.clone()),
            authorized_headers(),
            Body::from(bytes.clone()),
        )
        .await
        .unwrap();
        assert_eq!(loaded.inserted, expected);
        let duplicate = import_json(
            State(fresh_state),
            authorized_headers(),
            Body::from(bytes.clone()),
        )
        .await
        .unwrap();
        assert_eq!(duplicate.unchanged, expected);
        assert_eq!(duplicate.revised, 0);
        if !redaction {
            let unchanged = import_json(
                State(app_state.clone()),
                authorized_headers(),
                Body::from(bytes),
            )
            .await
            .unwrap();
            assert_eq!(
                (unchanged.inserted, unchanged.unchanged, unchanged.revised),
                (0, expected, 0)
            );
        } else {
            assert!(
                !String::from_utf8(bytes)
                    .unwrap()
                    .contains("synthetic-credential-for-test")
            );
        }
        let mut tampered = document;
        tampered["batches"][0]["messages"][0]["body_text"] = json!("tampered");
        assert!(
            archive_transfer::read_json_slice(&serde_json::to_vec(&tampered).unwrap()).is_err()
        );
        assert!(
            !std::fs::read_dir(directory.0.join("exports"))
                .unwrap()
                .any(|p| p
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|e| e == "partial"))
        );
    }
}

#[test]
fn complete_server_json_cleans_cancelled_streams_and_preserves_existing_files() {
    let directory = TestDirectory::new();
    let path = directory.0.join("archive.db");
    let mut store = ArchiveStore::open(&path).unwrap();
    let mut export: ClientExportV1 =
        serde_json::from_slice(&export_bytes("取消测试", Uuid::new_v4(), "cancel-batch")).unwrap();
    let template = export.batches[0].messages[0].clone();
    export.batches[0].messages = (0..300)
        .map(|i| {
            let mut m = template.clone();
            m.source_message_id = format!("cancel-{i}");
            m.stable_message_id = m.source_message_id.clone();
            m
        })
        .collect();
    store.ingest_batch(&export.batches[0]).unwrap();
    store
        .upsert_directory(&export.conversations, &export.participants)
        .unwrap();
    let source = ArchiveExportSource::new(&store, ArchiveExportOptions::default()).unwrap();
    let output = directory.0.join("out");
    std::fs::create_dir(&output).unwrap();
    let target = output.join("archive.json");
    for cancel_stage in ["writing", "finalizing"] {
        let cancelled = AtomicBool::new(false);
        let result = crate::service::export_importable_json(
            &store,
            &source,
            &target,
            false,
            &cancelled,
            &mut |_, _, stage| {
                if stage == cancel_stage {
                    cancelled.store(true, std::sync::atomic::Ordering::Release);
                }
            },
        );
        assert!(matches!(
            result,
            Err(archive_export::ExportError::Cancelled)
        ));
        assert_eq!(std::fs::read_dir(&output).unwrap().count(), 0);
    }
    let partial = output.join("archive.json.partial");
    std::fs::write(&partial, b"other writer").unwrap();
    assert!(
        crate::service::export_importable_json(
            &store,
            &source,
            &target,
            false,
            &AtomicBool::new(false),
            &mut |_, _, _| {}
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&partial).unwrap(), b"other writer");
    std::fs::remove_file(partial).unwrap();
    std::fs::write(&target, b"completed file").unwrap();
    assert!(matches!(
        crate::service::export_importable_json(
            &store,
            &source,
            &target,
            false,
            &AtomicBool::new(false),
            &mut |_, _, _| {}
        ),
        Err(archive_export::ExportError::TargetExists)
    ));
    assert_eq!(std::fs::read(target).unwrap(), b"completed file");
    assert_eq!(std::fs::read_dir(output).unwrap().count(), 1);
}

#[test]
fn archive_streaming_preserves_filtered_formats_orders_redaction_and_snapshot() {
    use archive_domain::{MediaIntegrity, MediaRefV1};
    use archive_export::{ExportPackage, ExportSource, export_package, export_streamed};
    use archive_store::{ArchiveStore, MessageQuery};
    let directory = TestDirectory::new();
    let path = directory.0.join("stream.db");
    let mut writer = ArchiveStore::open(&path).unwrap();
    let export: ClientExportV1 = serde_json::from_slice(&export_bytes(
        "needle 密码 secret-456",
        Uuid::new_v4(),
        "fixture",
    ))
    .unwrap();
    let mut batch = export.batches[0].clone();
    let template = batch.messages[0].clone();
    batch.messages = (0..9)
        .map(|index| {
            let mut message = template.clone();
            message.stable_message_id = format!("stable-{index:02}");
            message.source_message_id = format!("source-{index:02}");
            message.conversation_id = match index {
                0..=3 => "a",
                4..=7 => "b",
                _ => "announcement-only",
            }
            .into();
            message.sent_at += TimeDelta::seconds(index / 2);
            if index == 3 || index >= 7 {
                message.raw_type = "group_announcement".into();
            }
            if index % 2 == 0 {
                message.media.push(MediaRefV1 {
                    content_hash: None,
                    original_name: Some("@<attachment>.txt".into()),
                    mime_type: None,
                    size_bytes: None,
                    source_locator: "synthetic".into(),
                    integrity: MediaIntegrity::Missing,
                    missing_reason: Some("synthetic missing media".into()),
                    manual_supplement: None,
                });
            }
            message
        })
        .collect();
    writer.ingest_batch(&batch).unwrap();
    {
        let mut moved = batch.clone();
        moved.batch_id = Uuid::new_v4();
        moved.messages.truncate(1);
        moved.messages[0].collection_batch_id = moved.batch_id;
        moved.messages[0].conversation_id = "b".into();
        writer.ingest_batch(&moved).unwrap();
        let reader = ArchiveStore::open_read_only(&path).unwrap();
        let source = ArchiveExportSource::new(
            &reader,
            ArchiveExportOptions {
                query: MessageQuery {
                    conversation_id: Some("a".into()),
                    ..Default::default()
                },
                conversation_ids: vec!["a".into(), "b".into(), "announcement-only".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let mut count = 0;
        source
            .visit_conversations(&mut |id| {
                source.visit_messages(id, &mut |message| {
                    assert_eq!(message.conversation_id, id);
                    count += 1;
                    Ok(())
                })
            })
            .unwrap();
        assert_eq!(count, 9);
    }
    // Older revisions can update payloads without changing indexed columns.
    // Export must preserve decoded grouping and nanosecond ordering anyway.
    let mut revised = batch.clone();
    revised.batch_id = Uuid::new_v4();
    revised.messages.truncate(4);
    for message in &mut revised.messages {
        message.collection_batch_id = revised.batch_id;
    }
    revised.messages[0].conversation_id = "b".into();
    revised.messages[0].sent_at += TimeDelta::seconds(2) + TimeDelta::nanoseconds(7);
    revised.messages[1].sent_at = "2016-12-31T23:59:60Z".parse().unwrap();
    revised.messages[2].sent_at = template.sent_at + TimeDelta::nanoseconds(1);
    revised.messages[3].sent_at = "2016-12-31T23:59:59.999999999Z".parse().unwrap();
    writer.ingest_batch(&revised).unwrap();
    let names: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::from([
        ("a".into(), "=会话 A".into()),
        ("b".into(), "会话 B".into()),
    ]);
    let conversations = names
        .iter()
        .map(|(id, name)| {
            let mut conversation = export.conversations[0].clone();
            conversation.conversation_id = id.clone();
            conversation.display_name = Some(name.clone());
            conversation
        })
        .collect::<Vec<_>>();
    writer
        .upsert_directory(&conversations, &export.participants)
        .unwrap();
    let reader = ArchiveStore::open_read_only(&path).unwrap();
    for format in [
        ExportFormat::Json,
        ExportFormat::Csv,
        ExportFormat::Html,
        ExportFormat::Md,
    ] {
        for simplify in [false, true] {
            for pretty in [false, true] {
                for conversation_ascending in [false, true] {
                    for message_ascending in [false, true] {
                        let query = MessageQuery {
                            text: Some("needle".into()),
                            participant_id: template.sender_id.clone(),
                            starts_at: Some(template.sent_at),
                            ends_at: Some(template.sent_at + TimeDelta::seconds(3)),
                            media_only: pretty,
                            limit: 50_000,
                            sort_ascending: message_ascending,
                            ..Default::default()
                        };
                        let source = ArchiveExportSource::new(
                            &reader,
                            ArchiveExportOptions {
                                query: query.clone(),
                                conversation_ids: vec!["a".into(), "b".into(), "a".into()],
                                simplify,
                                pretty,
                                data_redaction: true,
                                conversation_order_ascending: conversation_ascending,
                            },
                        )
                        .unwrap();
                        let mut messages = reader.query_messages(&query).unwrap();
                        messages.retain(|message| {
                            message.conversation_id == "a" || message.conversation_id == "b"
                        });
                        redact_sensitive_messages(&mut messages);
                        let media = messages
                            .iter()
                            .flat_map(|message| &message.media)
                            .map(|item| archive_export::ExportMedia {
                                content_sha256: item.content_hash.clone(),
                                original_name: item.original_name.clone(),
                                mime_type: item.mime_type.clone(),
                                size_bytes: item.size_bytes,
                                source_path: None,
                                integrity: item.integrity.clone(),
                                missing_reason: item.missing_reason.clone(),
                            })
                            .collect();
                        let participants = export
                            .participants
                            .iter()
                            .map(|item| archive_export::ExportParticipant {
                                participant_id: item.participant_id.clone(),
                                display_name: if simplify || pretty {
                                    item.display_name.clone()
                                } else {
                                    None
                                },
                                participant_kind: None,
                            })
                            .collect();
                        let package = ExportPackage {
                            archive_id: "synthetic".into(),
                            scope: ExportScope::SelectedConversations,
                            format,
                            messages,
                            participants,
                            media,
                            conversation_names: names.clone(),
                            simplify,
                            pretty,
                            generated_at: template.sent_at,
                            conversation_order_ascending: conversation_ascending,
                            message_order_ascending: message_ascending,
                        };
                        let reference = directory.0.join("reference");
                        let stream = directory.0.join("stream");
                        let original =
                            export_package(&package, &reference, &AtomicBool::new(false)).unwrap();
                        let actual =
                            export_streamed(&package, &source, &stream, &AtomicBool::new(false))
                                .unwrap();
                        assert_eq!(actual.message_count, original.message_count);
                        assert_eq!(actual.manifest_sha256, original.manifest_sha256);
                        assert_eq!(
                            std::fs::read(&reference).unwrap(),
                            std::fs::read(&stream).unwrap()
                        );
                        assert!(
                            !std::fs::read_to_string(&stream)
                                .unwrap()
                                .contains("secret-456")
                        );
                        std::fs::remove_file(reference).unwrap();
                        std::fs::remove_file(stream).unwrap();
                    }
                }
            }
        }
    }
    let source = ArchiveExportSource::new(&reader, ArchiveExportOptions::default()).unwrap();
    let initial_count = source.statistics().message_count;
    let mut added = export.batches[0].clone();
    added.batch_id = Uuid::new_v4();
    added.messages[0].collection_batch_id = added.batch_id;
    added.messages[0].stable_message_id = "added".into();
    added.messages[0].source_message_id = "added".into();
    writer.ingest_batch(&added).unwrap();
    let mut count = 0;
    source
        .visit_conversations(&mut |id| {
            source.visit_messages(id, &mut |_| {
                count += 1;
                Ok(())
            })
        })
        .unwrap();
    assert_eq!(count, initial_count);
    drop(source);
    assert_eq!(reader.message_count().unwrap(), initial_count + 1);
    let empty_source = ArchiveExportSource::new(
        &reader,
        ArchiveExportOptions {
            conversation_ids: vec!["not-present".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(empty_source.statistics().message_count, 0);
}

#[test]
fn data_redaction_removes_plaintext_values() {
    let export: archive_domain::ClientExportV1 = serde_json::from_slice(&export_bytes(
        "账号 admin 密码 secret",
        Uuid::new_v4(),
        "fixture",
    ))
    .unwrap();
    let mut messages = export.batches[0].messages.clone();
    messages[0].raw_payload = serde_json::json!({"password": "secret-456"});
    redact_sensitive_messages(&mut messages);

    assert_eq!(
        messages[0].body_text.as_deref(),
        Some("账号 admin 密码 [敏感数据已脱敏]")
    );
    assert!(!serde_json::to_string(&messages).unwrap().contains("secret"));
}

#[test]
fn streamed_redaction_keeps_previous_message_context_even_when_hidden() {
    use archive_export::{ExportSource, ExportStatistics};
    use archive_store::{ArchiveStore, MessageQuery};
    let directory = TestDirectory::new();
    let mut store = ArchiveStore::open(&directory.0.join("redaction.db")).unwrap();
    let export: ClientExportV1 =
        serde_json::from_slice(&export_bytes("账号密码如下", Uuid::new_v4(), "fixture")).unwrap();
    let mut batch = export.batches[0].clone();
    batch.messages[0].raw_type = "group_announcement".into();
    let mut next = batch.messages[0].clone();
    next.stable_message_id = "credentials".into();
    next.source_message_id = "credentials".into();
    next.raw_type = "text".into();
    next.sent_at += TimeDelta::seconds(7);
    next.body_text = Some("adminuser跟SafePass-123".into());
    next.raw_payload = json!({"content": "adminuser跟SafePass-123", "value": "adminuser"});
    batch.messages.push(next);
    store.ingest_batch(&batch).unwrap();
    let mut expected = batch.messages.clone();
    redact_sensitive_messages(&mut expected);
    assert!(
        !expected[1]
            .body_text
            .as_ref()
            .unwrap()
            .contains("adminuser")
    );
    for ascending in [false, true] {
        let source = ArchiveExportSource::new(
            &store,
            ArchiveExportOptions {
                query: MessageQuery {
                    sort_ascending: ascending,
                    ..Default::default()
                },
                simplify: true,
                data_redaction: true,
                ..Default::default()
            },
        )
        .unwrap();
        let ExportStatistics { message_count, .. } = source.statistics();
        assert_eq!(message_count, 1);
        let mut actual = Vec::new();
        source
            .visit_conversations(&mut |id| {
                source.visit_messages(id, &mut |message| {
                    actual.push(message.clone());
                    Ok(())
                })
            })
            .unwrap();
        assert_eq!(actual, vec![expected[1].clone()]);
    }
}

fn device_headers(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    headers
}

#[tokio::test]
async fn generated_collector_heartbeat_update_and_revoke_flow() {
    let directory = TestDirectory::new();
    let template = directory.0.join("collector-template.exe");
    std::fs::write(&template, b"collector").unwrap();
    let mut app_state = state(&directory);
    app_state.collector_template = Some(Arc::new(template));
    {
        let mut config = app_state.enterprise_config.lock().unwrap();
        config.organization_name = "测试组织".into();
        config.upload_url = "http://127.0.0.1:9812".into();
        config.collector_schedule = CollectionSchedule {
            mode: CollectionScheduleMode::Interval,
            interval_minutes: 30,
            daily_time: "02:00".into(),
        };
    }

    let generated = generate_collector(State(app_state.clone()), authorized_headers())
        .await
        .unwrap()
        .0;
    let enrollment: serde_json::Value = serde_json::from_str(&generated.artifact).unwrap();
    let collector_id = enrollment["collectorId"].as_str().unwrap().to_owned();
    let device_token = enrollment["uploadToken"].as_str().unwrap().to_owned();
    assert_eq!(enrollment["configRevision"], 1);
    let before_connection = collection_target_response(
        &app_state.enterprise_config.lock().unwrap(),
        &directory.0,
        Local::now(),
    );
    assert_eq!(before_connection.targets.len(), 1);

    let signature = decode_hex(enrollment["signatureHex"].as_str().unwrap()).unwrap();
    let signing_public = decode_hex(
        &app_state
            .enterprise_config
            .lock()
            .unwrap()
            .signing_public_key_hex,
    )
    .unwrap();
    let record = app_state
        .enterprise_config
        .lock()
        .unwrap()
        .collectors
        .iter()
        .find(|collector| collector.collector_id == collector_id)
        .unwrap()
        .clone();
    let desired =
        collector_desired_config(&app_state.enterprise_config.lock().unwrap(), &record).unwrap();
    let signed_payload = serde_json::to_vec(&json!({
        "schemaVersion": "collector-control.v1",
        "configRevision": enrollment["configRevision"],
        "expiresAt": enrollment["configExpiresAt"],
        "config": desired,
    }))
    .unwrap();
    enterprise_crypto::verify(&signing_public, &signed_payload, &signature).unwrap();

    let heartbeat = collector_heartbeat(
        State(app_state.clone()),
        AxumPath(collector_id.clone()),
        ConnectInfo(SocketAddr::from(([192, 0, 2, 10], 42310))),
        device_headers(&device_token),
        Json(CollectorHeartbeatRequest {
            update_capable: false,
            software_update_error: None,
            client_version: Some("1.2.4".into()),
            current_config_revision: Some(0),
            last_applied_revision: Some(0),
            last_run_at: Some("2026-09-23T01:00:00Z".into()),
            last_success_at: Some("2026-09-23T01:01:00Z".into()),
            last_error: None,
            last_manual_collection_request_id: None,
            diagnostics: Vec::new(),
        }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(heartbeat.status, "ok");
    assert_eq!(heartbeat.control.unwrap().config_revision, 1);
    let after_connection = collection_target_response(
        &app_state.enterprise_config.lock().unwrap(),
        &directory.0,
        Local::now(),
    );
    assert_eq!(after_connection.targets.len(), 2);
    assert_eq!(
        after_connection.targets[1].plans[0].last_run_at.as_deref(),
        Some("2026-09-23T01:00:00Z")
    );
    assert_eq!(
        after_connection.targets[1].plans[0]
            .last_upload_at
            .as_deref(),
        Some("2026-09-23T01:01:00Z")
    );
    assert_eq!(
        after_connection.targets[1].client_ip.as_deref(),
        Some("192.0.2.10")
    );

    let update = update_collector(
        State(app_state.clone()),
        AxumPath(collector_id.clone()),
        authorized_headers(),
        Json(CollectorUpdateRequest {
            display_name: "已停用采集端".into(),
            enabled: false,
            include_media: true,
            data_redaction: true,
            offline_export_enabled: true,
            hidden_mode_enabled: false,
            collector_log_level: default_collector_log_level(),
            collection_notice: "测试告知".into(),
            schedule: CollectionSchedule {
                mode: CollectionScheduleMode::Daily,
                interval_minutes: 60,
                daily_time: "03:30".into(),
            },
        }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(update["config"]["configRevision"], 2);
    assert_eq!(update["config"]["enabled"], false);

    let disabled_heartbeat = collector_heartbeat(
        State(app_state.clone()),
        AxumPath(collector_id.clone()),
        ConnectInfo(SocketAddr::from(([192, 0, 2, 10], 42311))),
        device_headers(&device_token),
        Json(CollectorHeartbeatRequest {
            update_capable: false,
            software_update_error: None,
            client_version: Some("1.2.4".into()),
            current_config_revision: Some(1),
            last_applied_revision: Some(1),
            last_run_at: None,
            last_success_at: None,
            last_error: Some("test_error".into()),
            last_manual_collection_request_id: None,
            diagnostics: Vec::new(),
        }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(disabled_heartbeat.status, "disabled");
    assert_eq!(disabled_heartbeat.control.unwrap().config_revision, 2);
    assert!(
        authorize_enterprise_upload(
            &device_headers(&device_token),
            &app_state.token_sha256,
            &app_state.enterprise_config,
        )
        .is_err()
    );

    let reenabled = update_collector(
        State(app_state.clone()),
        AxumPath(collector_id.clone()),
        authorized_headers(),
        Json(CollectorUpdateRequest {
            display_name: "重新启用采集端".into(),
            enabled: true,
            include_media: false,
            data_redaction: true,
            offline_export_enabled: false,
            hidden_mode_enabled: false,
            collector_log_level: default_collector_log_level(),
            collection_notice: "测试告知".into(),
            schedule: CollectionSchedule {
                mode: CollectionScheduleMode::Interval,
                interval_minutes: 15,
                daily_time: "03:30".into(),
            },
        }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(reenabled["config"]["configRevision"], 3);
    assert!(
        authorize_enterprise_upload(
            &device_headers(&device_token),
            &app_state.token_sha256,
            &app_state.enterprise_config,
        )
        .is_ok()
    );

    let queued = request_collector_collection(
        State(app_state.clone()),
        AxumPath(collector_id.clone()),
        authorized_headers(),
    )
    .await
    .unwrap()
    .0;
    let request_id = queued["requestId"].as_str().unwrap().to_owned();
    assert_eq!(queued["queued"], true);
    let requested = collector_heartbeat(
        State(app_state.clone()),
        AxumPath(collector_id.clone()),
        ConnectInfo(SocketAddr::from(([192, 0, 2, 10], 42312))),
        device_headers(&device_token),
        Json(CollectorHeartbeatRequest {
            update_capable: false,
            software_update_error: None,
            client_version: Some("0.0.5".into()),
            current_config_revision: Some(3),
            last_applied_revision: Some(3),
            last_run_at: None,
            last_success_at: None,
            last_error: None,
            last_manual_collection_request_id: None,
            diagnostics: Vec::new(),
        }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(
        requested
            .control
            .unwrap()
            .config
            .manual_collection_request_id,
        Some(request_id.clone())
    );
    let completed = collector_heartbeat(
        State(app_state.clone()),
        AxumPath(collector_id.clone()),
        ConnectInfo(SocketAddr::from(([192, 0, 2, 10], 42313))),
        device_headers(&device_token),
        Json(CollectorHeartbeatRequest {
            update_capable: false,
            software_update_error: None,
            client_version: Some("0.0.5".into()),
            current_config_revision: Some(4),
            last_applied_revision: Some(4),
            last_run_at: None,
            last_success_at: None,
            last_error: None,
            last_manual_collection_request_id: Some(request_id),
            diagnostics: Vec::new(),
        }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(
        completed
            .control
            .unwrap()
            .config
            .manual_collection_request_id,
        None
    );

    let _ = revoke_collector(
        State(app_state.clone()),
        AxumPath(collector_id.clone()),
        authorized_headers(),
    )
    .await
    .unwrap();
    let revoked = collector_heartbeat(
        State(app_state),
        AxumPath(collector_id),
        ConnectInfo(SocketAddr::from(([192, 0, 2, 10], 42314))),
        device_headers(&device_token),
        Json(CollectorHeartbeatRequest {
            update_capable: false,
            software_update_error: None,
            client_version: None,
            current_config_revision: Some(3),
            last_applied_revision: Some(3),
            last_run_at: None,
            last_success_at: None,
            last_error: None,
            last_manual_collection_request_id: None,
            diagnostics: Vec::new(),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(revoked.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn collectors_sharing_an_ip_keep_independent_registrations_and_files() {
    let directory = TestDirectory::new();
    let template = directory.0.join("collector-template.exe");
    std::fs::write(&template, b"collector").unwrap();
    let mut app_state = state(&directory);
    app_state.collector_template = Some(Arc::new(template));
    {
        let mut config = app_state.enterprise_config.lock().unwrap();
        config.organization_name = "测试组织".into();
        config.upload_url = "http://127.0.0.1:9812".into();
    }

    let first = generate_collector(State(app_state.clone()), authorized_headers())
        .await
        .unwrap()
        .0;
    let first_artifact: serde_json::Value = serde_json::from_str(&first.artifact).unwrap();
    let first_id = first.collector_id.clone();
    let first_token = first_artifact["uploadToken"].as_str().unwrap().to_owned();
    let first_path = directory.0.join("collectors").join(&first.file_name);

    let _ = collector_heartbeat(
        State(app_state.clone()),
        AxumPath(first_id.clone()),
        ConnectInfo(SocketAddr::from(([192, 0, 2, 10], 42310))),
        device_headers(&first_token),
        Json(CollectorHeartbeatRequest {
            update_capable: false,
            software_update_error: None,
            client_version: Some("1.2.4".into()),
            current_config_revision: Some(0),
            last_applied_revision: Some(0),
            last_run_at: None,
            last_success_at: None,
            last_error: None,
            last_manual_collection_request_id: None,
            diagnostics: Vec::new(),
        }),
    )
    .await
    .unwrap();
    assert!(first_path.is_file());

    // Restarting the same collector keeps its registration and executable.
    let _ = collector_heartbeat(
        State(app_state.clone()),
        AxumPath(first_id.clone()),
        ConnectInfo(SocketAddr::from(([192, 0, 2, 10], 42311))),
        device_headers(&first_token),
        Json(CollectorHeartbeatRequest {
            update_capable: false,
            software_update_error: None,
            client_version: Some("1.2.4".into()),
            current_config_revision: Some(1),
            last_applied_revision: Some(1),
            last_run_at: None,
            last_success_at: None,
            last_error: None,
            last_manual_collection_request_id: None,
            diagnostics: Vec::new(),
        }),
    )
    .await
    .unwrap();
    assert!(first_path.is_file());

    let second = generate_collector(State(app_state.clone()), authorized_headers())
        .await
        .unwrap()
        .0;
    let second_artifact: serde_json::Value = serde_json::from_str(&second.artifact).unwrap();
    let second_id = second.collector_id.clone();
    let second_token = second_artifact["uploadToken"].as_str().unwrap().to_owned();
    let connected = collector_heartbeat(
        State(app_state.clone()),
        AxumPath(second_id.clone()),
        ConnectInfo(SocketAddr::from(([192, 0, 2, 10], 42312))),
        device_headers(&second_token),
        Json(CollectorHeartbeatRequest {
            update_capable: false,
            software_update_error: None,
            client_version: Some("1.2.4".into()),
            current_config_revision: Some(1),
            last_applied_revision: Some(0),
            last_run_at: None,
            last_success_at: None,
            last_error: None,
            last_manual_collection_request_id: None,
            diagnostics: Vec::new(),
        }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(connected.status, "ok");

    let config = app_state.enterprise_config.lock().unwrap();
    assert!(
        config
            .collectors
            .iter()
            .any(|collector| collector.collector_id == first_id)
    );
    assert!(
        config
            .collectors
            .iter()
            .any(|collector| collector.collector_id == second_id)
    );
    assert!(first_path.is_file());
    assert!(
        directory
            .0
            .join("collectors")
            .join(&second.file_name)
            .is_file()
    );
    assert!(collector_by_device_token(&config, &first_id, &device_headers(&first_token)).is_ok());
    assert!(collector_by_device_token(&config, &second_id, &device_headers(&second_token)).is_ok());
    assert!(collector_by_device_token(&config, &first_id, &device_headers(&second_token)).is_err());
}
