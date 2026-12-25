use super::*;
use archive_domain::{ArchiveBatchV1, MessageV1, ParticipantV1};
use archive_domain::{
    BATCH_SCHEMA_VERSION, CollectionScope, EmployeeNoticeEvidence, ExternalContactConsent,
    LifecycleState, MESSAGE_SCHEMA_VERSION, MediaIntegrity, MediaRefV1, MessageDirection,
    RetentionDirective,
};
use serde_json::json;
use tempfile::tempdir;
use uuid::Uuid;

mod fault_drill;

#[test]
fn whole_import_rolls_back_prior_batches_fts_statistics_revisions_and_directory() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let original = batch("original");
    store.ingest_batch(&original).unwrap();
    let before = store.summary().unwrap();
    let mut first = batch("new searchable revision");
    first.batch_id = Uuid::new_v4();
    first.messages[0].collection_batch_id = first.batch_id;
    let mut conflict = original.clone();
    conflict.content_sha256 = "conflicting-content".into();
    assert!(matches!(
        store.ingest_batches_with_directory(vec![first.clone(), conflict], &[], &[]),
        Err(StoreError::BatchConflict)
    ));
    assert_eq!(store.summary().unwrap(), before);
    assert_eq!(
        store
            .query_messages(&MessageQuery {
                limit: 10,
                ..Default::default()
            })
            .unwrap(),
        original.messages
    );
    assert_eq!(
        store
            .count_messages(&MessageQuery {
                text: Some("searchable".into()),
                ..Default::default()
            })
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .connection
            .query_row("SELECT count(*) FROM message_revisions", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );

    store.connection.execute_batch("CREATE TRIGGER fail_directory BEFORE INSERT ON participants WHEN new.participant_id = 'blocked' BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;").unwrap();
    let participants = vec![ParticipantV1 {
        participant_id: "blocked".into(),
        display_name: Some("合成成员".into()),
        participant_kind: None,
    }];
    assert!(
        store
            .ingest_batches_with_directory(vec![first.clone()], &[], &participants)
            .is_err()
    );
    assert_eq!(store.summary().unwrap(), before);
    assert_eq!(
        store
            .query_messages(&MessageQuery {
                limit: 10,
                ..Default::default()
            })
            .unwrap(),
        original.messages
    );
    store
        .connection
        .execute_batch("DROP TRIGGER fail_directory")
        .unwrap();
    let result = store
        .ingest_batches_with_directory(vec![first.clone()], &[], &participants)
        .unwrap();
    assert_eq!(result.revised, 1);
    assert_eq!(
        store
            .ingest_batches_with_directory(vec![first], &[], &participants)
            .unwrap()
            .unchanged,
        1
    );
    store.verify_integrity().unwrap();
}

