use super::{MediaCollectionOptions, MediaResolver, cache_paths};
use crate::collection::unsupported_source_schema;
use crate::source_messages::forwarded::{ContentId, FileSource, ImageSource, original_id};
use crate::source_sql::{sqlite_value_to_bool, sqlite_value_to_bytes};
use crate::state::CommandError;
use archive_domain::{MediaBlobV1, MediaIntegrity, MediaRefV1, MessageV1, valid_media_file_name};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use source_windows::image::{
    MediaFolder, forwarded_image_mime, image_mime, index_by_size, jpeg_end,
};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use wecom_archive_server::LocalCollectionMediaSink;

const MAX_IMAGE_SIZE: u64 = 64 * 1024 * 1024;

pub(super) fn collect(
    resolver: &MediaResolver,
    message: &mut MessageV1,
    options: MediaCollectionOptions,
    sink: Option<&LocalCollectionMediaSink>,
) -> Result<Vec<MediaBlobV1>, CommandError> {
    let mut blobs = Vec::new();
    let chat = &message.raw_payload["forwarded_chat"];
    // Keep ordinals stable even if only some entries are cached or requested.
    let mut images = HashMap::<ImageSource, usize>::new();
    for value in chat["image_sources"].as_array().into_iter().flatten() {
        let mut media = missing(None, options.include_images);
        if options.include_images
            && let Ok(source) = ImageSource::deserialize(value)
        {
            if let Some(&index) = images.get(&source) {
                message.media.push(message.media[index].clone());
                continue;
            }
            for (id, label) in [
                (source.original, "转发图片"),
                (source.thumbnail, "转发缩略图"),
            ] {
                if let Some(id) = id
                    && let Some(image) = resolve(resolver, id, MediaFolder::Images, sink.is_none())
                {
                    media = image.archive_image(label, sink, &mut blobs)?;
                    break;
                }
            }
            images.insert(source, message.media.len());
        }
        message.media.push(media);
    }
    let mut files = HashMap::<ContentId, usize>::new();
    for value in chat["file_sources"].as_array().into_iter().flatten() {
        let Some(source) = FileSource::deserialize(value)
            .ok()
            .filter(|f| valid_media_file_name(&f.name))
        else {
            message.media.push(missing(None, options.include_files));
            continue;
        };
        let mut media = missing(Some(source.name.clone()), options.include_files);
        if options.include_files {
            if let Some(&index) = files.get(&source.original) {
                media = message.media[index].clone();
                media.original_name = Some(source.name);
            } else {
                if let Some(file) = resolve(
                    resolver,
                    source.original,
                    MediaFolder::Files,
                    sink.is_none(),
                ) {
                    media = file.archive(source.name, sink, &mut blobs)?;
                }
                files.insert(source.original, message.media.len());
            }
        }
        message.media.push(media);
    }
    Ok(blobs)
}

fn missing(name: Option<String>, enabled: bool) -> MediaRefV1 {
    MediaRefV1 {
        original_name: name,
        content_hash: None,
        mime_type: None,
        size_bytes: None,
        source_locator: "unavailable".into(),
        integrity: MediaIntegrity::Missing,
        missing_reason: Some(
            if enabled {
                "not_found_in_authorized_media_roots"
            } else {
                "metadata_only"
            }
            .into(),
        ),
        manual_supplement: None,
    }
}

struct CachedMedia {
    path: PathBuf,
    mime: &'static str,
    hash: String,
    size: u64,
    bytes: Option<Vec<u8>>,
}

impl CachedMedia {
    fn archive_image(
        self,
        label: &str,
        sink: Option<&LocalCollectionMediaSink>,
        blobs: &mut Vec<MediaBlobV1>,
    ) -> Result<MediaRefV1, CommandError> {
        let extension = self.mime.trim_start_matches("image/");
        self.archive(format!("{label}.{extension}"), sink, blobs)
    }

    fn archive(
        self,
        name: String,
        sink: Option<&LocalCollectionMediaSink>,
        blobs: &mut Vec<MediaBlobV1>,
    ) -> Result<MediaRefV1, CommandError> {
        let Self {
            path,
            hash,
            size,
            mime,
            bytes,
        } = self;
        if let Some(sink) = sink {
            sink(&path, &hash, size).map_err(|_| CommandError {
                code: "MEDIA_STORE_FAILED",
                message: "媒体文件写入归档失败。".into(),
                recoverable: true,
            })?;
        } else if let Some(bytes) = bytes {
            blobs.push(MediaBlobV1 {
                content_hash: hash.clone(),
                original_name: Some(name.clone()),
                mime_type: Some(mime.into()),
                size_bytes: size,
                content_hex: hex::encode(bytes),
            });
        }
        Ok(MediaRefV1 {
            original_name: Some(name),
            content_hash: Some(hash.clone()),
            mime_type: Some(mime.into()),
            size_bytes: Some(size),
            source_locator: format!("sha256:{hash}"),
            integrity: MediaIntegrity::Verified,
            missing_reason: None,
            manual_supplement: None,
        })
    }
}

fn authorized_path(
    resolver: &MediaResolver,
    path: PathBuf,
    folder: MediaFolder,
) -> Option<PathBuf> {
    let allowed = |path: &PathBuf| {
        resolver
            .forwarded_roots
            .iter()
            .any(|root| folder.accepts(root) && path.starts_with(root))
    };
    resolver.authorized_file(path).filter(allowed)
}

