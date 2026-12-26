use crate::enterprise_crypto::random_bytes;
use openssl::symm::{Cipher, decrypt_aead, encrypt_aead};
use std::sync::OnceLock;
use zeroize::Zeroizing;

const MAGIC: &[u8] = b"WCA1";
const INVALID: &str = "无法读取凭据，请检查独立密钥文件和目录权限。";
static MASTER: OnceLock<Zeroizing<Vec<u8>>> = OnceLock::new();

#[cfg(not(test))]
fn secret_file(variable: &str) -> Result<Zeroizing<Vec<u8>>, String> {
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};
    let path = PathBuf::from(std::env::var_os(variable).ok_or(INVALID)?);
    let meta = fs::symlink_metadata(&path).map_err(|_| INVALID)?;
    if !meta.is_file()
        || meta.permissions().mode() & 0o077 != 0
        || meta.len() > 4096
        || path
            .canonicalize()
            .map_err(|_| INVALID)?
            .starts_with(crate::maintenance::data_root())
    {
        return Err(INVALID.into());
    }
    Ok(Zeroizing::new(fs::read(path).map_err(|_| INVALID)?))
}

pub(crate) fn master_key() -> Result<&'static [u8], String> {
    if let Some(key) = MASTER.get() {
        return Ok(key);
    }
    #[cfg(not(test))]
    let key = secret_file("WECOM_ARCHIVE_MASTER_KEY_FILE")?;
    #[cfg(test)]
    let key = Zeroizing::new(random_bytes::<32>()?.to_vec());
    if key.len() != 32 {
        return Err("主密钥文件应为 32 字节。".into());
    }
    let _ = MASTER.set(key);
    Ok(MASTER.get().ok_or(INVALID)?)
}

#[cfg(not(test))]
pub(crate) fn initial_token() -> Result<String, String> {
    let bytes = secret_file("WECOM_ARCHIVE_INITIAL_TOKEN_FILE")?;
    let token = std::str::from_utf8(&bytes).map_err(|_| INVALID)?.trim();
    if token.len() < 24 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("初始令牌应至少包含 24 个可见 ASCII 字符。".into());
    }
    Ok(token.to_owned())
}

pub fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
    let nonce = random_bytes::<12>()?;
    let mut tag = [0; 16];
    let ciphertext = encrypt_aead(
        Cipher::aes_256_gcm(),
        master_key()?,
        Some(&nonce),
        MAGIC,
        plain,
        &mut tag,
    )
    .map_err(|_| INVALID)?;
    Ok([MAGIC, &nonce, &tag, &ciphertext].concat())
}

pub fn unprotect(value: &[u8]) -> Result<Vec<u8>, String> {
    let data = value
        .strip_prefix(MAGIC)
        .filter(|bytes| bytes.len() > 28)
        .ok_or(INVALID)?;
    decrypt_aead(
        Cipher::aes_256_gcm(),
        master_key()?,
        Some(&data[..12]),
        MAGIC,
        &data[28..],
        &data[12..28],
    )
    .map_err(|_| INVALID.to_owned())
}
