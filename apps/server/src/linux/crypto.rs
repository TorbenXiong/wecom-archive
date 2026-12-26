//! The collector expects a CNG public blob. Private keys never leave the server.
use openssl::{
    encrypt::Decrypter,
    hash::MessageDigest,
    pkey::PKey,
    rsa::{Padding, Rsa},
    sign::{RsaPssSaltlen, Signer},
    symm::{Cipher, decrypt_aead},
};
use zeroize::Zeroizing;

fn failed(_: openssl::error::ErrorStack) -> String {
    "密钥或加密数据不可用。".to_owned()
}

pub fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut output = [0; N];
    openssl::rand::rand_bytes(&mut output).map_err(failed)?;
    Ok(output)
}

pub fn generate_rsa_key_pair() -> Result<(Vec<u8>, Vec<u8>), String> {
    let rsa = Rsa::generate(3072).map_err(failed)?;
    let exponent = rsa.e().to_vec();
    let modulus = rsa.n().to_vec();
    let mut public = b"RSA1".to_vec();
    for word in [rsa.size() * 8, exponent.len() as u32, rsa.size(), 0, 0] {
        public.extend_from_slice(&word.to_le_bytes());
    }
    public.extend(exponent);
    public.extend(modulus);
    let key = PKey::from_rsa(rsa).map_err(failed)?;
    Ok((public, key.private_key_to_pkcs8().map_err(failed)?))
}

pub fn sign(private: &[u8], message: &[u8]) -> Result<Vec<u8>, String> {
    let key = PKey::private_key_from_pkcs8(private).map_err(failed)?;
    let mut signer = Signer::new(MessageDigest::sha256(), &key).map_err(failed)?;
    signer.set_rsa_padding(Padding::PKCS1_PSS).map_err(failed)?;
    signer
        .set_rsa_mgf1_md(MessageDigest::sha256())
        .map_err(failed)?;
    signer
        .set_rsa_pss_saltlen(RsaPssSaltlen::DIGEST_LENGTH)
        .map_err(failed)?;
    signer.sign_oneshot_to_vec(message).map_err(failed)
}

pub fn decrypt(
    private: &[u8],
    wrapped: &[u8],
    nonce: &[u8],
    ciphertext: &[u8],
    tag: &[u8],
) -> Result<Vec<u8>, String> {
    let key = PKey::private_key_from_pkcs8(private).map_err(failed)?;
    if nonce.len() != 12 || tag.len() != 16 || wrapped.len() != key.size() {
        return Err("加密包参数无效。".into());
    }
    let mut unwrap = Decrypter::new(&key).map_err(failed)?;
    unwrap
        .set_rsa_padding(Padding::PKCS1_OAEP)
        .map_err(failed)?;
    unwrap
        .set_rsa_oaep_md(MessageDigest::sha256())
        .map_err(failed)?;
    unwrap
        .set_rsa_mgf1_md(MessageDigest::sha256())
        .map_err(failed)?;
    let mut dek = Zeroizing::new(vec![0; key.size()]);
    if unwrap.decrypt(wrapped, &mut dek).map_err(failed)? != 32 {
        return Err("数据密钥长度无效。".into());
    }
    decrypt_aead(
        Cipher::aes_256_gcm(),
        &dek[..32],
        Some(nonce),
        &[],
        ciphertext,
        tag,
    )
    .map_err(failed)
}

#[cfg(test)]
pub use client::{encrypt, verify};

#[cfg(test)]
mod client {
    use super::*;
    use openssl::{
        bn::BigNum, encrypt::Encrypter, pkey::Public, sign::Verifier, symm::encrypt_aead,
    };

    fn key(blob: &[u8]) -> Result<PKey<Public>, String> {
        assert_eq!(&blob[..4], b"RSA1");
        let offset = 24 + u32::from_le_bytes(blob[8..12].try_into().unwrap()) as usize;
        let n = BigNum::from_slice(&blob[offset..]).map_err(failed)?;
        let e = BigNum::from_slice(&blob[24..offset]).map_err(failed)?;
        PKey::from_rsa(Rsa::from_public_components(n, e).map_err(failed)?).map_err(failed)
    }

    pub struct Ciphertext {
        pub wrapped_dek: Vec<u8>,
        pub nonce: [u8; 12],
        pub ciphertext: Vec<u8>,
        pub tag: [u8; 16],
    }

    pub fn encrypt(public: &[u8], data: &[u8]) -> Result<Ciphertext, String> {
        let key = key(public)?;
        let mut wrap = Encrypter::new(&key).map_err(failed)?;
        wrap.set_rsa_padding(Padding::PKCS1_OAEP).map_err(failed)?;
        wrap.set_rsa_oaep_md(MessageDigest::sha256())
            .map_err(failed)?;
        wrap.set_rsa_mgf1_md(MessageDigest::sha256())
            .map_err(failed)?;
        let dek = Zeroizing::new(random_bytes::<32>()?);
        let mut wrapped_dek = vec![0; key.size()];
        let length = wrap
            .encrypt(dek.as_slice(), &mut wrapped_dek)
            .map_err(failed)?;
        wrapped_dek.truncate(length);
        let nonce = random_bytes::<12>()?;
        let mut tag = [0; 16];
        let ciphertext = encrypt_aead(
            Cipher::aes_256_gcm(),
            dek.as_slice(),
            Some(&nonce),
            &[],
            data,
            &mut tag,
        )
        .map_err(failed)?;
        Ok(Ciphertext {
            wrapped_dek,
            nonce,
            ciphertext,
            tag,
        })
    }

    pub fn verify(public: &[u8], message: &[u8], signature: &[u8]) -> Result<(), String> {
        let key = key(public)?;
        let mut verifier = Verifier::new(MessageDigest::sha256(), &key).map_err(failed)?;
        verifier
            .set_rsa_padding(Padding::PKCS1_PSS)
            .map_err(failed)?;
        verifier
            .set_rsa_mgf1_md(MessageDigest::sha256())
            .map_err(failed)?;
        verifier
            .set_rsa_pss_saltlen(RsaPssSaltlen::DIGEST_LENGTH)
            .map_err(failed)?;
        verifier
            .verify_oneshot(signature, message)
            .map_err(failed)?
            .then_some(())
            .ok_or_else(|| "签名不匹配".into())
    }
}