fn resolve(
    resolver: &MediaResolver,
    id: ContentId,
    folder: MediaFolder,
    embed: bool,
) -> Option<CachedMedia> {
    let index = match folder {
        MediaFolder::Images if (14..=MAX_IMAGE_SIZE).contains(&id.size) => &resolver.images_by_size,
        MediaFolder::Files if id.size > 0 && id.size <= i64::MAX as u64 => &resolver.files_by_size,
        _ => return None,
    };
    let files = index.get_or_init(|| index_by_size(&resolver.forwarded_roots, folder));
    files.get(&id.size)?.iter().find_map(|candidate| {
        let path = authorized_path(resolver, candidate.clone(), folder)?;
        match folder {
            MediaFolder::Images => read_image(path, id, false),
            MediaFolder::Files => read_file(path, id, embed),
        }
    })
}

fn read_image(path: PathBuf, id: ContentId, preview: bool) -> Option<CachedMedia> {
    let file = File::open(&path).ok()?;
    let size = file.metadata().ok()?.len();
    if !(14..=MAX_IMAGE_SIZE).contains(&size)
        || (preview && size >= id.size)
        || (!preview && size != id.size)
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(size + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != size {
        return None;
    }
    let mime = if preview {
        if jpeg_end(&bytes)? != bytes.len() {
            return None;
        }
        "image/jpeg"
    } else {
        let md5 = source_windows::voice::media_md5(&mut bytes.as_slice()).ok()?;
        if ContentId::fingerprint(&md5) != id.fingerprint {
            return None;
        }
        forwarded_image_mime(&bytes)?
    };
    Some(CachedMedia {
        path,
        mime,
        hash: hex::encode(Sha256::digest(&bytes)),
        size,
        bytes: Some(bytes),
    })
}

// Feed both digests from one bounded stream, including for large local attachments.
struct FileReader {
    input: std::io::Take<File>,
    sha: Sha256,
    bytes: Option<Vec<u8>>,
}

impl Read for FileReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let len = self.input.read(buf)?;
        self.sha.update(&buf[..len]);
        if let Some(bytes) = &mut self.bytes {
            bytes.extend_from_slice(&buf[..len]);
        }
        Ok(len)
    }
}

fn read_file(path: PathBuf, id: ContentId, embed: bool) -> Option<CachedMedia> {
    let mut file = File::open(&path).ok()?;
    if file.metadata().ok()?.len() != id.size || (embed && id.size > 512 * 1024 * 1024) {
        return None;
    }
    let mime = if id.size <= MAX_IMAGE_SIZE {
        use std::io::Seek;
        let mime = image_mime(&mut file, id.size).ok()?;
        file.rewind().ok()?;
        mime.unwrap_or("application/octet-stream")
    } else {
        "application/octet-stream"
    };
    let mut reader = FileReader {
        input: file.take(id.size + 1),
        sha: Sha256::new(),
        bytes: embed.then(Vec::new),
    };
    let md5 = source_windows::voice::media_md5(&mut reader).ok()?;
    if reader.input.limit() != 1 || ContentId::fingerprint(&md5) != id.fingerprint {
        return None;
    }
    Some(CachedMedia {
        path,
        mime,
        hash: hex::encode(reader.sha.finalize()),
        size: id.size,
        bytes: reader.bytes,
    })
}

pub(crate) fn resolve_linked_previews(
    connection: &rusqlite::Connection,
    query: &str,
    resolver: &MediaResolver,
    messages: &mut [MessageV1],
    sink: Option<&LocalCollectionMediaSink>,
) -> Result<Vec<MediaBlobV1>, CommandError> {
    let mut pending = HashMap::<ContentId, Vec<(usize, usize)>>::new();
    for (index, message) in messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.is_forwarded_chat())
    {
        let Some(sources) = message.raw_payload["forwarded_chat"]["image_sources"].as_array()
        else {
            continue;
        };
        for (ordinal, (value, media)) in sources.iter().zip(&message.media).enumerate() {
            if media.integrity == MediaIntegrity::Missing
                && let Ok(source) = ImageSource::deserialize(value)
                && source.allow_linked_preview
                && let Some(id) = source.original
            {
                pending.entry(id).or_default().push((index, ordinal));
            }
        }
    }
    let mut blobs = Vec::new();
    if pending.is_empty() {
        return Ok(blobs);
    }

    // The originating image can predate the incremental collection window.
    let mut paths = HashMap::<ContentId, HashSet<PathBuf>>::new();
    let sql_error = |_| unsupported_source_schema();
    let mut statement = connection.prepare(query).map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        if sqlite_value_to_bool(row.get_ref(3).map_err(sql_error)?) {
            continue;
        }
        let content = sqlite_value_to_bytes(row.get_ref(0).map_err(sql_error)?);
        let Some(id) = original_id(&content).filter(|id| pending.contains_key(id)) else {
            continue;
        };
        let extra = sqlite_value_to_bytes(row.get_ref(1).map_err(sql_error)?);
        let local = sqlite_value_to_bytes(row.get_ref(2).map_err(sql_error)?);
        for (secondary, path) in cache_paths(&content, &[&extra, &local]) {
            if !secondary && let Some(path) = authorized_path(resolver, path, MediaFolder::Images) {
                paths.entry(id).or_default().insert(path);
            }
        }
    }
    for (id, targets) in pending {
        let Some(candidates) = paths.remove(&id).filter(|paths| paths.len() == 1) else {
            continue;
        };
        let Some(preview) = candidates
            .into_iter()
            .next()
            .and_then(|path| read_image(path, id, true))
        else {
            continue;
        };
        let media = preview.archive_image("转发预览图", sink, &mut blobs)?;
        for (index, ordinal) in targets {
            let message = &mut messages[index];
            message.media[ordinal] = media.clone();
            message.raw_payload["forwarded_chat"]["image_sources"][ordinal]["linked_preview"] =
                true.into();
        }
    }
    Ok(blobs)
}