#[test]
fn backup_includes_wal_and_rejects_existing_targets_without_changing_source() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("archive.db");
    let mut store = ArchiveStore::open(&path).unwrap();
    store
        .connection
        .pragma_update(None, "wal_autocheckpoint", 0)
        .unwrap();
    store.ingest_batch(&batch("committed WAL fixture")).unwrap();
    store.ingest_batch(&batch("revised WAL fixture")).unwrap();
    let snapshot = directory.path().join("snapshot.db");
    ArchiveStore::backup_to(&path, &snapshot).unwrap();
    let backup = ArchiveStore::open_read_only(&snapshot).unwrap();
    backup.verify_integrity().unwrap();
    assert_eq!(
        backup
            .connection
            .query_row("SELECT payload_json FROM message_revisions", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap(),
        store
            .connection
            .query_row("SELECT payload_json FROM message_revisions", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
    );
    assert_eq!(backup.summary().unwrap(), store.summary().unwrap());
    assert_eq!(
        backup
            .query_messages(&MessageQuery {
                limit: 10,
                ..Default::default()
            })
            .unwrap(),
        store
            .query_messages(&MessageQuery {
                limit: 10,
                ..Default::default()
            })
            .unwrap()
    );
    let existing = directory.path().join("existing.db");
    std::fs::write(&existing, b"preserve existing target").unwrap();
    assert!(ArchiveStore::backup_to(&path, &existing).is_err());
    assert_eq!(
        std::fs::read(existing).unwrap(),
        b"preserve existing target"
    );
    let failed = directory.path().join("failed.db");
    assert!(ArchiveStore::backup_to(&directory.path().join("missing.db"), &failed).is_err());
    assert!(!failed.exists());
}

#[test]
fn application_conversations_ignore_stale_group_types_and_keep_document_metadata() {
    let directory = tempdir().unwrap();
    let store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    store.connection.execute("INSERT INTO conversations (conversation_id, display_name, conversation_type, last_message_at) VALUES ('M:12345', NULL, 'group', '2026-01-01T00:00:00Z'), ('M:67890', '测试文档', 'document', '2026-01-01T00:00:00Z')", []).unwrap();
    let rows = store.list_conversations(20, 0).unwrap();
    assert_eq!(
        rows.iter()
            .find(|row| row.conversation_id == "M:12345")
            .unwrap()
            .conversation_type
            .as_deref(),
        Some("application")
    );
    let document = rows
        .iter()
        .find(|row| row.conversation_id == "M:67890")
        .unwrap();
    assert_eq!(document.conversation_type.as_deref(), Some("document"));
    assert_eq!(document.display_name.as_deref(), Some("测试文档"));
    assert!(document.participant_names.is_empty());
}

#[test]
fn names_message_assistant_conversations_for_the_employee() {
    let directory = tempdir().unwrap();
    let store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    store
        .connection
        .execute(
            "INSERT INTO conversations (conversation_id, display_name, conversation_type, last_message_at)
             VALUES ('O:assistant', '打卡助手', 'direct', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
    store
        .connection
        .execute_batch(
            "INSERT INTO participants (participant_id, display_name, participant_kind)
             VALUES ('employee', '员工甲', 'employee'), ('O:assistant', '打卡助手', 'bot');
             INSERT INTO conversation_participants VALUES ('O:assistant', 'employee');
             INSERT INTO conversation_participants VALUES ('O:assistant', 'O:assistant');",
        )
        .unwrap();
    let row = store.list_conversations(20, 0).unwrap().pop().unwrap();
    assert_eq!(row.conversation_type.as_deref(), Some("assistant"));
    assert_eq!(row.display_name.as_deref(), Some("打卡助手-员工甲"));
}

#[test]
fn classifies_opaque_session_ids_without_exposing_their_short_ids() {
    let directory = tempdir().unwrap();
    let store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    store
        .connection
        .execute(
            "INSERT INTO conversations (conversation_id, display_name, conversation_type, last_message_at)
             VALUES ('R:opaque', NULL, NULL, '2026-01-01T00:00:00Z'),
                    ('T:opaque', NULL, 'direct', '2026-01-01T00:00:00Z'),
                    ('Y:10024', NULL, NULL, '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
    store
        .connection
        .execute_batch(
            "INSERT INTO participants (participant_id, display_name) VALUES ('a', '成员甲'), ('b', '成员乙');
             INSERT INTO conversation_participants VALUES ('R:opaque', 'a');
             INSERT INTO conversation_participants VALUES ('R:opaque', 'b');",
        )
        .unwrap();
    let rows = store.list_conversations(20, 0).unwrap();
    let group = rows
        .iter()
        .find(|row| row.conversation_id == "R:opaque")
        .unwrap();
    assert_eq!(
        group.display_name.as_deref(),
        Some("群聊：成员甲、成员乙（2人）")
    );
    assert_eq!(group.conversation_type.as_deref(), Some("group"));
    let temporary = rows
        .iter()
        .find(|row| row.conversation_id == "T:opaque")
        .unwrap();
    assert_eq!(temporary.display_name.as_deref(), Some("临时会话"));
    assert_eq!(temporary.conversation_type.as_deref(), Some("temporary"));
    let system = rows
        .iter()
        .find(|row| row.conversation_id == "Y:10024")
        .unwrap();
    assert_eq!(system.display_name.as_deref(), Some("系统通知"));
    assert_eq!(system.conversation_type.as_deref(), Some("system"));
}

#[test]
fn stores_directory_profiles_and_preserves_full_message_round_trip() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let mut input = batch("profile");
    input.messages[0].raw_payload = json!({
        "text": "profile",
        "participant_profiles": {
            "participant": {"mobile": "13800000000", "phone": "010-12345678", "office_phone": "1001", "department": "研发部", "custom:办公地点": "测试楼A栋", "unknown": "ignored", "email": {"malformed": true}},
            "silent-member": {"office_phone": "010-00000000"}
        }
    });
    store.ingest_batch(&input).unwrap();
    let participant = store
        .list_conversation_participants("conversation")
        .unwrap()
        .pop()
        .unwrap();
    let profile = participant.profile.unwrap();
    assert_eq!(profile["mobile"], "13800000000");
    assert_eq!(profile["phone"], "010-12345678");
    assert_eq!(profile["office_phone"], "1001");
    assert_eq!(profile["custom:办公地点"], "测试楼A栋");
    assert!(!profile.contains_key("email"));
    assert!(!profile.contains_key("unknown"));
    let silent_profile: String = store
        .connection
        .query_row(
            "SELECT metadata_json FROM participants WHERE participant_id = 'silent-member'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&silent_profile).unwrap()["office_phone"],
        "010-00000000"
    );
    let message = store
        .query_messages(&MessageQuery {
            conversation_id: Some("conversation".into()),
            limit: 10,
            ..Default::default()
        })
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(message.raw_payload, input.messages[0].raw_payload);
}

fn batch(body: &str) -> ArchiveBatchV1 {
    let batch_id = Uuid::new_v4();
    let message_time = DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z")
        .unwrap()
        .with_timezone(&Utc);
    ArchiveBatchV1 {
        schema_version: BATCH_SCHEMA_VERSION.into(),
        batch_id,
        source_adapter: "fixture".into(),
        source_instance_id: "source".into(),
        collected_at: Utc::now(),
        employee_notice: EmployeeNoticeEvidence {
            notice_version: "test".into(),
            displayed_at: Utc::now(),
            acknowledged_at: Some(Utc::now()),
            evidence_hash: "fixture".into(),
        },
        external_contact_consent: ExternalContactConsent::NotApplicable,
        collection_scope: CollectionScope {
            source_ids: vec!["source".into()],
            conversation_ids: vec![],
            starts_at: None,
            ends_at: None,
            message_types: vec![],
        },
        cursor_before: None,
        cursor_after: Some("1".into()),
        messages: vec![MessageV1 {
            schema_version: MESSAGE_SCHEMA_VERSION.into(),
            source_kind: "fixture".into(),
            source_instance_id: "source".into(),
            source_message_id: "one".into(),
            stable_message_id: "stable-one".into(),
            conversation_id: "conversation".into(),
            sender_id: Some("participant".into()),
            sent_at: message_time,
            direction: MessageDirection::Incoming,
            message_type: MessageType::Text,
            body_text: Some(body.into()),
            quoted_message_id: None,
            lifecycle: LifecycleState::Active,
            media: vec![],
            raw_type: "text".into(),
            raw_payload: json!({"text": body}),
            parser_version: "fixture".into(),
            collection_batch_id: batch_id,
        }],
        content_sha256: "fixture".into(),
        retention: RetentionDirective {
            policy_id: None,
            expires_at: None,
            legal_hold: false,
        },
    }
}

#[test]
fn upgrades_v2_indexes_and_keeps_paging_and_streaming_in_one_snapshot() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("archive.db");
    let mut store = ArchiveStore::open(&path).unwrap();
    let mut input = batch("needle");
    let template = input.messages[0].clone();
    input.messages = (0..12)
        .map(|index| {
            let mut message = template.clone();
            message.stable_message_id = format!("stable-{index:02}");
            message.source_message_id = format!("source-{index:02}");
            message.sent_at += chrono::TimeDelta::seconds(index / 3);
            message
        })
        .collect();
    store.ingest_batch(&input).unwrap();
    store
        .connection
        .execute_batch("DROP INDEX idx_messages_time")
        .unwrap();
    drop(store);
    let store = ArchiveStore::open(&path).unwrap();
    assert_eq!(
        store
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        2
    );
    let plan: String = store.connection.query_row(
        "EXPLAIN QUERY PLAN SELECT rowid FROM messages ORDER BY sent_at, stable_message_id LIMIT 2 OFFSET 8",
        [], |row| row.get(3),
    ).unwrap();
    assert!(plan.contains("COVERING INDEX idx_messages_time"), "{plan}");
    let reader = ArchiveStore::open_read_only(&path).unwrap();
    let snapshot = reader.read_snapshot().unwrap();
    assert_eq!(reader.message_count().unwrap(), 12);
    let mut writer = ArchiveStore::open(&path).unwrap();
    let mut added = batch("newer");
    added.messages[0].stable_message_id = "added".into();
    added.messages[0].source_message_id = "added".into();
    added.messages[0].sent_at += chrono::TimeDelta::days(1);
    writer.ingest_batch(&added).unwrap();
    for ascending in [false, true] {
        let query = MessageQuery {
            limit: 2,
            offset: 8,
            sort_ascending: ascending,
            ..Default::default()
        };
        let mut ids = Vec::new();
        reader
            .visit_messages::<StoreError>(&query, |message| {
                ids.push(message.stable_message_id);
                Ok(())
            })
            .unwrap();
        assert_eq!(ids.len(), 12);
        let page = reader.query_messages(&query).unwrap();
        assert_eq!(
            page.iter()
                .map(|message| &message.stable_message_id)
                .collect::<Vec<_>>(),
            ids[8..10].iter().collect::<Vec<_>>()
        );
        let mut visits = 0;
        let error = reader.visit_messages::<StoreError>(&query, |_| {
            visits += 1;
            Err(StoreError::Invalid("stop".into()))
        });
        assert!(error.is_err());
        assert_eq!(visits, 1);
    }
    assert_eq!(reader.message_count().unwrap(), 12);
    drop(snapshot);
    assert_eq!(reader.message_count().unwrap(), 13);
}

#[test]
fn search_candidates_preserve_filters_counts_and_attachment_matches() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let mut input = batch("needle");
    let template = input.messages[0].clone();
    input.messages = (0..6)
        .map(|index| {
            let mut message = template.clone();
            message.stable_message_id = format!("stable-{index}");
            message.source_message_id = format!("source-{index}");
            message.conversation_id = if index < 3 { "first" } else { "second" }.into();
            message.sender_id = Some(if index % 2 == 0 { "alice" } else { "bob" }.into());
            message.sent_at += chrono::TimeDelta::seconds(index / 2);
            message.body_text = Some(
                if index == 0 || index == 2 {
                    "needle"
                } else {
                    "ordinary"
                }
                .into(),
            );
            if index != 2 && index != 5 {
                message.message_type = MessageType::File;
                message.media.push(MediaRefV1 {
                    content_hash: None,
                    original_name: Some(
                        match index {
                            0 | 1 => "needle.txt",
                            3 => "100%_report.txt",
                            _ => "100XXreport.txt",
                        }
                        .into(),
                    ),
                    mime_type: Some("text/plain".into()),
                    size_bytes: None,
                    source_locator: "synthetic".into(),
                    integrity: MediaIntegrity::Missing,
                    missing_reason: Some("synthetic".into()),
                    manual_supplement: None,
                });
            }
            message
        })
        .collect();
    store.ingest_batch(&input).unwrap();
    let check = |query: MessageQuery, expected: &[&str]| {
        assert_eq!(store.count_messages(&query).unwrap(), expected.len() as u64);
        let messages = store.query_messages(&query).unwrap();
        assert_eq!(
            messages
                .iter()
                .map(|message| message.stable_message_id.as_str())
                .collect::<Vec<_>>(),
            expected
        );
    };
    check(
        MessageQuery {
            text: Some("needle".into()),
            limit: 100,
            ..Default::default()
        },
        &["stable-2", "stable-1", "stable-0"],
    );
    check(
        MessageQuery {
            // FTS token matching alone misses a substring inside a token;
            // global search must also find partial and CJK-like text input.
            text: Some("eedl".into()),
            limit: 100,
            ..Default::default()
        },
        &["stable-2", "stable-1", "stable-0"],
    );
    check(
        MessageQuery {
            text: Some("needle".into()),
            conversation_id: Some("first".into()),
            participant_id: Some("alice".into()),
            message_type: Some(MessageType::File),
            media_only: true,
            starts_at: Some(template.sent_at),
            ends_at: Some(template.sent_at),
            limit: 100,
            ..Default::default()
        },
        &["stable-0"],
    );
    check(
        MessageQuery {
            text: Some("100%_report".into()),
            limit: 100,
            ..Default::default()
        },
        &["stable-3"],
    );
    check(
        MessageQuery {
            text: Some("  ".into()),
            conversation_id: Some("first".into()),
            sort_ascending: true,
            limit: 100,
            ..Default::default()
        },
        &["stable-0", "stable-1", "stable-2"],
    );
    let page = MessageQuery {
        text: Some("needle".into()),
        limit: 1,
        offset: 1,
        ..Default::default()
    };
    assert_eq!(store.count_messages(&page).unwrap(), 3);
    assert_eq!(
        store.query_messages(&page).unwrap()[0].stable_message_id,
        "stable-1"
    );
    check(
        MessageQuery {
            text: Some("needle\" OR \"anything".into()),
            limit: 100,
            ..Default::default()
        },
        &[],
    );
}

#[test]
fn literal_search_finds_cjk_partial_text_and_preserves_special_characters() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let mut input = batch("fixture");
    let template = input.messages[0].clone();
    input.messages = [
        "我们讨论项目进度和验收结果",
        "The ArchiveBenchmark includes MixedCase text",
        "literal 100%_value at C:\\fixture\\files",
        "literal 100XXvalue at C:fixturefiles",
        "literal needle\" OR \"anything",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, body)| {
        let mut message = template.clone();
        message.stable_message_id = format!("literal-{index}");
        message.source_message_id = format!("literal-source-{index}");
        message.body_text = Some(body.into());
        message
    })
    .collect();
    store.ingest_batch(&input).unwrap();
    for (text, expected) in [
        ("项目进度", "literal-0"),
        ("验收", "literal-0"),
        ("hiveBench", "literal-1"),
        ("mixedcase", "literal-1"),
        ("100%_value", "literal-2"),
        ("C:\\fixture\\files", "literal-2"),
        ("needle\" OR \"anything", "literal-4"),
    ] {
        let query = MessageQuery {
            text: Some(text.into()),
            limit: 100,
            ..Default::default()
        };
        assert_eq!(store.count_messages(&query).unwrap(), 1, "{text}");
        assert_eq!(
            store.query_messages(&query).unwrap()[0].stable_message_id,
            expected,
            "{text}"
        );
    }
}

