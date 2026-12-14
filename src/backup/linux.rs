//! The same authenticated backup format as the Windows CNG implementation.
use super::BackupError;
use ring::{
    aead, pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use zeroize::Zeroizing;

pub(super) fn random(out: &mut [u8]) -> Result<(), BackupError> {
    SystemRandom::new()
        .fill(out)
        .map_err(|_| BackupError::Crypto)
}

pub(super) fn pbkdf2_sha256(
    password: &[u8],
    salt: &[u8],
    iterations: u32,
) -> Result<Zeroizing<[u8; 32]>, BackupError> {
    let mut key = Zeroizing::new([0; 32]);
    let iterations = std::num::NonZeroU32::new(iterations).ok_or(BackupError::Crypto)?;
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        iterations,
        salt,
        password,
        &mut key[..],
    );
    Ok(key)
}

fn cipher(key: &[u8; 32]) -> Result<aead::LessSafeKey, BackupError> {
    aead::UnboundKey::new(&aead::AES_256_GCM, key)
        .map(aead::LessSafeKey::new)
        .map_err(|_| BackupError::Crypto)
}

pub(super) fn aes_gcm_seal(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plain: &[u8],
) -> Result<(Vec<u8>, [u8; 16]), BackupError> {
    let mut data = Zeroizing::new(plain.to_vec());
    let tag = cipher(key)?
        .seal_in_place_separate_tag(
            aead::Nonce::assume_unique_for_key(*nonce),
            aead::Aad::from(aad),
            &mut data,
        )
        .map_err(|_| BackupError::Crypto)?;
    Ok((
        std::mem::take(&mut *data),
        tag.as_ref().try_into().map_err(|_| BackupError::Crypto)?,
    ))
}

pub(super) fn aes_gcm_open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    encrypted: &[u8],
    tag: &[u8; 16],
) -> Result<Zeroizing<Vec<u8>>, BackupError> {
    let mut data = Zeroizing::new(encrypted.to_vec());
    data.extend_from_slice(tag);
    cipher(key)?
        .open_in_place(
            aead::Nonce::assume_unique_for_key(*nonce),
            aead::Aad::from(aad),
            &mut data,
        )
        .map_err(|_| BackupError::Password)?;
    data.truncate(encrypted.len());
    Ok(data)
}
