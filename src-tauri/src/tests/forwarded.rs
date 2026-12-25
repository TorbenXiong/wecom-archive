use super::*;
use rusqlite::Connection;

fn fragment(kind: u8, text: &str) -> Vec<u8> {
    let content = if kind == 5 {
        let mut value = vec![8, 42];
        value.extend(test_protobuf_bytes(&[(2, text.as_bytes())]));
        value
    } else {
        test_protobuf_bytes(&[(1, text.as_bytes())])
    };
    let mut part = vec![8, kind];
    part.extend(test_protobuf_bytes(&[(2, &content)]));
    test_protobuf_bytes(&[(1, &part)])
}

fn entry(sender: &str, tag: u64, content: &[u8]) -> Vec<u8> {
    let mut data = vec![8, 42, 16];
    write_test_varint(1_700_000_000, &mut data);
    data.extend(test_protobuf_bytes(&[
        (11, sender.as_bytes()),
        (12, b"https://example.invalid/avatar.png"),
        (tag, content),
    ]));
    data
}

#[test]
fn native_chat_records_keep_order_and_skip_media_lookup_in_both_collection_modes() {
    let dir = TestDirectory::new();
    let root = dir.0.join("Data");
    let cache = dir.0.join("Image");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&cache).unwrap();
    let image = cache.join("nested.png");
    fs::write(&image, b"synthetic cache").unwrap();
    let resource = b"synthetic-private-resource";
    let image_data = test_protobuf_bytes(&[(1, resource), (2, b"nested.png")]);
    let extra = test_protobuf_bytes(&[(
        8,
        &test_protobuf_bytes(&[(1, resource), (1, image.to_str().unwrap().as_bytes())]),
    )]);
    let mut rich = fragment(5, "成员甲");
    rich.extend(fragment(0, " 合成正文\n<script>"));
    rich.extend(fragment(3, "[微笑]"));
    let first = entry("乙", 101, &rich);
    let mixed = test_protobuf_bytes(&[
        (1, &test_protobuf_bytes(&[(101, &fragment(0, "图文内容"))])),
        (1, &test_protobuf_bytes(&[(103, &image_data)])),
    ]);
    let nested = test_protobuf_bytes(&[(1, &entry("丙", 107, &mixed)), (2, "群聊".as_bytes())]);
    let file = test_protobuf_bytes(&[(1, resource), (202, b"report.pdf")]);
    let link = test_protobuf_bytes(&[(1, resource), (3, "合成链接".as_bytes())]);
    let title_only = test_protobuf_bytes(&[(2, "群聊".as_bytes())]);
    let mut deep = nested.clone();
    for _ in 0..6 {
        deep = test_protobuf_bytes(&[(1, &entry("丙", 107, &deep))]);
    }
    let mut chat = test_protobuf_bytes(&[
        (1, &first),
        (1, &first),
        (1, &entry("甲", 103, &image_data)),
        (1, &entry("乙", 107, &nested)),
        (1, &entry("乙", 102, &file)),
        (1, &entry("乙", 105, &link)),
        (1, &entry("甲", 106, resource)),
        (1, &entry("乙", 199, resource)),
        (1, &entry("甲", 107, &title_only)),
        (1, &entry("甲", 107, &deep)),
        (2, "甲和乙".as_bytes()),
    ]);
    for _ in 0..8 {
        chat.extend(test_protobuf_bytes(&[(1, &first)]));
    }
    chat.extend(test_protobuf_bytes(&[(
        1,
        &entry("甲", 101, &fragment(0, "最后一条 demo@example.org")),
    )]));
    let text_only = test_protobuf_bytes(&[(1, &first), (2, "甲和乙的聊天记录".as_bytes())]);
    let source = fixture_source(root, cache, &[chat, text_only, vec![10, 99, 1]], &extra);
    for full in [false, true] {
        let export = collect_candidate_with_options(
            source.clone(),
            dir.0.join("work"),
            None,
            authorization(),
            MediaCollectionOptions {
                include_images: full,
                include_files: full,
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            (
                export.message_count,
                export.media_count,
                export.missing_media_count
            ),
            (3, 0, 0)
        );
        assert!(export.media_blobs.is_empty());
        let messages = &export.batches[0].messages;
        let card = &messages[0];
        assert!(card.is_forwarded_chat());
        let items = card.raw_payload["forwarded_chat"]["items"]
            .as_array()
            .unwrap();
        assert_eq!(items.len(), 19);
        assert_eq!(items[0], items[1]);
        assert_eq!(items[0]["sent_at_utc"], "2023-11-14T22:13:20Z");
        assert_eq!(items[2]["text"], "[图片]");
        assert_eq!(items[3]["text"], "群聊的聊天记录\n丙：图文内容\n[图片]");
        assert_eq!(items[4]["text"], "[文件] report.pdf");
        assert_eq!(items[5]["text"], "[链接] 合成链接");
        assert_eq!(items[6]["text"], "[表情]");
        assert_eq!(items[7]["text"], "[暂不支持的消息]");
        assert_eq!(items[8]["text"], "群聊的聊天记录\n[未包含消息明细]");
        assert!(
            items[9]["text"]
                .as_str()
                .unwrap()
                .ends_with("[嵌套聊天记录]")
        );
        let body = card.body_text.as_deref().unwrap();
        assert!(body.starts_with("甲和乙的聊天记录\n乙：成员甲 合成正文\n<script>[微笑]"));
        assert_eq!(body.matches("合成正文").count(), 10);
        assert!(body.ends_with("甲：最后一条 demo@example.org"));
        assert!(messages[1].is_forwarded_chat());
        assert_eq!(
            messages[1].raw_payload["forwarded_chat"]["title"],
            "甲和乙的聊天记录"
        );
        assert_eq!(messages[2].message_type, MessageType::Unsupported);
        let json = serde_json::to_string(&export).unwrap();
        for hidden in [
            "avatar.png",
            "nested.png",
            "synthetic-private-resource",
            "media_path",
        ] {
            assert!(!json.contains(hidden));
        }
        let path = dir.0.join(format!("chat-{full}.json"));
        archive_transfer::write_importable_json(&export, &path).unwrap();
        let imported = archive_transfer::read_json(&path).unwrap();
        assert_eq!(
            imported.batches[0].messages[0].raw_payload,
            card.raw_payload
        );
        let redacted = redact_sensitive_export(export).unwrap();
        assert!(
            !serde_json::to_string(&redacted)
                .unwrap()
                .contains("demo@example.org")
        );
        let file = dir.0.join(format!("chat-{full}.html"));
        archive_transfer::write_html(&redacted, &file).unwrap();
        let html = fs::read_to_string(file).unwrap();
        assert!(html.contains("合并转发") && html.contains("最后一条"));
        assert!(html.contains("&lt;script&gt;") && !html.contains("<script>"));
    }
}