#[test]
fn ingest_is_idempotent_and_records_revision() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();

    let first = store.ingest_batch(&batch("第一版")).unwrap();
    assert_eq!(first.inserted, 1);
    let second = store.ingest_batch(&batch("第一版")).unwrap();
    assert_eq!(second.unchanged, 1);
    let third = store.ingest_batch(&batch("第二版")).unwrap();
    assert_eq!(third.revised, 1);
    assert_eq!(store.message_count().unwrap(), 1);
    assert_eq!(store.summary().unwrap().revision, 3);
}

#[test]
fn ordered_search_pages_match_complete_results_across_filters_and_prefix_boundaries() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("archive.db");
    let mut store = ArchiveStore::open(&path).unwrap();
    let mut input = batch("fixture");
    let template = input.messages[0].clone();
    input.messages = (0..4200)
        .map(|index| {
            let mut message = template.clone();
            message.stable_message_id = format!("ordered-{index:05}");
            message.source_message_id = format!("ordered-source-{index:05}");
            message.conversation_id = if index % 3 == 0 { "other" } else { "hot" }.into();
            message.sender_id = Some(if index % 2 == 0 { "alice" } else { "bob" }.into());
            // Many equal timestamps expose any unstable page boundary or tiebreaker.
            message.sent_at += chrono::TimeDelta::seconds(index / 4);
            message.body_text = Some(format!(
                "common 项目归档 café alpha middle beta {} {}",
                if index % 997 == 0 { "rare-needle" } else { "" },
                if index % 17 == 0 {
                    r"100%_value C:\fixture\files"
                } else {
                    ""
                }
            ));
            if index % 20 == 0 {
                let mut media = shared_media("ordered-shared");
                media.original_name = Some("common-shared-attachment.txt".into());
                // Repeated references to one shared file must still yield one message.
                message.media = vec![media.clone(), media];
                message.message_type = MessageType::File;
            }
            message
        })
        .collect();
    store.ingest_batch(&input).unwrap();
    for text in [
        "common",
        "目归",
        "cafe",
        "alpha beta",
        "shared-attachment",
        "rare-needle",
        "absentneedle",
        "100%_value",
        r"C:\fixture\files",
    ] {
        for ascending in [false, true] {
            for filters in 0..3 {
                let query = MessageQuery {
                    text: Some(text.into()),
                    sort_ascending: ascending,
                    conversation_id: (filters > 0).then(|| "hot".into()),
                    participant_id: (filters == 2).then(|| "alice".into()),
                    media_only: filters == 2,
                    message_type: (filters == 2).then_some(MessageType::File),
                    starts_at: (filters == 2)
                        .then_some(template.sent_at + chrono::TimeDelta::seconds(50)),
                    ends_at: (filters == 2)
                        .then_some(template.sent_at + chrono::TimeDelta::seconds(1000)),
                    limit: 50_000,
                    ..Default::default()
                };
                let complete = store.query_messages(&query).unwrap();
                assert_eq!(store.count_messages(&query).unwrap(), complete.len() as u64);
                for (limit, offset) in [(50, 0), (50, 50), (1, 4095), (50, 4100), (5000, 0)] {
                    let page = store
                        .query_messages(&MessageQuery {
                            limit,
                            offset,
                            ..query.clone()
                        })
                        .unwrap();
                    let expected = complete
                        .iter()
                        .skip(offset as usize)
                        .take(limit as usize)
                        .cloned()
                        .collect::<Vec<_>>();
                    assert_eq!(
                        page, expected,
                        "text={text}; ascending={ascending}; filters={filters}; offset={offset}"
                    );
                }
            }
        }
    }
    // Old read-only v2 archives may have arbitrary FTS rowids, duplicate FTS
    // entries, and no derived mapping. FTS token semantics remain authoritative.
    store.connection.execute(
        "INSERT INTO message_fts(rowid, stable_message_id, body_text) VALUES (900000, 'ordered-04199', 'fts-only-token')", [],
    ).unwrap();
    remove_derived_tables(&store.connection);
    drop(store);
    let reader = ArchiveStore::open_read_only(&path).unwrap();
    for text in ["cafe", "fts-only-token"] {
        let query = MessageQuery {
            text: Some(text.into()),
            limit: 50_000,
            ..Default::default()
        };
        let complete = reader.query_messages(&query).unwrap();
        assert!(!complete.is_empty());
        let page = reader
            .query_messages(&MessageQuery { limit: 50, ..query })
            .unwrap();
        assert_eq!(page, complete.into_iter().take(50).collect::<Vec<_>>());
    }
}

#[test]
fn repeated_revision_content_keeps_history_and_commits_the_whole_batch() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    for body in ["first", "second", "first"] {
        store.ingest_batch(&batch(body)).unwrap();
    }
    let mut input = batch("second");
    let mut added = input.messages[0].clone();
    added.source_message_id = "two".into();
    added.stable_message_id = "stable-two".into();
    input.messages.push(added);
    let result = store.ingest_batch(&input).unwrap();
    assert_eq!(result.revised, 1);
    assert_eq!(result.inserted, 1);
    assert_eq!(
        store
            .get_message("stable-one")
            .unwrap()
            .unwrap()
            .body_text
            .as_deref(),
        Some("second")
    );
    let histories: i64 = store
        .connection
        .query_row(
            "SELECT count(*) FROM message_revisions WHERE stable_message_id = 'stable-one'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(histories, 2);
    assert_eq!(store.summary().unwrap().revision, 4);
    assert_eq!(
        store
            .count_messages(&MessageQuery {
                text: Some("second".into()),
                ..Default::default()
            })
            .unwrap(),
        2
    );
}

