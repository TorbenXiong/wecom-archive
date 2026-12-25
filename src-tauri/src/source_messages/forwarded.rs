use crate::source_protobuf::{
    ProtobufValue, clean_message_text, decode_wecom_rich_text, protobuf_fields,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const UNSUPPORTED: &str = "[暂不支持的消息]";
const MAX_NESTING: usize = 4;

#[derive(Serialize)]
struct ChatItem<'a> {
    sender: Option<&'a str>,
    sent_at_utc: Option<DateTime<Utc>>,
    #[serde(flatten)]
    body: Body,
}

#[derive(Serialize, Default)]
struct Body {
    text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    images: Vec<MediaPosition>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    files: Vec<MediaPosition>,
    #[serde(skip)]
    lines: usize,
}

#[derive(Serialize)]
struct MediaPosition {
    line: usize,
    media_ordinal: usize,
}

impl Body {
    fn push(&mut self, text: &str) {
        // Count the same lines that remain after clean_message_text trims the body.
        let text = if self.lines == 0 {
            text.trim_start()
        } else {
            text
        };
        if self.lines == 0 && text.is_empty() {
            return;
        }
        if self.lines > 0 {
            self.text.push('\n');
        }
        self.text.push_str(text);
        self.lines += 1 + text.matches('\n').count();
    }

    fn append(&mut self, other: Body, sender: Option<&str>) {
        for mut image in other.images {
            image.line += self.lines;
            self.images.push(image);
        }
        for mut file in other.files {
            file.line += self.lines;
            self.files.push(file);
        }
        match sender {
            Some(name) => self.push(&format!("{name}：{}", other.text)),
            None => self.push(&other.text),
        }
    }
}

#[derive(Default)]
struct Sources {
    images: Vec<ImageSource>,
    files: Vec<FileSource>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Hash)]
pub(crate) struct FileSource {
    pub(crate) name: String,
    pub(crate) original: ContentId,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Hash)]
pub(crate) struct ImageSource {
    pub(crate) original: Option<ContentId>,
    pub(crate) thumbnail: Option<ContentId>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) allow_linked_preview: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub(crate) struct ContentId {
    pub(crate) size: u64,
    // A binary identifier must survive text redaction during recollection.
    pub(crate) fingerprint: [u8; 32],
}

impl ContentId {
    pub(crate) fn fingerprint(md5: &str) -> [u8; 32] {
        Sha256::digest(md5.to_ascii_lowercase()).into()
    }

    fn parse(size: u64, digest: &[u8]) -> Option<Self> {
        let md5 = std::str::from_utf8(digest).ok()?;
        if size == 0 || md5.len() != 32 || !md5.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self {
            size,
            fingerprint: Self::fingerprint(md5),
        })
    }
}

pub(crate) fn original_id(raw: &[u8]) -> Option<ContentId> {
    media_source(raw, false)?.original
}

fn media_source(raw: &[u8], allow_linked_preview: bool) -> Option<ImageSource> {
    let (mut size, mut md5, mut thumb_size, mut thumb_md5) = (0, &[][..], 0, &[][..]);
    // Only these two length/digest pairs match local bytes. Other fields
    // include remote access material and untrusted display names.
    for (tag, value) in protobuf_fields(raw)? {
        match (tag, value) {
            (4, ProtobufValue::Integer(n)) => size = n,
            (10, ProtobufValue::Bytes(b)) => md5 = b,
            (27, ProtobufValue::Integer(n)) => thumb_size = n,
            (30, ProtobufValue::Bytes(b)) => thumb_md5 = b,
            _ => {}
        }
    }
    let original = ContentId::parse(size, md5);
    let thumbnail = ContentId::parse(thumb_size, thumb_md5);
    (original.is_some() || thumbnail.is_some()).then_some(ImageSource {
        original,
        thumbnail,
        allow_linked_preview,
    })
}

pub(super) fn chat_payload(raw: &[u8]) -> Option<Value> {
    let mut sources = Sources::default();
    let (title, mut items) = entries(raw, 0, &mut sources)?;
    // Existing image ordinals remain stable. Files follow the images in MessageV1.media.
    for item in &mut items {
        for file in &mut item.body.files {
            file.media_ordinal += sources.images.len();
        }
    }
    let mut chat = json!({"title": title.unwrap_or_else(|| "聊天记录".into()), "items": items});
    if !sources.images.is_empty() {
        chat["image_sources"] = json!(sources.images);
    }
    if !sources.files.is_empty() {
        chat["file_sources"] = json!(sources.files);
    }
    Some(json!({"forwarded_chat": chat}))
}

