use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
pub enum MediaFolder {
    Images,
    Files,
}

impl MediaFolder {
    pub fn accepts(self, root: &Path) -> bool {
        let Some(name) = root.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        match name.to_ascii_lowercase().as_str() {
            "filestorage" | "msgattach" | "media" => true,
            "image" | "images" => matches!(self, Self::Images),
            "file" | "files" => matches!(self, Self::Files),
            _ => false,
        }
    }
}

pub fn media_root(path: &Path) -> Option<PathBuf> {
    if !MediaFolder::Images.accepts(path) && !MediaFolder::Files.accepts(path) {
        return None;
    }
    for parent in path
        .ancestors()
        .take_while(|parent| parent.file_name().is_some())
    {
        if is_link(&parent.symlink_metadata().ok()?) {
            return None;
        }
    }
    path.canonicalize().ok()
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

pub fn index_by_size(roots: &[PathBuf], folder: MediaFolder) -> BTreeMap<u64, Vec<PathBuf>> {
    let mut files = BTreeMap::<u64, Vec<PathBuf>>::new();
    for root in roots.iter().filter(|root| folder.accepts(root)) {
        for entry in walkdir::WalkDir::new(root)
            .follow_root_links(false)
            .max_depth(33)
            .into_iter()
            .filter_entry(|entry| {
                !entry.file_type().is_dir() || entry.metadata().is_ok_and(|meta| !is_link(&meta))
            })
            .filter_map(Result::ok)
        {
            if entry.file_type().is_file()
                && let Ok(meta) = entry.metadata()
                && !is_link(&meta)
            {
                files.entry(meta.len()).or_default().push(entry.into_path());
            }
        }
    }
    files
}

pub fn image_mime(
    file: &mut (impl Read + Seek),
    size: u64,
) -> std::io::Result<Option<&'static str>> {
    let mut header = [0_u8; 32];
    let used = size.min(header.len() as u64) as usize;
    file.read_exact(&mut header[..used])?;
    let mime = if size >= 57
        && header.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")
        && header[16..20] != [0; 4]
        && header[20..24] != [0; 4]
        && file_ends_with(file, b"\0\0\0\0IEND\xaeB`\x82")?
    {
        Some("image/png")
    } else if size >= 16
        && header.starts_with(&[0xff, 0xd8, 0xff])
        && file_ends_with(file, &[0xff, 0xd9])?
    {
        Some("image/jpeg")
    } else if size >= 14
        && (header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a"))
        && header[6..8] != [0; 2]
        && header[8..10] != [0; 2]
        && file_ends_with(file, &[0x3b])?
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

fn file_ends_with(file: &mut (impl Read + Seek), suffix: &[u8]) -> std::io::Result<bool> {
    let mut tail = [0_u8; 12];
    let tail = &mut tail[..suffix.len()];
    file.seek(SeekFrom::End(-(tail.len() as i64)))?;
    file.read_exact(tail)?;
    Ok(tail == suffix)
}

/// Only for forwarded images already matched by the full byte length and digest.
pub fn forwarded_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return image_mime(&mut std::io::Cursor::new(bytes), bytes.len() as u64).ok()?;
    }
    // A second complete JPEG can immediately follow the first. The size
    // bound applies to the trailing metadata after the last complete image.
    let mut rest = bytes;
    while rest.starts_with(&[0xff, 0xd8]) {
        rest = &rest[jpeg_end(rest)?..];
    }
    (rest.len() <= 64 * 1024).then_some("image/jpeg")
}

/// Return the end of the outer JPEG, skipping embedded EXIF thumbnails and
/// escaped marker bytes in entropy-coded scans.
pub fn jpeg_end(bytes: &[u8]) -> Option<usize> {
    let mut data = bytes.strip_prefix(&[0xff, 0xd8])?;
    let mut frame = false;
    let mut scanned = false;
    let mut in_scan = false;
    loop {
        if in_scan {
            let next = data.iter().position(|&b| b == 0xff)?;
            scanned |= next > 0;
            data = &data[next..];
        }
        data = data.strip_prefix(&[0xff])?;
        while data.first() == Some(&0xff) {
            data = &data[1..];
        }
        let (&marker, rest) = data.split_first()?;
        data = rest;
        match marker {
            0x00 | 0xd0..=0xd7 if in_scan => continue,
            0xd9 => return scanned.then_some(bytes.len() - data.len()),
            0xc0..=0xcf | 0xda..=0xfe => {}
            _ => return None,
        }
        let len = u16::from_be_bytes(data.get(..2)?.try_into().ok()?) as usize;
        let segment = data.get(2..len)?;
        data = &data[len..];
        in_scan = marker == 0xda;
        match marker {
            0xc0..=0xc2 => {
                let components = *segment.get(5)? as usize;
                if frame
                    || components == 0
                    || segment.len() != 6 + 3 * components
                    || segment[1..3] == [0, 0]
                    || segment[3..5] == [0, 0]
                {
                    return None;
                }
                frame = true;
            }
            0xda => {
                let components = *segment.first()? as usize;
                if !frame || components == 0 || segment.len() != 4 + 2 * components {
                    return None;
                }
            }
            _ => {}
        }
    }
}