#[test]
fn anchor_pages_match_offset_pages_in_both_orders_with_ties_and_filters() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let mut input = batch("common needle");
    let template = input.messages[0].clone();
    input.messages = (0..431)
        .map(|index| {
            let mut message = template.clone();
            message.stable_message_id = format!("anchor-{index:04}");
            message.source_message_id = message.stable_message_id.clone();
            message.sent_at += chrono::TimeDelta::seconds(index / 5);
            message.sender_id = Some(format!("participant-{}", index % 2));
            if index % 11 == 0 {
                message.message_type = MessageType::File;
                message.raw_type = "file".into();
                message.media.push(MediaRefV1 {
                    content_hash: None,
                    original_name: Some("needle-attachment.txt".into()),
                    mime_type: None,
                    size_bytes: Some(17),
                    source_locator: format!("synthetic-{index}"),
                    integrity: MediaIntegrity::Missing,
                    missing_reason: Some("synthetic".into()),
                    manual_supplement: None,
                });
            }
            message.body_text = Some(
                if index % 7 == 0 {
                    "common needle"
                } else {
                    "common"
                }
                .into(),
            );
            message
        })
        .collect();
    store.ingest_batch(&input).unwrap();
    let revision = store.summary().unwrap().revision;
    for ascending in [false, true] {
        for text in [None, Some("needle".to_owned())] {
            for participant in [None, Some("participant-0".to_owned())] {
                for media_only in [false, true] {
                    let query = MessageQuery {
                        conversation_id: Some("conversation".into()),
                        text: text.clone(),
                        participant_id: participant.clone(),
                        media_only,
                        message_type: media_only.then_some(MessageType::File),
                        starts_at: Some(template.sent_at + chrono::TimeDelta::seconds(10)),
                        ends_at: Some(template.sent_at + chrono::TimeDelta::seconds(65)),
                        sort_ascending: ascending,
                        limit: 50_000,
                        ..Default::default()
                    };
                    let complete = store.query_messages(&query).unwrap();
                    for size in [1_u32, 7, 37] {
                        for rank in [0, complete.len() / 2, complete.len() - 1] {
                            let start = rank / size as usize * size as usize;
                            let page_query = MessageQuery {
                                limit: size,
                                offset: start as u64,
                                ..query.clone()
                            };
                            let expected = store.query_messages(&page_query).unwrap();
                            let actual = store
                                .query_messages_at_anchor(
                                    &page_query,
                                    &complete[rank].stable_message_id,
                                    -((rank - start) as i32),
                                    revision,
                                )
                                .unwrap()
                                .unwrap();
                            assert_eq!(actual, expected);
                            let next = store
                                .query_messages_at_anchor(
                                    &page_query,
                                    &complete[rank].stable_message_id,
                                    1,
                                    revision,
                                )
                                .unwrap()
                                .unwrap();
                            assert_eq!(
                                next,
                                complete
                                    .iter()
                                    .skip(rank + 1)
                                    .take(size as usize)
                                    .cloned()
                                    .collect::<Vec<_>>()
                            );
                            if rank >= size as usize {
                                let previous = store
                                    .query_messages_at_anchor(
                                        &page_query,
                                        &complete[rank].stable_message_id,
                                        -(size as i32),
                                        revision,
                                    )
                                    .unwrap()
                                    .unwrap();
                                assert_eq!(previous, complete[rank - size as usize..rank]);
                            }
                            assert_eq!(
                                store
                                    .message_offset_in_conversation(
                                        &complete[rank].stable_message_id,
                                        ascending
                                    )
                                    .unwrap(),
                                Some(
                                    store
                                        .query_messages(&MessageQuery {
                                            conversation_id: Some("conversation".into()),
                                            limit: 50_000,
                                            sort_ascending: ascending,
                                            ..Default::default()
                                        })
                                        .unwrap()
                                        .iter()
                                        .position(|m| m.stable_message_id
                                            == complete[rank].stable_message_id)
                                        .unwrap() as u64
                                )
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn anchor_pages_preserve_legacy_projection_order_without_accelerators() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("archive.db");
    let mut store = ArchiveStore::open(&path).unwrap();
    let mut input = batch("legacy");
    let template = input.messages[0].clone();
    input.messages = (0..12)
        .map(|index| {
            let mut message = template.clone();
            message.stable_message_id = format!("legacy-{index:02}");
            message.source_message_id = message.stable_message_id.clone();
            message.sent_at += chrono::TimeDelta::seconds(index / 2);
            message
        })
        .collect();
    store.ingest_batch(&input).unwrap();
    store.connection.execute("UPDATE messages SET payload_json = json_set(payload_json, '$.sent_at', '2020-01-01T00:00:00Z') WHERE stable_message_id = 'legacy-05'", []).unwrap();
    store
        .connection
        .execute_batch("DROP TABLE archive_fts_rows; DROP TABLE archive_conversation_stats;")
        .unwrap();
    drop(store);
    let reader = ArchiveStore::open_read_only(&path).unwrap();
    let _snapshot = reader.read_snapshot().unwrap();
    let revision = reader.summary().unwrap().revision;
    for ascending in [true, false] {
        let query = MessageQuery {
            conversation_id: Some("conversation".into()),
            limit: 4,
            sort_ascending: ascending,
            ..Default::default()
        };
        let rank = reader
            .message_offset_in_conversation("legacy-05", ascending)
            .unwrap()
            .unwrap();
        let query = MessageQuery {
            offset: rank / 4 * 4,
            ..query
        };
        assert_eq!(
            reader
                .query_messages_at_anchor(&query, "legacy-05", -((rank % 4) as i32), revision)
                .unwrap()
                .unwrap(),
            reader.query_messages(&query).unwrap()
        );
    }
}

#[test]
fn anchor_revision_validation_uses_the_callers_snapshot_and_rejects_invalid_boundaries() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("archive.db");
    let mut store = ArchiveStore::open(&path).unwrap();
    store.ingest_batch(&batch("first")).unwrap();
    let reader = ArchiveStore::open_read_only(&path).unwrap();
    let snapshot = reader.read_snapshot().unwrap();
    let revision = reader.summary().unwrap().revision;
    let query = MessageQuery {
        conversation_id: Some("conversation".into()),
        limit: 7,
        ..Default::default()
    };
    store.ingest_batch(&batch("revised")).unwrap();
    assert!(
        reader
            .query_messages_at_anchor(&query, "stable-one", 0, revision)
            .unwrap()
            .is_some()
    );
    drop(snapshot);
    assert!(
        reader
            .query_messages_at_anchor(&query, "stable-one", 0, revision)
            .unwrap()
            .is_none()
    );
    let revision = reader.summary().unwrap().revision;
    assert!(
        reader
            .query_messages_at_anchor(&query, "absent", 0, revision)
            .unwrap()
            .is_none()
    );
    assert!(
        reader
            .query_messages_at_anchor(&query, "stable-one", -7, revision)
            .unwrap()
            .is_none()
    );
    assert!(
        reader
            .query_messages_at_anchor(&query, "stable-one", 2, revision)
            .is_err()
    );
    assert!(
        reader
            .query_messages_at_anchor(&query, "stable-one", -8, revision)
            .is_err()
    );
    assert!(
        reader
            .query_messages_at_anchor(
                &MessageQuery {
                    conversation_id: Some("other".into()),
                    ..query
                },
                "stable-one",
                0,
                revision
            )
            .unwrap()
            .is_none()
    );
}

#[test]
fn locates_message_offset_in_descending_conversation_order() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let mut input = batch("第一条");
    for (index, seconds) in [1_i64, 2].into_iter().enumerate() {
        let mut message = input.messages[0].clone();
        message.source_message_id = format!("message-{}", index + 2);
        message.stable_message_id = format!("stable-{}", index + 2);
        message.sent_at += chrono::Duration::seconds(seconds);
        message.body_text = Some(format!("第{}条", index + 2));
        input.messages.push(message);
    }
    store.ingest_batch(&input).unwrap();

    assert_eq!(
        store
            .message_offset_in_conversation("stable-3", false)
            .unwrap(),
        Some(0)
    );
    assert_eq!(
        store
            .message_offset_in_conversation("stable-2", false)
            .unwrap(),
        Some(1)
    );
    assert_eq!(
        store
            .message_offset_in_conversation("stable-one", false)
            .unwrap(),
        Some(2)
    );
    assert_eq!(
        store
            .message_offset_in_conversation("missing", false)
            .unwrap(),
        None
    );
    let ascending = store
        .query_messages(&MessageQuery {
            conversation_id: Some("conversation".into()),
            limit: 10,
            sort_ascending: true,
            ..MessageQuery::default()
        })
        .unwrap();
    assert_eq!(
        ascending
            .iter()
            .map(|message| message.stable_message_id.as_str())
            .collect::<Vec<_>>(),
        vec!["stable-one", "stable-2", "stable-3"]
    );
}

#[test]
fn lists_collected_source_accounts_instead_of_chat_participants() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let mut input = batch("第一条");
    input.messages[0].direction = MessageDirection::Outgoing;
    let mut second = input.messages[0].clone();
    second.source_message_id = "two".into();
    second.stable_message_id = "stable-two".into();
    second.sender_id = Some("participant-2".into());
    second.direction = MessageDirection::Incoming;
    input.messages.push(second);
    let mut third = input.messages[0].clone();
    third.source_message_id = "three".into();
    third.stable_message_id = "stable-three".into();
    input.messages.push(third);
    store
        .upsert_directory(
            &[],
            &[
                ParticipantV1 {
                    participant_id: "participant".into(),
                    display_name: Some("甲用户".into()),
                    participant_kind: None,
                },
                ParticipantV1 {
                    participant_id: "participant-2".into(),
                    display_name: Some("乙用户".into()),
                    participant_kind: None,
                },
            ],
        )
        .unwrap();
    store.ingest_batch(&input).unwrap();

    let users = store.list_collected_users().unwrap();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].source_instance_id, "source");
    assert_eq!(users[0].display_name.as_deref(), Some("甲用户"));
}

#[test]
fn merges_same_message_from_different_collectors() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let first = batch("同一条消息");
    store.ingest_batch(&first).unwrap();
    let mut second = batch("同一条消息");
    second.batch_id = Uuid::new_v4();
    second.source_instance_id = "collector-2".into();
    second.collection_scope.source_ids = vec!["collector-2".into()];
    second.messages[0].collection_batch_id = second.batch_id;
    second.messages[0].source_instance_id = "collector-2".into();
    second.messages[0].stable_message_id = "stable-one-from-collector-2".into();
    assert_eq!(store.ingest_batch(&second).unwrap().unchanged, 1);
    assert_eq!(store.message_count().unwrap(), 1);
}

