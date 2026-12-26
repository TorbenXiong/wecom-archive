mod diagnostics;
#[cfg(target_os = "linux")]
#[path = "linux/download.rs"]
mod download;
#[cfg(target_os = "linux")]
#[path = "linux/update.rs"]
mod server_update;

const DATA_ROOT_ENV: &str = "WECOM_ARCHIVE_SERVER_DATA";
const LISTEN_ENV: &str = "WECOM_ARCHIVE_SERVER_LISTEN";
const ALLOW_REMOTE_ENV: &str = "WECOM_ARCHIVE_SERVER_ALLOW_REMOTE";
const DEFAULT_SERVER_PORT: u16 = 9812;
const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:9812";
const MAX_CLIENT_EXPORT_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const ENTERPRISE_CONFIG_FILE: &str = "enterprise-config.json";
#[cfg(not(target_os = "linux"))]
const ACCESS_TOKEN_FILE: &str = "access-token.dpapi";
#[cfg(target_os = "linux")]
const ACCESS_TOKEN_FILE: &str = "access-token.sealed";
const DEFAULT_COLLECTION_NOTICE: &str = "加密传输本机企业微信聊天记录到服务端";
const LEGACY_COLLECTION_NOTICE: &str = "仅处理您有权归档的数据。";
const MIN_ENTERPRISE_KEY_ID_LEN: usize = 24;
const MAX_ENTERPRISE_KEY_ID_LEN: usize = 128;

include!(concat!(env!("OUT_DIR"), "/embedded_web.rs"));

mod api;
mod archive_health;
mod auth;
mod collector;
mod collector_media;
mod collector_uploads;
mod config;
#[cfg(target_os = "linux")]
#[path = "linux/crypto.rs"]
mod enterprise_crypto;
mod error;
mod files;
#[cfg(target_os = "linux")]
#[path = "linux/secrets.rs"]
mod secrets;
#[cfg(not(target_os = "linux"))]
use source_windows::{enterprise_crypto, secrets};
pub mod maintenance;
mod runtime;
#[cfg(target_os = "linux")]
pub use runtime::serve_linux;
mod service;
mod state;
mod task_history;
mod tasks;

use api::*;
use auth::*;
use collector::*;
use config::*;
use error::*;
use files::*;
pub use runtime::{DesktopServer, start_desktop_server_with_local_collector};
use service::*;
pub use service::{ArchiveExportOptions, ArchiveExportSource};
use state::*;
pub use state::{
    LocalCollectionMediaSink, LocalCollectionProgress, LocalCollectionProgressReporter,
};

#[cfg(test)]
mod tests;