fn fixture_source(
    root: PathBuf,
    cache: PathBuf,
    rows: &[Vec<u8>],
    extra: &[u8],
) -> SourceCandidate {
    let database = root.join("message.db");
    let db = Connection::open(&database).unwrap();
    db.execute_batch("CREATE TABLE message_table(send_time INTEGER, conversation_id TEXT, sender_id TEXT, content_type INTEGER, content BLOB, local_extra_content BLOB)").unwrap();
    for (i, content) in rows.iter().enumerate() {
        db.execute(
            "INSERT INTO message_table VALUES (?1,'R:fixture','sender',4,?2,?3)",
            rusqlite::params![1_700_000_100 + i as i64, content, extra],
        )
        .unwrap();
    }
    drop(db);
    SourceCandidate {
        source_id: "fixture".into(),
        display_path: "fixture".into(),
        root_path: root,
        databases: vec![archive_domain::SourceDatabase {
            kind: "message".into(),
            path: database,
            wal_path: None,
            shm_path: None,
            encrypted: false,
            page_size_hint: Some(4096),
        }],
        media_roots: vec![cache],
        client_version: None,
        capability: SourceCapability::Supported,
    }
}

fn image_fields(original: &[u8], thumbnail: Option<&[u8]>) -> Vec<u8> {
    let mut fields = test_protobuf_bytes(&[
        (1, b"private-resource"),
        (2, b"same.gif"),
        (8, b"0123456789abcdef0123456789abcdef"),
    ]);
    for (length_tag, digest_tag, mut bytes) in [(4, 10, Some(original)), (27, 30, thumbnail)] {
        let Some(ref mut data) = bytes else { continue };
        write_test_varint(length_tag << 3, &mut fields);
        write_test_varint(data.len() as u64, &mut fields);
        let digest = source_windows::voice::media_md5(data)
            .unwrap()
            .to_uppercase();
        fields.extend(test_protobuf_bytes(&[(digest_tag, digest.as_bytes())]));
    }
    fields
}