#[test]
fn missing_media_metadata_is_retained_and_counted() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let mut input = batch("附件");
    input.messages[0].media.push(MediaRefV1 {
        content_hash: None,
        original_name: Some("附件.pdf".into()),
        mime_type: Some("application/pdf".into()),
        size_bytes: Some(128),
        source_locator: "unavailable".into(),
        integrity: MediaIntegrity::Missing,
        missing_reason: Some("metadata_only".into()),
        manual_supplement: None,
    });
    store.ingest_batch(&input).unwrap();
    assert_eq!(store.summary().unwrap().media_count, 1);
    assert_eq!(store.list_conversations(10, 0).unwrap()[0].media_count, 1);
}

#[test]
fn migrates_version_one_media_schema() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("archive.db");
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE media (
                    content_sha256 TEXT PRIMARY KEY,
                    original_name TEXT,
                    mime_type TEXT,
                    size_bytes INTEGER,
                    archive_relative_path TEXT,
                    source_locator TEXT NOT NULL,
                    integrity TEXT NOT NULL,
                    missing_reason TEXT,
                    first_batch_id TEXT NOT NULL
                );
                CREATE TABLE message_media (
                    stable_message_id TEXT NOT NULL,
                    content_sha256 TEXT NOT NULL REFERENCES media(content_sha256),
                    ordinal INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (stable_message_id, content_sha256)
                );
                INSERT INTO media VALUES (
                    'abc', 'old.bin', NULL, 3, NULL, 'sha256:abc', 'verified', NULL, 'batch'
                );
                PRAGMA user_version = 1;",
        )
        .unwrap();
    drop(connection);

    let store = ArchiveStore::open(&path).unwrap();
    assert_eq!(store.summary().unwrap().media_count, 1);
    let version: i64 = store
        .connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 2);
}

#[test]
fn recollection_replaces_image_with_searchable_forwarded_chat() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let mut legacy = batch("");
    let message = &mut legacy.messages[0];
    message.raw_type = "4".into();
    message.message_type = MessageType::Image;
    message.body_text = None;
    message.media = vec![MediaRefV1 {
        content_hash: None,
        integrity: MediaIntegrity::Missing,
        source_locator: "unavailable".into(),
        missing_reason: Some("not_resolved".into()),
        ..shared_media("legacy")
    }];
    store.ingest_batch(&legacy).unwrap();
    assert_eq!(store.archive_health().unwrap().missing_media, 1);

    let mut fixed = batch("聊天记录\n甲：合成转发正文");
    fixed.messages[0].raw_type = "4".into();
    fixed.messages[0].raw_payload = json!({"forwarded_chat":{
        "title":"聊天记录","items":[{"sender":"甲","text":"合成转发正文"}]
    }});
    assert_eq!(store.ingest_batch(&fixed).unwrap().revised, 1);
    assert_eq!(store.archive_health().unwrap().missing_media, 0);
    assert_eq!(store.list_conversations(10, 0).unwrap()[0].media_count, 0);
    assert_eq!(
        store
            .query_messages(&MessageQuery {
                text: Some("转发正文".into()),
                message_type: Some(MessageType::Text),
                limit: 10,
                ..Default::default()
            })
            .unwrap(),
        fixed.messages
    );
    assert_eq!(
        store
            .count_messages(&MessageQuery {
                message_type: Some(MessageType::Image),
                ..Default::default()
            })
            .unwrap(),
        0
    );
}

#[test]
fn forwarded_recollection_keeps_originals_by_identity_across_reordering() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let card = |ids: &[&str], media: Vec<MediaRefV1>| {
        let mut batch = batch("聊天记录\n甲：[图片]\n乙：[图片]");
        let message = &mut batch.messages[0];
        message.raw_type = "4".into();
        message.raw_payload = json!({"forwarded_chat":{
            "title":"聊天记录","items":[
                {"sender":"甲","text":"[图片]","images":[{"line":0,"media_ordinal":0}]},
                {"sender":"乙","text":"[图片]","images":[{"line":0,"media_ordinal":1}]}
            ],
            "image_sources":ids.iter().map(|id| json!({
                "original":{"fingerprint":vec![id.as_bytes()[0];32],"size":100},
                "thumbnail":{"fingerprint":vec![100u8;32],"size":20}
            })).collect::<Vec<_>>()
        }});
        message.media = media;
        batch
    };
    let verified = |hash, size| MediaRefV1 {
        mime_type: Some("image/png".into()),
        size_bytes: Some(size),
        ..shared_media(hash)
    };
    let missing = MediaRefV1 {
        content_hash: None,
        original_name: None,
        size_bytes: None,
        integrity: MediaIntegrity::Missing,
        missing_reason: Some("metadata_only".into()),
        source_locator: "unavailable".into(),
        ..shared_media("unused")
    };
    let first = verified("first", 100);
    let second = verified("second", 100);
    let thumbnail = verified("thumbnail", 20);
    let read = |store: &ArchiveStore| store.get_message("stable-one").unwrap().unwrap().media;
    store
        .ingest_batch(&card(&["a", "b"], vec![first.clone(), thumbnail.clone()]))
        .unwrap();
    store
        .ingest_batch(&card(&["a", "b"], vec![missing.clone(), second.clone()]))
        .unwrap();
    assert_eq!(read(&store), [first.clone(), second.clone()]);
    store
        .ingest_batch(&card(&["b", "a"], vec![thumbnail, missing.clone()]))
        .unwrap();
    assert_eq!(read(&store), [second, first.clone()]);
    store
        .ingest_batch(&card(&["a", "c"], vec![missing.clone(), missing.clone()]))
        .unwrap();
    assert_eq!(read(&store), [first, missing.clone()]);
    assert_eq!(store.archive_health().unwrap().missing_media, 1);
    let thumbnail = verified("only-second", 20);
    let repeated = |second| {
        let mut batch = card(&["e", "e"], vec![missing.clone(), second]);
        batch.messages[0].raw_payload["forwarded_chat"]["image_sources"][0]["thumbnail"] =
            json!(null);
        batch
    };
    store.ingest_batch(&repeated(thumbnail.clone())).unwrap();
    store.ingest_batch(&repeated(missing.clone())).unwrap();
    assert_eq!(read(&store), [missing, thumbnail]);
}

