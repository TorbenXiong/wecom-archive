//! Online-only media availability negotiation. No names, paths or message data.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const SCHEMA: &str = "collector-media-reuse.v1";
pub const MAX_ITEMS: usize = 128;
pub const MAX_BODY: usize = 128 * 1024;

#[derive(Serialize, Deserialize)]
pub struct MediaItem {
    pub content_hash: String,
    pub size_bytes: u64,
}

#[derive(Serialize, Deserialize)]
pub struct Manifest {
    pub schema: String,
    pub request_id: Uuid,
    pub items: Vec<MediaItem>,
}

#[derive(Serialize, Deserialize)]
pub struct EncryptedManifest {
    pub schema: String,
    pub wrapped_dek_hex: String,
    pub nonce_hex: String,
    pub ciphertext_hex: String,
    pub authentication_tag_hex: String,
}

#[derive(Serialize, Deserialize)]
pub struct Availability {
    pub schema: String,
    pub request_id: Uuid,
    pub present: Vec<usize>,
}