#[test]
fn forwarded_images_match_local_bytes_in_order_and_roundtrip() {
    use sha2::{Digest, Sha256};
    let dir = TestDirectory::new();
    let root = dir.0.join("Data");
    let cache = dir.0.join("Cache/Image");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(cache.join("month")).unwrap();
    let png = hex::decode("89504e470d0a1a0a0000000d4948445200000001000000010804000000b51c0c020000000b4944415478da63fcff1f0003030200ef9ad22a0000000049454e44ae426082").unwrap();
    let gif = hex::decode("47494638396101000100800000000000ffffff2c00000000010001000002024401003b")
        .unwrap();
    let mut absent = gif.clone();
    absent[13] = 0x33;
    let invalid = b"not a real image";
    fs::write(root.join("same.gif"), &absent).unwrap();
    fs::write(cache.join("same.gif"), &gif).unwrap();
    fs::write(cache.join("month/random.dat"), &png).unwrap();
    fs::write(cache.join("bad.gif"), invalid).unwrap();
    let original = image_fields(&png, Some(&gif));
    let mixed = fragment(0, "\n试验 demo@example.org\n[图片]");
    // The rich text contains a literal placeholder before two real images.
    let mut child = entry("丙", 101, &mixed);
    child.extend(test_protobuf_bytes(&[
        (103, &original),
        (103, &image_fields(&absent, Some(&gif))),
    ]));
    let nested = test_protobuf_bytes(&[
        (1, &child),
        (1, &entry("丁", 103, &original)),
        (2, "群聊".as_bytes()),
    ]);
    let card = test_protobuf_bytes(&[
        (1, &entry("甲", 103, &image_fields(&absent, None))),
        (1, &entry("乙", 107, &nested)),
        (1, &entry("甲", 103, &image_fields(invalid, None))),
    ]);
    let source = fixture_source(root, cache, &[card], &[]);
    let collect = |images, files, sink: Option<&wecom_archive_server::LocalCollectionMediaSink>| {
        collect_candidate_with_options(
            source.clone(),
            dir.0.join("work"),
            None,
            authorization(),
            MediaCollectionOptions {
                include_images: images,
                include_files: files,
            },
            sink,
            None,
        )
        .unwrap()
    };
    for files in [false, true] {
        let export = collect(false, files, None);
        assert_eq!((export.media_count, export.missing_media_count), (5, 5));
        assert!(export.media_blobs.is_empty());
        assert!(
            export.batches[0].messages[0]
                .media
                .iter()
                .all(|m| m.content_hash.is_none())
        );
    }
    let export = collect(true, false, None);
    assert_eq!((export.media_count, export.missing_media_count), (5, 2));
    assert_eq!(export.media_blobs.len(), 2);
    let message = &export.batches[0].messages[0];
    assert!(message.is_forwarded_chat());
    let item = &message.raw_payload["forwarded_chat"]["items"][1];
    assert_eq!(
        item["text"],
        "群聊的聊天记录\n丙：试验 demo@example.org\n[图片]\n[图片]\n[图片]\n丁：[图片]"
    );
    assert_eq!(
        item["images"],
        serde_json::json!([
            {"line":3,"media_ordinal":1},{"line":4,"media_ordinal":2},{"line":5,"media_ordinal":3}
        ])
    );
    let png_hash = hex::encode(Sha256::digest(&png));
    let gif_hash = hex::encode(Sha256::digest(&gif));
    assert_eq!(
        message
            .media
            .iter()
            .map(|m| m.content_hash.as_ref())
            .collect::<Vec<_>>(),
        [
            None,
            Some(&png_hash),
            Some(&gif_hash),
            Some(&png_hash),
            None
        ]
    );
    assert_eq!(message.media[1].mime_type.as_deref(), Some("image/png"));
    assert_eq!(message.media[2].mime_type.as_deref(), Some("image/gif"));
    let stored = dir.0.join("stored");
    fs::create_dir(&stored).unwrap();
    let destination = stored.clone();
    let sink: wecom_archive_server::LocalCollectionMediaSink = Arc::new(move |path, hash, size| {
        let bytes = fs::read(path).unwrap();
        assert_eq!(bytes.len() as u64, size);
        assert_eq!(hex::encode(Sha256::digest(&bytes)), hash);
        fs::write(destination.join(hash), bytes).unwrap();
        Ok(())
    });
    let streamed = collect(true, true, Some(&sink));
    assert!(streamed.media_blobs.is_empty());
    assert_eq!(streamed.batches[0].messages[0].media, message.media);
    assert_eq!(fs::read(stored.join(png_hash)).unwrap(), png);
    assert_eq!(fs::read(stored.join(gif_hash)).unwrap(), gif);
    let redacted = redact_sensitive_export(export.clone()).unwrap();
    let path = dir.0.join("forwarded-images.json");
    archive_transfer::write_importable_json(&redacted, &path).unwrap();
    let imported = archive_transfer::read_json(&path).unwrap();
    let json = serde_json::to_string(&imported).unwrap();
    for hidden in [
        "demo@example.org",
        "private-resource",
        "same.gif",
        "random.dat",
        "0123456789abcdef0123456789abcdef",
    ] {
        assert!(!json.contains(hidden));
    }
    assert_eq!(imported.batches[0].messages[0].media, message.media);
    assert_eq!(
        imported.batches[0].messages[0].raw_payload["forwarded_chat"]["image_sources"],
        message.raw_payload["forwarded_chat"]["image_sources"]
    );
    assert_eq!(
        imported.batches[0].messages[0].raw_payload["forwarded_chat"]["items"][1]["images"],
        item["images"]
    );
    assert_eq!(imported.media_blobs, export.media_blobs);
}