#[test]
fn forwarded_recollection_preserves_files_and_upgrades_linked_previews() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let missing = MediaRefV1 {
        content_hash: None,
        original_name: None,
        size_bytes: None,
        source_locator: "unavailable".into(),
        integrity: MediaIntegrity::Missing,
        missing_reason: Some("metadata_only".into()),
        ..shared_media("unused")
    };
    let card = |image: Option<(&str, u64)>, files: &[(&str, u8, bool)]| {
        let mut batch = batch("聊天记录");
        let message = &mut batch.messages[0];
        message.raw_type = "4".into();
        let mut chat = json!({"title":"聊天记录","items":[{"text":"合并转发"}],"file_sources":[]});
        if let Some((kind, size)) = image {
            let mut source = json!({"allow_linked_preview":true,
                "original":{"fingerprint":vec![1u8;32],"size":100},
                "thumbnail":{"fingerprint":vec![2u8;32],"size":20}});
            if kind == "preview" {
                source["linked_preview"] = true.into();
            }
            chat["image_sources"] = json!([source]);
            message.media.push(if size == 0 {
                missing.clone()
            } else {
                MediaRefV1 {
                    size_bytes: Some(size),
                    mime_type: Some("image/jpeg".into()),
                    ..shared_media(kind)
                }
            });
        }
        for &(name, id, available) in files {
            chat["file_sources"].as_array_mut().unwrap().push(json!({
                "name":name,"original":{"fingerprint":vec![id;32],"size":1}
            }));
            let mut media = if available {
                shared_media(name)
            } else {
                missing.clone()
            };
            media.original_name = Some(name.into());
            message.media.push(media);
        }
        message.raw_payload = json!({"forwarded_chat":chat});
        batch
    };
    let mut ingest = |image, files: &[(&str, u8, bool)]| {
        store.ingest_batch(&card(image, files)).unwrap();
        store.get_message("stable-one").unwrap().unwrap()
    };
    let verified = [("a.txt", 3, true), ("b.txt", 4, true)];
    let reordered = [("b.txt", 4, false), ("a.txt", 3, false)];
    let first = ingest(None, &verified);
    let read = ingest(Some(("preview", 10)), &reordered);
    assert_eq!(read.media[1], first.media[1]);
    assert_eq!(read.media[2], first.media[0]);
    let read = ingest(Some(("missing", 0)), &reordered);
    assert_eq!(read.media[0].content_hash.as_deref(), Some("preview"));
    assert_eq!(
        read.raw_payload["forwarded_chat"]["image_sources"][0]["linked_preview"],
        true
    );
    ingest(Some(("thumbnail", 20)), &reordered);
    let read = ingest(Some(("preview", 10)), &reordered);
    assert_eq!(read.media[0].content_hash.as_deref(), Some("thumbnail"));
    assert!(
        read.raw_payload["forwarded_chat"]["image_sources"][0]
            .get("linked_preview")
            .is_none()
    );
    ingest(Some(("original", 100)), &reordered);
    let read = ingest(Some(("preview", 10)), &reordered);
    assert_eq!(read.media[0].content_hash.as_deref(), Some("original"));
    assert!(
        read.raw_payload["forwarded_chat"]["image_sources"][0]
            .get("linked_preview")
            .is_none()
    );
    let read = ingest(
        None,
        &[
            ("c.txt", 4, false),
            ("a.txt", 5, false),
            ("b.txt", 4, false),
        ],
    );
    assert_eq!(read.media[0].integrity, MediaIntegrity::Missing);
    assert_eq!(read.media[1].integrity, MediaIntegrity::Missing);
    assert_eq!(read.media[2], first.media[1]);
}

#[test]
fn recollection_retains_verified_images_but_replaces_changed_media_identity() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let mut full = batch("image");
    full.messages[0].message_type = archive_domain::MessageType::Image;
    full.messages[0].raw_payload =
        json!({"name": "synthetic.bin", "media_lookup_hints": ["original-hint"]});
    full.messages[0].media = vec![shared_media("a")];
    store.ingest_batch(&full).unwrap();
    let mut text_only = full.clone();
    text_only.batch_id = Uuid::new_v4();
    text_only.content_sha256 = "text-only-fixture".into();
    text_only.messages[0].collection_batch_id = text_only.batch_id;
    let media = &mut text_only.messages[0].media[0];
    media.content_hash = None;
    media.integrity = MediaIntegrity::Missing;
    media.source_locator = "unavailable".into();
    media.missing_reason = Some("metadata_only".into());
    store.ingest_batch(&text_only).unwrap();
    let read = |store: &ArchiveStore| -> MessageV1 {
        let payload: String = store
            .connection
            .query_row(
                "SELECT payload_json FROM messages WHERE stable_message_id = 'stable-one'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str(&payload).unwrap()
    };
    assert_eq!(read(&store).media[0].content_hash.as_deref(), Some("a"));
    let projected_hash: String = store.connection.query_row("SELECT m.content_sha256 FROM media m JOIN message_media mm ON m.media_id = mm.media_id WHERE mm.stable_message_id = 'stable-one'", [], |row| row.get(0)).unwrap();
    assert_eq!(projected_hash, "a");

    let mut changed = text_only.clone();
    changed.batch_id = Uuid::new_v4();
    changed.content_sha256 = "changed-fixture".into();
    changed.messages[0].raw_payload["media_lookup_hints"] = json!(["replacement-hint"]);
    store.ingest_batch(&changed).unwrap();
    assert_eq!(read(&store).media[0].integrity, MediaIntegrity::Missing);
    assert!(read(&store).media[0].content_hash.is_none());

    // Newly collected bytes replace existing archived bytes normally.
    let mut refreshed = full.clone();
    refreshed.batch_id = Uuid::new_v4();
    refreshed.content_sha256 = "refreshed-fixture".into();
    refreshed.messages[0].media = vec![shared_media("b")];
    store.ingest_batch(&refreshed).unwrap();
    assert_eq!(read(&store).media[0].content_hash.as_deref(), Some("b"));
}

fn shared_media(hash: &str) -> MediaRefV1 {
    MediaRefV1 {
        content_hash: Some(hash.into()),
        original_name: Some("synthetic.bin".into()),
        mime_type: None,
        size_bytes: Some(1),
        source_locator: "fixture".into(),
        integrity: MediaIntegrity::Verified,
        missing_reason: None,
        manual_supplement: None,
    }
}