fn entries<'a>(
    raw: &'a [u8],
    depth: usize,
    sources: &mut Sources,
) -> Option<(Option<String>, Vec<ChatItem<'a>>)> {
    let mut title = None;
    let mut items = Vec::new();
    let mut recognized = false;
    for (tag, value) in protobuf_fields(raw)? {
        match (tag, value) {
            (1, ProtobufValue::Bytes(entry)) => {
                let item = chat_item(entry, depth, sources);
                recognized |= item.is_some();
                items.push(item.unwrap_or_else(|| ChatItem {
                    sender: None,
                    sent_at_utc: None,
                    body: Body {
                        text: UNSUPPORTED.into(),
                        ..Body::default()
                    },
                }));
            }
            (2, ProtobufValue::Bytes(bytes)) => {
                title = label(bytes).map(|name| {
                    if name.ends_with("聊天记录") {
                        name.to_owned()
                    } else {
                        format!("{name}的聊天记录")
                    }
                });
            }
            _ => {}
        }
    }
    if depth > 0 && items.is_empty() && title.is_some() {
        return Some((title, items));
    }
    recognized.then_some((title, items))
}

fn label(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?.trim();
    (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
}

fn chat_item<'a>(entry: &'a [u8], depth: usize, sources: &mut Sources) -> Option<ChatItem<'a>> {
    let mut sender = None;
    let mut sent_at = None;
    let mut body = Body::default();
    let mut sticker = false;
    // Only project display fields. The same envelopes contain avatars, resource URLs and IDs.
    let fields = protobuf_fields(entry)?;
    let kind = fields.iter().find_map(|(tag, value)| match (tag, value) {
        (5, ProtobufValue::Integer(kind)) => Some(*kind),
        _ => None,
    });
    for (tag, value) in fields {
        let bytes = match (tag, value) {
            (2, ProtobufValue::Integer(seconds)) => {
                sent_at = i64::try_from(seconds)
                    .ok()
                    .filter(|s| *s > 0)
                    .and_then(|s| DateTime::from_timestamp(s, 0));
                continue;
            }
            (_, ProtobufValue::Bytes(bytes)) => bytes,
            _ => continue,
        };
        match tag {
            11 => sender = label(bytes),
            101 => body.push(
                decode_wecom_rich_text(bytes)
                    .as_deref()
                    .unwrap_or(UNSUPPORTED),
            ),
            102 => body.push(&attachment_label(bytes, 202, "[文件]")),
            103 if matches!(kind, Some(15 | 20)) => {
                let name =
                    attachment_name(bytes, 2).filter(|s| archive_domain::valid_media_file_name(s));
                if let (Some(name), Some(original)) = (name, original_id(bytes)) {
                    body.files.push(MediaPosition {
                        line: body.lines,
                        media_ordinal: sources.files.len(),
                    });
                    sources.files.push(FileSource {
                        name: name.to_owned(),
                        original,
                    });
                }
                match name {
                    Some(name) => body.push(&format!("[文件] {name}")),
                    None => body.push("[文件]"),
                }
            }
            103 if matches!(kind, None | Some(14 | 101)) => {
                if let Some(image) = media_source(bytes, kind == Some(14)) {
                    body.images.push(MediaPosition {
                        line: body.lines,
                        media_ordinal: sources.images.len(),
                    });
                    sources.images.push(image);
                }
                body.push("[图片]");
            }
            103 => body.push("[附件]"),
            105 => body.push(&attachment_label(bytes, 3, "[链接]")),
            106 => sticker = true,
            107 if depth < MAX_NESTING => match nested_body(bytes, depth + 1, sources) {
                Some(nested) => body.append(nested, None),
                None => body.push(UNSUPPORTED),
            },
            107 => body.push("[嵌套聊天记录]"),
            _ => {}
        }
    }
    if !sticker && body.text.is_empty() && sender.is_none() {
        return None;
    }
    body.text = clean_message_text(&body.text)
        .unwrap_or_else(|| if sticker { "[表情]" } else { UNSUPPORTED }.into());
    Some(ChatItem {
        sender,
        sent_at_utc: sent_at,
        body,
    })
}

fn attachment_name(raw: &[u8], field: u64) -> Option<&str> {
    protobuf_fields(raw).and_then(|fields| {
        fields.into_iter().find_map(|(tag, value)| match value {
            ProtobufValue::Bytes(bytes) if tag == field => label(bytes),
            _ => None,
        })
    })
}

fn attachment_label(raw: &[u8], field: u64, kind: &str) -> String {
    match attachment_name(raw, field) {
        Some(name) if field == 202 && !archive_domain::valid_media_file_name(name) => kind.into(),
        Some(name) => format!("{kind} {name}"),
        None => kind.into(),
    }
}

fn nested_body(raw: &[u8], depth: usize, sources: &mut Sources) -> Option<Body> {
    // Field 107 can hold mixed fragments without authors or another chat with authors.
    let (title, items) = entries(raw, depth, sources)?;
    let mut body = Body::default();
    if let Some(title) = title {
        body.push(&title);
    }
    if items.is_empty() {
        body.push("[未包含消息明细]");
    }
    for item in items {
        body.append(item.body, item.sender);
    }
    Some(body)
}