fn typed_attachment(kind: u8, name: &str, bytes: &[u8]) -> Vec<u8> {
    let mut fields = test_protobuf_bytes(&[(2, name.as_bytes())]);
    fields.extend(image_fields(bytes, None));
    let mut item = entry("甲", 103, &fields);
    // Protobuf field 5 can follow the field 103 payload.
    item.extend([5 << 3, kind]);
    item
}

fn jpeg() -> Vec<u8> {
    // One 1x1 grayscale baseline scan with a zero DC coefficient.
    hex::decode(concat!(
        "ffd8ffdb004300",
        "0101010101010101010101010101010101010101010101010101010101010101",
        "0101010101010101010101010101010101010101010101010101010101010101",
        "ffc0000b080001000101011100ffc40026",
        "000100000000000000000000000000000000",
        "100100000000000000000000000000000000",
        "ffda0008010100003f003fffd9"
    ))
    .unwrap()
}

#[test]
fn mixed_forwarded_files_and_images_follow_independent_collection_settings() {
    use sha2::{Digest, Sha256};
    let dir = TestDirectory::new();
    let root = dir.0.join("Data");
    let images = dir.0.join("Cache/Image");
    let files = dir.0.join("File");
    for path in [&root, &images, &files] {
        fs::create_dir_all(path).unwrap();
    }
    let png = hex::decode("89504e470d0a1a0a0000000d4948445200000001000000010804000000b51c0c020000000b4944415478da63fcff1f0003030200ef9ad22a0000000049454e44ae426082").unwrap();
    let document = b"%PDF-1.4\nsynthetic\n%%EOF";
    let missing = b"different";
    let mut original = jpeg();
    original.extend_from_slice(b"synthetic trailer");
    fs::write(files.join("renamed.dat"), document).unwrap();
    fs::write(files.join("renamed-2.dat"), &png).unwrap();
    fs::write(files.join("missing.txt"), b"same size").unwrap();
    fs::write(images.join("missing.txt"), missing).unwrap();
    fs::write(images.join("unknown.dat"), &original).unwrap();
    let nested = test_protobuf_bytes(&[
        (1, &typed_attachment(15, "photo.png", &png)),
        (1, &typed_attachment(14, "name.jpg", &original)),
        (1, &typed_attachment(20, "second.pdf", document)),
    ]);
    let card = test_protobuf_bytes(&[
        (1, &typed_attachment(15, "report.pdf", document)),
        (1, &entry("乙", 107, &nested)),
        (1, &typed_attachment(20, "missing.txt", missing)),
        (1, &typed_attachment(15, "../unsafe.pdf", document)),
        (1, &typed_attachment(99, "unknown", &original)),
    ]);
    let mut source = fixture_source(root, images, &[card], &[]);
    source.media_roots.push(files);
    let stored = dir.0.join("stored");
    fs::create_dir(&stored).unwrap();
    let destination = stored.clone();
    let sink: wecom_archive_server::LocalCollectionMediaSink = Arc::new(move |path, hash, size| {
        let bytes = fs::read(path).unwrap();
        assert_eq!(size, bytes.len() as u64);
        assert_eq!(hash, hex::encode(Sha256::digest(&bytes)));
        fs::write(destination.join(hash), bytes).unwrap();
        Ok(())
    });
    for (include_images, include_files, stream) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (true, true, false),
        (true, true, true),
    ] {
        let export = collect_candidate_with_options(
            source.clone(),
            dir.0.join("work"),
            None,
            authorization(),
            MediaCollectionOptions {
                include_images,
                include_files,
            },
            stream.then_some(&sink),
            None,
        )
        .unwrap();
        let card = &export.batches[0].messages[0];
        let items = &card.raw_payload["forwarded_chat"]["items"];
        assert_eq!(items[0]["text"], "[文件] report.pdf");
        assert_eq!(items[0]["files"][0]["media_ordinal"], 1);
        assert_eq!(
            items[1]["text"],
            "甲：[文件] photo.png\n甲：[图片]\n甲：[文件] second.pdf"
        );
        assert_eq!(
            items[1]["images"],
            serde_json::json!([{"line":1,"media_ordinal":0}])
        );
        assert_eq!(
            items[1]["files"],
            serde_json::json!([{"line":0,"media_ordinal":2},{"line":2,"media_ordinal":3}])
        );
        assert_eq!(items[2]["text"], "[文件] missing.txt");
        assert_eq!(items[3]["text"], "[文件]");
        assert_eq!(items[4]["text"], "[附件]");
        assert_eq!(card.media.len(), 5);
        assert_eq!(card.media[4].original_name.as_deref(), Some("missing.txt"));
        assert!(card.media[4].content_hash.is_none());
        for (index, bytes, enabled, mime) in [
            (0, original.as_slice(), include_images, "image/jpeg"),
            (
                1,
                document.as_slice(),
                include_files,
                "application/octet-stream",
            ),
            (2, png.as_slice(), include_files, "image/png"),
            (
                3,
                document.as_slice(),
                include_files,
                "application/octet-stream",
            ),
        ] {
            let media = &card.media[index];
            if !enabled {
                assert!(media.content_hash.is_none());
                assert_eq!(media.missing_reason.as_deref(), Some("metadata_only"));
                continue;
            }
            let hash = hex::encode(Sha256::digest(bytes));
            assert_eq!(media.content_hash.as_ref(), Some(&hash));
            assert_eq!(media.mime_type.as_deref(), Some(mime));
            if stream {
                assert_eq!(fs::read(stored.join(&hash)).unwrap(), bytes);
            }
        }
        assert_eq!(card.media[3].original_name.as_deref(), Some("second.pdf"));
        let count = usize::from(include_images) + 2 * usize::from(include_files);
        assert_eq!(export.media_blobs.len(), if stream { 0 } else { count });
        let json = serde_json::to_string(&export).unwrap();
        assert!(
            !json.contains("unsafe.pdf")
                && !json.contains("renamed.dat")
                && !json.contains("private-resource")
        );
        if include_files && include_images && !stream {
            let path = dir.0.join("mixed.json");
            let redacted = redact_sensitive_export(export.clone()).unwrap();
            archive_transfer::write_importable_json(&redacted, &path).unwrap();
            let imported = archive_transfer::read_json(&path).unwrap();
            assert_eq!(imported.batches[0].messages[0].media, card.media);
            assert_eq!(
                imported.batches[0].messages[0].raw_payload,
                card.raw_payload
            );
        }
    }
}