#[test]
fn manual_media_supplements_are_retained_until_source_media_is_collected() {
    use archive_domain::ManualMediaSupplementV1;
    use sha2::{Digest, Sha256};

    for (message_type, mime, name, bytes) in [
        (
            MessageType::Image,
            "image/png",
            "source.png",
            b"synthetic image".as_slice(),
        ),
        (
            MessageType::File,
            "application/octet-stream",
            "source.txt",
            b"".as_slice(),
        ),
    ] {
        let directory = tempdir().unwrap();
        let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
        let hash = hex::encode(Sha256::digest(bytes));
        let mut input = batch("synthetic attachment");
        input.messages[0].message_type = message_type;
        input.messages[0].raw_payload = json!({"media_sha256": hash});
        input.messages[0].media = vec![MediaRefV1 {
            content_hash: None,
            original_name: Some(name.into()),
            mime_type: Some(mime.into()),
            size_bytes: None,
            source_locator: "unavailable".into(),
            integrity: MediaIntegrity::Missing,
            missing_reason: Some("metadata_only".into()),
            manual_supplement: None,
        }];
        store.ingest_batch(&input).unwrap();
        assert_eq!(store.archive_health().unwrap().missing_media, 1);
        let mut upload = MediaRefV1 {
            content_hash: Some(hash.clone()),
            original_name: None,
            mime_type: Some(mime.into()),
            size_bytes: Some(bytes.len() as u64),
            source_locator: String::new(),
            integrity: MediaIntegrity::Verified,
            missing_reason: None,
            manual_supplement: Some(ManualMediaSupplementV1 {
                uploaded_at: Utc::now(),
                file_name: format!("uploaded-{name}"),
                source_verified: false,
            }),
        };
        let updated = store
            .supplement_media("stable-one", 0, upload.clone(), None)
            .unwrap();
        assert_eq!(updated.media[0].original_name.as_deref(), Some(name));
        assert!(
            updated.media[0]
                .manual_supplement
                .as_ref()
                .unwrap()
                .source_verified
        );
        let mut expected = input.messages[0].clone();
        expected.media = updated.media.clone();
        assert_eq!(updated, expected);
        assert_eq!(store.archive_health().unwrap().missing_media, 0);
        let revision = store.summary().unwrap().revision;
        assert_eq!(
            store
                .supplement_media("stable-one", 0, upload.clone(), None)
                .unwrap(),
            updated
        );
        assert_eq!(store.summary().unwrap().revision, revision);
        upload.content_hash = Some("f".repeat(64));
        assert!(matches!(
            store.supplement_media("stable-one", 0, upload, None),
            Err(StoreError::MediaSupplementConflict)
        ));

        let mut next = input.clone();
        next.batch_id = Uuid::new_v4();
        next.messages[0].collection_batch_id = next.batch_id;
        next.content_sha256 = "recollected".into();
        store.ingest_batch(&next).unwrap();
        assert_eq!(
            store.get_message("stable-one").unwrap().unwrap().media,
            updated.media
        );

        next.batch_id = Uuid::new_v4();
        next.messages[0].collection_batch_id = next.batch_id;
        next.content_sha256 = "source-collected".into();
        next.messages[0].media[0].content_hash = Some(hash.clone());
        next.messages[0].media[0].integrity = MediaIntegrity::Verified;
        next.messages[0].media[0].missing_reason = None;
        next.messages[0].media[0].size_bytes = Some(bytes.len() as u64);
        store.ingest_batch(&next).unwrap();
        let source = store.get_message("stable-one").unwrap().unwrap();
        assert_eq!(source.media[0].content_hash.as_deref(), Some(hash.as_str()));
        assert!(source.media[0].manual_supplement.is_none());
        assert_eq!(
            store.connection.query_row(
                "SELECT count(*) FROM message_revisions WHERE json_type(payload_json, '$.media[0].manual_supplement') = 'object'",
                [], |row| row.get::<_, i64>(0),
            ).unwrap(), 1
        );

        next.batch_id = Uuid::new_v4();
        next.content_sha256 = "reimport-old-supplement".into();
        next.messages[0].collection_batch_id = next.batch_id;
        next.messages[0].media = updated.media;
        store.ingest_batch(&next).unwrap();
        assert!(
            store.get_message("stable-one").unwrap().unwrap().media[0]
                .manual_supplement
                .is_none()
        );
    }
}

#[test]
fn recollection_retains_voice_bytes_when_transcription_changes_but_not_when_digest_changes() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let mut full = batch("original transcription");
    full.messages[0].message_type = archive_domain::MessageType::Audio;
    full.messages[0].raw_type = "16".into();
    full.messages[0].raw_payload = json!({"media_md5": "11111111111111111111111111111111"});
    full.messages[0].media = vec![shared_media("a")];
    store.ingest_batch(&full).unwrap();
    let mut next = full.clone();
    next.batch_id = Uuid::new_v4();
    next.content_sha256 = "voice-text-update-fixture".into();
    next.messages[0].collection_batch_id = next.batch_id;
    next.messages[0].body_text = Some("updated transcription".into());
    next.messages[0].media[0].content_hash = None;
    next.messages[0].media[0].integrity = MediaIntegrity::Missing;
    let read = |store: &ArchiveStore| store.get_message("stable-one").unwrap().unwrap();
    store.ingest_batch(&next).unwrap();
    assert_eq!(read(&store).media[0].content_hash.as_deref(), Some("a"));
    assert_eq!(
        read(&store).body_text.as_deref(),
        Some("updated transcription")
    );
    next.batch_id = Uuid::new_v4();
    next.content_sha256 = "voice-resource-update-fixture".into();
    next.messages[0].collection_batch_id = next.batch_id;
    next.messages[0].raw_payload["media_md5"] = json!("22222222222222222222222222222222");
    store.ingest_batch(&next).unwrap();
    assert!(read(&store).media[0].content_hash.is_none());
}

#[test]
fn batched_conversation_times_preserve_unsorted_inserts_and_legacy_revision_semantics() {
    let directory = tempdir().unwrap();
    let mut store = ArchiveStore::open(&directory.path().join("archive.db")).unwrap();
    let mut input = batch("timefixture");
    let template = input.messages[0].clone();
    input.messages = [10, -30, 0, 100, 100, -10]
        .into_iter()
        .enumerate()
        .map(|(index, seconds)| {
            let mut message = template.clone();
            message.stable_message_id = format!("time-stable-{index}");
            message.source_message_id = format!("time-source-{index}");
            message.sent_at += chrono::TimeDelta::seconds(seconds);
            message
        })
        .collect();
    store.ingest_batch(&input).unwrap();
    let expected = template.sent_at + chrono::TimeDelta::seconds(100);
    assert_eq!(
        store.list_conversations(1, 0).unwrap()[0].last_message_at,
        expected
    );

    let mut older = batch("olderfixture");
    older.messages[0].sent_at += chrono::TimeDelta::seconds(80);
    store.ingest_batch(&older).unwrap();
    assert_eq!(
        store.list_conversations(1, 0).unwrap()[0].last_message_at,
        expected
    );

    // Existing revisions intentionally keep the old projection's time.
    let mut revision = batch("revisedfixture");
    revision.messages[0].sent_at += chrono::TimeDelta::seconds(2_000);
    assert_eq!(store.ingest_batch(&revision).unwrap().revised, 1);
    assert_eq!(
        store.list_conversations(1, 0).unwrap()[0].last_message_at,
        expected
    );

    let mut failed = batch("uncommittedfixture");
    failed.messages[0].stable_message_id = "uncommitted".into();
    failed.messages[0].source_message_id = "uncommitted".into();
    failed.messages[0].sent_at += chrono::TimeDelta::seconds(3_000);
    let mut invalid = failed.messages[0].clone();
    invalid.schema_version = "invalid".into();
    failed.messages.push(invalid);
    assert!(store.ingest_batch(&failed).is_err());
    assert_eq!(
        store.list_conversations(1, 0).unwrap()[0].last_message_at,
        expected
    );
    assert_eq!(store.message_count().unwrap(), 7);
}

fn assert_conversation_statistics(store: &ArchiveStore) {
    for item in store.list_conversations(200, 0).unwrap() {
        let (messages, media): (u64, u64) = store
            .connection
            .query_row(
                "SELECT (SELECT count(*) FROM messages WHERE conversation_id = ?1),
                    (SELECT count(DISTINCT mm.media_id) FROM message_media mm
                     JOIN messages m ON m.stable_message_id = mm.stable_message_id
                     WHERE m.conversation_id = ?1)",
                [&item.conversation_id],
                |row| Ok((row.get::<_, i64>(0)? as u64, row.get::<_, i64>(1)? as u64)),
            )
            .unwrap();
        assert_eq!((item.message_count, item.media_count), (messages, media));
    }
}

