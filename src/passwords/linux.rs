//! Each vault has a random key in the desktop Secret Service. The file holds its
//! lookup ID and a fresh AES-GCM nonce. A locked keyring must never reset a vault.
use super::{PasswordError as Error, random_bytes};
use ring::aead::{self, Aad, Nonce};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
};
use zeroize::Zeroizing;

const MAGIC: &[u8; 8] = b"BWSRLNX1";
const ID_LEN: usize = 16;
const PREFIX: usize = MAGIC.len() + ID_LEN;
const HEADER: usize = PREFIX + 12;
type Key = Zeroizing<[u8; 32]>;

fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut out = [0; N];
    if !random_bytes(&mut out) {
        return Err(Error::Protection);
    }
    Ok(out)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 * bytes.len());
    for &b in bytes {
        for nibble in [b >> 4, b & 15] {
            out.push(b"0123456789abcdef"[nibble as usize] as char)
        }
    }
    out
}

fn service(op: &str, id: &[u8]) -> Command {
    let mut command = Command::new("/usr/bin/timeout");
    command.args(["60s", "/usr/bin/secret-tool", op]);
    if op == "store" {
        command.arg("--label=Bowser encrypted vault");
    }
    command.args([
        "application",
        "io.github.grantcharlie1000_tech.Bowser",
        "vault",
        &hex(id),
    ]);
    command.stderr(Stdio::null());
    command
}

fn lookup(id: &[u8]) -> Result<Key, Error> {
    let out = service("lookup", id)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| Error::Protection)?;
    let bytes = Zeroizing::new(out.stdout);
    if !out.status.success() || bytes.len() != 64 {
        return Err(Error::Protection);
    }
    let mut key = Zeroizing::new([0; 32]);
    for (i, b) in bytes.chunks_exact(2).enumerate() {
        key[i] = u8::from_str_radix(std::str::from_utf8(b).map_err(|_| Error::Protection)?, 16)
            .map_err(|_| Error::Protection)?;
    }
    Ok(key)
}

fn create(id: &[u8]) -> Result<Key, Error> {
    let key: Key = Zeroizing::new(random()?);
    let mut child = service("store", id)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|_| Error::Protection)?;
    let encoded = Zeroizing::new(hex(&key[..]));
    let sent = child
        .stdin
        .take()
        .is_some_and(|mut p| p.write_all(encoded.as_bytes()).is_ok());
    if !child.wait().is_ok_and(|s| s.success()) || !sent || key != lookup(id)? {
        return Err(Error::Protection);
    }
    Ok(key)
}

fn cipher(id: &[u8], new: bool) -> Result<aead::LessSafeKey, Error> {
    #[cfg(test)]
    let key = if !tests::REAL.with(|real| real.get()) {
        tests::mock_key(id, new)?
    } else if new {
        create(id)?
    } else {
        lookup(id)?
    };
    #[cfg(not(test))]
    let key = if new { create(id)? } else { lookup(id)? };
    aead::UnboundKey::new(&aead::AES_256_GCM, &key[..])
        .map(aead::LessSafeKey::new)
        .map_err(|_| Error::Protection)
}

pub(super) fn protect(path: &Path, plain: &[u8]) -> Result<Vec<u8>, Error> {
    let mut prefix = [0u8; PREFIX];
    let new = match fs::File::open(path) {
        Ok(mut file) => {
            file.read_exact(&mut prefix)?;
            if !prefix.starts_with(MAGIC) {
                return Err(Error::InvalidStore);
            }
            false
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            prefix[..MAGIC.len()].copy_from_slice(MAGIC);
            prefix[MAGIC.len()..].copy_from_slice(&random::<ID_LEN>()?);
            true
        }
        Err(e) => return Err(e.into()),
    };
    let key = cipher(&prefix[MAGIC.len()..], new)?;
    let nonce = random::<12>()?;
    let mut out = Vec::with_capacity(HEADER + plain.len() + 16);
    out.extend(prefix);
    out.extend(nonce);
    out.extend(plain);
    let tag = key
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(prefix),
            &mut out[HEADER..],
        )
        .map_err(|_| Error::Protection)?;
    out.extend(tag.as_ref());
    Ok(out)
}

pub(super) fn unprotect(input: &[u8]) -> Result<Vec<u8>, Error> {
    if input.len() < HEADER + 16 || !input.starts_with(MAGIC) {
        return Err(Error::InvalidStore);
    }
    let key = cipher(&input[MAGIC.len()..PREFIX], false)?;
    let nonce = Nonce::try_assume_unique_for_key(&input[PREFIX..HEADER])
        .map_err(|_| Error::InvalidStore)?;
    let mut bytes = Zeroizing::new(input[HEADER..].to_vec());
    let n = key
        .open_in_place(nonce, Aad::from(&input[..PREFIX]), &mut bytes)
        .map_err(|_| Error::InvalidStore)?
        .len();
    bytes.truncate(n);
    Ok(std::mem::take(&mut bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        collections::HashMap,
    };
    thread_local! {
        pub(super) static REAL:Cell<bool>=const{Cell::new(false)};
        static KEYS:RefCell<HashMap<Vec<u8>,Key>>=RefCell::default();
    }
    pub(super) fn mock_key(id: &[u8], new: bool) -> Result<Key, Error> {
        KEYS.with_borrow_mut(|keys| {
            if new {
                keys.insert(id.to_vec(), Zeroizing::new(random()?));
            }
            keys.get(id).cloned().ok_or(Error::Protection)
        })
    }

    fn round_trip() {
        let dir = super::super::tests::temp_vault_root();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Wallet.dat");
        let plain = b"synthetic local test";
        let a = protect(&path, plain).unwrap();
        fs::write(&path, &a).unwrap();
        let b = protect(&path, plain).unwrap();
        assert_eq!(&a[..PREFIX], &b[..PREFIX]);
        assert_ne!(&a[PREFIX..HEADER], &b[PREFIX..HEADER]);
        assert!(!b.windows(plain.len()).any(|part| part == plain));
        assert_eq!(unprotect(&b).unwrap(), plain);
        for at in [0, PREFIX, HEADER, b.len() - 1] {
            let mut changed = b.clone();
            changed[at] ^= 1;
            assert!(unprotect(&changed).is_err());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn authenticated_vault_reuses_the_key_but_not_the_nonce() {
        round_trip()
    }

    #[test]
    #[ignore = "requires a disposable Secret Service session"]
    fn secret_service_round_trip() {
        REAL.with(|real| real.set(true));
        round_trip();
    }
}