#[test]
fn forwarded_jpeg_uses_the_outer_end_and_keeps_complete_matching_bytes() {
    use source_windows::image::image_mime;
    let dir = TestDirectory::new();
    let root = dir.0.join("Data");
    let images = dir.0.join("Images");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&images).unwrap();
    let image = jpeg();
    let mut valid = image.clone();
    // The second JPEG exceeds 64 KiB, with an embedded EOI in each APP segment.
    valid.extend([0xff, 0xd8]);
    for _ in 0..2 {
        valid.extend([0xff, 0xe1, 0x90, 0x00, 0xff, 0xd9]);
        valid.extend(std::iter::repeat_n(0, 0x9000 - 4));
    }
    valid.extend(&image[2..]);
    valid.extend([0x42; 64]);
    assert_eq!(
        image_mime(&mut std::io::Cursor::new(&valid), valid.len() as u64).unwrap(),
        None
    );
    let mut truncated = valid[..valid.len() - 66].to_vec();
    truncated.extend([0; 9]);
    let mut too_long = image.clone();
    too_long.extend(std::iter::repeat_n(0, 65537));
    let invalid = vec![
        0xff, 0xd8, 0xff, 0xe1, 0, 6, 0, 0, 0xff, 0xd9, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let mut card = Vec::new();
    for (i, bytes) in [&valid, &truncated, &too_long, &invalid]
        .into_iter()
        .enumerate()
    {
        fs::write(images.join(format!("{i}.jpg")), bytes).unwrap();
        card.extend(test_protobuf_bytes(&[(
            1,
            &typed_attachment(14, "image.jpg", bytes),
        )]));
    }
    let source = fixture_source(root, images, &[card], &[]);
    let export = collect_candidate_with_options(
        source,
        dir.0.join("work"),
        None,
        authorization(),
        MediaCollectionOptions {
            include_images: true,
            include_files: false,
        },
        None,
        None,
    )
    .unwrap();
    assert_eq!((export.media_count, export.missing_media_count), (4, 3));
    assert_eq!(export.media_blobs.len(), 1);
    assert_eq!(export.media_blobs[0].content_hex, hex::encode(valid));
}