#[test]
fn conversation_statistics_track_shared_media_revisions_moves_and_rollback() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("archive.db");
    let mut store = ArchiveStore::open(&path).unwrap();
    let mut input = batch("originalword");
    input.messages[0].media = vec![shared_media("a"), shared_media("a")];
    let mut second = input.messages[0].clone();
    second.stable_message_id = "stable-two".into();
    second.source_message_id = "two".into();
    second.media = vec![shared_media("a"), shared_media("b")];
    let mut third = second.clone();
    third.stable_message_id = "stable-three".into();
    third.source_message_id = "three".into();
    third.conversation_id = "other".into();
    third.media = vec![shared_media("a")];
    input.messages.extend([second, third]);
    store.ingest_batch(&input).unwrap();
    assert_conversation_statistics(&store);
    let first = store.list_conversations(1, 0).unwrap().remove(0);
    assert_eq!((first.message_count, first.media_count), (2, 2));
    assert_eq!(store.ingest_batch(&input).unwrap().unchanged, 3);
    assert_conversation_statistics(&store);

    // Two ordinals pointing to the same media still move one distinct media.
    store
        .connection
        .execute(
            "UPDATE messages SET conversation_id = 'other' WHERE stable_message_id = 'stable-one'",
            [],
        )
        .unwrap();
    assert_conversation_statistics(&store);
    assert_eq!(store.list_conversations(10, 0).unwrap()[1].media_count, 1);
    store.connection.execute(
        "UPDATE messages SET conversation_id = 'conversation' WHERE stable_message_id = 'stable-one'",
        [],
    ).unwrap();
    assert_conversation_statistics(&store);

    let mut revision = batch("updatedword");
    revision.messages[0].media = vec![];
    store.ingest_batch(&revision).unwrap();
    assert_conversation_statistics(&store);
    assert_eq!(store.list_conversations(1, 0).unwrap()[0].media_count, 2);

    // Moving a stored projection must move all of its distinct/shared references.
    store
        .connection
        .execute(
            "UPDATE messages SET conversation_id = 'other' WHERE stable_message_id = 'stable-two'",
            [],
        )
        .unwrap();
    assert_conversation_statistics(&store);
    let items = store.list_conversations(10, 0).unwrap();
    assert_eq!((items[0].message_count, items[0].media_count), (1, 0));
    assert_eq!((items[1].message_count, items[1].media_count), (2, 2));

    let before = store.list_conversations(10, 0).unwrap();
    let mut failed = batch("rolledbackword");
    failed.messages[0].media = vec![shared_media("rollback")];
    let mut invalid = failed.messages[0].clone();
    invalid.schema_version = "invalid".into();
    failed.messages.push(invalid);
    assert!(store.ingest_batch(&failed).is_err());
    assert_eq!(store.list_conversations(10, 0).unwrap(), before);
    assert_conversation_statistics(&store);
    assert_eq!(
        store
            .count_messages(&MessageQuery {
                text: Some("updatedword".into()),
                ..Default::default()
            })
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .count_messages(&MessageQuery {
                text: Some("rolledbackword".into()),
                ..Default::default()
            })
            .unwrap(),
        0
    );

    // Remove links first as required by the base foreign keys.
    store
        .connection
        .execute_batch(
            "DELETE FROM message_media WHERE stable_message_id = 'stable-two';
         DELETE FROM messages WHERE stable_message_id = 'stable-two';",
        )
        .unwrap();
    assert_conversation_statistics(&store);
    assert_eq!(store.list_conversations(10, 0).unwrap()[1].media_count, 1);
    drop(store);
    assert_conversation_statistics(&ArchiveStore::open(&path).unwrap());
}

fn remove_derived_tables(connection: &Connection) {
    let triggers = connection
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'trigger' AND name LIKE 'archive_%'")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    for trigger in triggers {
        connection
            .execute_batch(&format!(
                "DROP TRIGGER \"{}\"",
                trigger.replace('"', "\"\"")
            ))
            .unwrap();
    }
    connection
        .execute_batch(
            "DROP TABLE archive_conversation_stats;
         DROP TABLE archive_conversation_media_refs;
         DROP TABLE archive_fts_rows;
         DROP INDEX idx_conversations_recent;",
        )
        .unwrap();
}

#[test]
fn legacy_v2_statistics_and_arbitrary_fts_rowids_are_backfilled_once() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("archive.db");
    let mut store = ArchiveStore::open(&path).unwrap();
    let mut input = batch("oldneedle");
    input.messages[0].media = vec![shared_media("a"), shared_media("a")];
    store.ingest_batch(&input).unwrap();
    remove_derived_tables(&store.connection);
    store
        .connection
        .execute_batch(
            "DELETE FROM message_fts;
         INSERT INTO message_fts(rowid, stable_message_id, body_text)
         VALUES (5000, 'stable-one', 'oldneedle'), (7000, 'stable-one', 'oldneedle');",
        )
        .unwrap();
    drop(store);

    let reader = ArchiveStore::open_read_only(&path).unwrap();
    assert_conversation_statistics(&reader);
    assert_eq!(reader.list_conversations(10, 0).unwrap()[0].media_count, 1);
    drop(reader);

    let mut store = ArchiveStore::open(&path).unwrap();
    assert_conversation_statistics(&store);
    assert_eq!(
        store
            .connection
            .query_row(
                "SELECT count(*) FROM archive_fts_rows WHERE stable_message_id = 'stable-one'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        2
    );
    assert_eq!(
        store
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        2
    );
    // A later writable open must not rewrite the backfilled mapping.
    drop(store);
    store = ArchiveStore::open(&path).unwrap();
    assert_eq!(
        store
            .connection
            .query_row("SELECT min(fts_rowid) FROM archive_fts_rows", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        5000
    );
    store.ingest_batch(&batch("newneedle")).unwrap();
    assert_eq!(
        store
            .count_messages(&MessageQuery {
                text: Some("oldneedle".into()),
                ..Default::default()
            })
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .count_messages(&MessageQuery {
                text: Some("newneedle".into()),
                ..Default::default()
            })
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .connection
            .query_row("SELECT count(*) FROM message_fts", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_conversation_statistics(&store);
    let plan: Vec<String> = store
        .connection
        .prepare(
            "EXPLAIN QUERY PLAN DELETE FROM message_fts WHERE rowid IN (
            SELECT fts_rowid FROM archive_fts_rows WHERE stable_message_id = 'stable-one'
         )",
        )
        .unwrap()
        .query_map([], |row| row.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|line| line.contains("INDEX idx_archive_fts_rows_message")),
        "{plan:?}"
    );
    assert!(
        plan.iter()
            .any(|line| line.contains("VIRTUAL TABLE INDEX") && line.contains('=')),
        "{plan:?}"
    );
}

#[test]
fn repairs_fts_mapping_after_legacy_writes_without_deleting_other_messages() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("archive.db");
    let mut store = ArchiveStore::open(&path).unwrap();
    let mut input = batch("firstneedle");
    let mut other = input.messages[0].clone();
    other.stable_message_id = "unrelated".into();
    other.source_message_id = "unrelated".into();
    other.body_text = Some("unrelatedneedle".into());
    input.messages.push(other);
    store.ingest_batch(&input).unwrap();
    let reader = ArchiveStore::open_read_only(&path).unwrap();
    let snapshot = reader.read_snapshot().unwrap();
    assert_eq!(
        reader
            .count_messages(&MessageQuery {
                text: Some("firstneedle".into()),
                ..Default::default()
            })
            .unwrap(),
        1
    );

    // Model the old revision order, which allocates a completely different FTS rowid.
    store
        .connection
        .execute_batch(
            "BEGIN;
         UPDATE messages SET body_text = 'legacyneedle' WHERE stable_message_id = 'stable-one';
         DELETE FROM message_fts WHERE stable_message_id = 'stable-one';
         INSERT INTO message_fts(rowid, stable_message_id, body_text)
         VALUES (9000, 'stable-one', 'legacyneedle');
         COMMIT;",
        )
        .unwrap();
    assert_eq!(
        store
            .connection
            .query_row(
                "SELECT count(*) FROM archive_fts_rows WHERE stable_message_id = 'stable-one'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    store.ingest_batch(&batch("finalneedle")).unwrap();
    for (term, expected) in [
        ("firstneedle", 0),
        ("legacyneedle", 0),
        ("finalneedle", 1),
        ("unrelatedneedle", 1),
    ] {
        assert_eq!(
            store
                .count_messages(&MessageQuery {
                    text: Some(term.into()),
                    ..Default::default()
                })
                .unwrap(),
            expected
        );
    }
    assert_eq!(
        reader
            .count_messages(&MessageQuery {
                text: Some("firstneedle".into()),
                ..Default::default()
            })
            .unwrap(),
        1
    );
    assert_eq!(
        reader
            .count_messages(&MessageQuery {
                text: Some("finalneedle".into()),
                ..Default::default()
            })
            .unwrap(),
        0
    );
    drop(snapshot);

    let mut empty = batch("unused");
    empty.messages[0].body_text = None;
    store.ingest_batch(&empty).unwrap();
    assert_eq!(
        store
            .count_messages(&MessageQuery {
                text: Some("finalneedle".into()),
                ..Default::default()
            })
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .connection
            .query_row("SELECT count(*) FROM message_fts", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert_eq!(
        store
            .connection
            .query_row("SELECT count(*) FROM archive_fts_rows", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        2
    );
}