#[test]
fn incremental_forwarded_preview_requires_a_unique_primary_reference_to_a_smaller_jpeg() {
    let dir = TestDirectory::new();
    let root = dir.0.join("Data");
    let cache = dir.0.join("Cache/Image");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&cache).unwrap();
    let preview = jpeg();
    let first = cache.join("preview1.jpg");
    let second = cache.join("preview2.jpg");
    let outside = root.join("outside.jpg");
    let invalid = cache.join("invalid.jpg");
    for path in [&first, &second, &outside] {
        fs::write(path, &preview).unwrap();
    }
    fs::write(&invalid, b"not an image").unwrap();
    let originals = (0..11u8)
        .map(|index| vec![index; preview.len() + 100])
        .collect::<Vec<_>>();
    let mut card = Vec::new();
    for original in &originals {
        card.extend(test_protobuf_bytes(&[(
            1,
            &typed_attachment(14, "preview1.jpg", original),
        )]));
    }
    card.extend(test_protobuf_bytes(&[
        (1, &typed_attachment(14, "preview1.jpg", &originals[0])),
        (1, &typed_attachment(101, "preview1.jpg", &originals[0])),
        (1, &typed_attachment(14, "preview1.jpg", &preview[..40])),
    ]));
    let source = fixture_source(root, cache, &[card], &[]);
    let db = Connection::open(&source.databases[0].path).unwrap();
    db.execute_batch("ALTER TABLE message_table ADD COLUMN extra_content BLOB; ALTER TABLE message_table ADD COLUMN is_recalled INTEGER DEFAULT 0").unwrap();
    let primary = b"private-resource";
    let pair = |resource: &[u8], path: &std::path::Path| {
        test_protobuf_bytes(&[(1, resource), (1, path.to_str().unwrap().as_bytes())])
    };
    let local = |path: &std::path::Path| test_protobuf_bytes(&[(8, &pair(primary, path))]);
    let insert = |content: &[u8], extra: &[u8], local_extra: &[u8], recalled: bool| {
        db.execute(
            "INSERT INTO message_table VALUES (1700000000,'R:earlier','sender',14,?1,?2,?3,?4)",
            rusqlite::params![content, local_extra, extra, recalled],
        )
        .unwrap();
    };
    let fields = |i: usize| image_fields(&originals[i], None);
    insert(&fields(0), &[], &local(&first), false);
    insert(
        &fields(1),
        &test_protobuf_bytes(&[(1, &pair(primary, &first))]),
        &[],
        false,
    );
    insert(
        &fields(2),
        &[],
        &test_protobuf_bytes(&[(8, &pair(b"secondary", &first))]),
        false,
    );
    insert(&fields(3), &local(&first), &local(&second), false);
    insert(&fields(4), &[], &local(&outside), false);
    insert(&fields(5), &[], &local(&first), true);
    insert(&fields(6), &[], &local(&invalid), false);
    // A matching filename, size, or digest alone cannot identify an original.
    let mut wrong_length = fields(7);
    wrong_length.extend([4 << 3, 42]);
    insert(&wrong_length, &[], &local(&first), false);
    insert(
        &image_fields(&vec![44; originals[8].len()], None),
        &[],
        &local(&first),
        false,
    );
    let interrupted = test_protobuf_bytes(&[
        (1, primary),
        (2, b"gap"),
        (1, first.to_str().unwrap().as_bytes()),
    ]);
    insert(
        &fields(9),
        &[],
        &test_protobuf_bytes(&[(8, &interrupted)]),
        false,
    );
    let mut empty = test_protobuf_bytes(&[(1, &[])]);
    empty.extend(fields(10));
    insert(
        &empty,
        &[],
        &test_protobuf_bytes(&[(8, &pair(&[], &first))]),
        false,
    );
    insert(
        &image_fields(&preview[..40], None),
        &[],
        &local(&first),
        false,
    );
    drop(db);
    for enabled in [false, true] {
        let export = collect_candidate_with_options_since(
            source.clone(),
            dir.0.join("work"),
            None,
            authorization(),
            CollectionReadOptions {
                media_options: MediaCollectionOptions {
                    include_images: enabled,
                    include_files: false,
                },
                since_unix_ms: Some(1_700_000_050_000),
                ..CollectionReadOptions::default()
            },
        )
        .unwrap();
        assert_eq!(export.message_count, 1);
        assert_eq!(export.media_count, 14);
        let message = &export.batches[0].messages[0];
        let sources = &message.raw_payload["forwarded_chat"]["image_sources"];
        for (i, media) in message.media.iter().enumerate() {
            let resolved = enabled && matches!(i, 0 | 1 | 11);
            assert_eq!(media.content_hash.is_some(), resolved, "index {i}");
            assert_eq!(sources[i]["linked_preview"] == true, resolved);
            if resolved {
                assert_eq!(media.original_name.as_deref(), Some("转发预览图.jpeg"));
                assert_eq!(media.size_bytes, Some(preview.len() as u64));
            }
        }
        assert_eq!(export.media_blobs.len(), usize::from(enabled));
        if enabled {
            assert_eq!(export.media_blobs[0].content_hex, hex::encode(&preview));
        }
        let output = serde_json::to_string(&export).unwrap();
        assert!(
            !output.contains("preview1.jpg")
                && !output.contains("private-resource")
                && !output.contains("R:earlier")
        );
    }
}
