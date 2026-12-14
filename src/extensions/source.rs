//! Read the user's selection once. Review and installation use the same bytes.
use super::{
    ExtensionError as Error, Inspection, MAX_DEPTH, MAX_FILES, MAX_MANIFEST_BYTES, MAX_TOTAL_BYTES,
    is_invisible_format, parse_manifest,
};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Read,
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

pub(super) type Files = BTreeMap<String, Vec<u8>>;

fn directory(path: &Path) -> Result<File, Error> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| Error::NotAFolder)
}

pub(super) fn read_file(path: &Path, max: u64) -> Result<Vec<u8>, Error> {
    let input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| Error::Io)?;
    let meta = input.metadata().map_err(|_| Error::Io)?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(Error::LinkNotAllowed);
    }
    if meta.len() > max {
        return Err(Error::TooLarge);
    }
    let mut bytes = Vec::new();
    input
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Io)?;
    if bytes.len() as u64 > max {
        return Err(Error::TooLarge);
    }
    Ok(bytes)
}

#[derive(Default)]
struct Folder {
    files: Files,
    bytes: u64,
    entries: usize,
}

impl Folder {
    fn walk(&mut self, dir: File, base: &str, depth: usize) -> Result<(), Error> {
        if depth > MAX_DEPTH {
            return Err(Error::TooDeep);
        }
        // Every lookup stays relative to the open directory even if a parent
        // is replaced between enumeration and open. Never follow the last hop.
        let root = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        for item in fs::read_dir(&root).map_err(|_| Error::Io)? {
            self.entries += 1;
            if self.entries > MAX_FILES * 2 {
                return Err(Error::TooManyFiles);
            }
            let item = item.map_err(|_| Error::Io)?;
            let name = item
                .file_name()
                .into_string()
                .map_err(|_| Error::InvalidName)?;
            if name.contains(['\\', ':'])
                || name
                    .chars()
                    .any(|c| c.is_control() || is_invisible_format(c))
            {
                return Err(Error::InvalidName);
            }
            let relative = format!("{base}{name}");
            let kind = item.file_type().map_err(|_| Error::Io)?;
            if kind.is_symlink() {
                return Err(Error::LinkNotAllowed);
            }
            if kind.is_dir() {
                self.walk(directory(&item.path())?, &format!("{relative}/"), depth + 1)?;
                continue;
            }
            if !kind.is_file() {
                return Err(Error::UnsupportedEntry);
            }
            if self.files.len() >= MAX_FILES {
                return Err(Error::TooManyFiles);
            }
            let remaining = MAX_TOTAL_BYTES - self.bytes;
            let limit = if relative == "manifest.json" {
                remaining.min(MAX_MANIFEST_BYTES)
            } else {
                remaining
            };
            let data = read_file(&item.path(), limit)?;
            self.bytes += data.len() as u64;
            if self.files.insert(relative, data).is_some() {
                return Err(Error::InvalidName);
            }
        }
        Ok(())
    }
}

pub(super) fn load(path: &Path) -> Result<(Inspection, Files), Error> {
    let mut dir = Folder::default();
    dir.walk(directory(path)?, "", 0)?;
    let manifest = parse_manifest(
        dir.files
            .get("manifest.json")
            .ok_or(Error::MissingManifest)?,
    )?;
    Ok((
        Inspection {
            manifest,
            files: dir.files.len(),
            bytes: dir.bytes,
        },
        dir.files,
    ))
}

pub fn inspect_source(source: &Path) -> Result<Inspection, Error> {
    load(source).map(|(inspection, _)| inspection)
}

struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn unpack(
    profile: &Path,
    crx: &[u8],
    expected: Option<&str>,
) -> Result<(Inspection, Files), String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let verified = match expected {
        Some(id) => crate::crx::verify_crx3(crx, id),
        None => crate::crx::verify_crx3_declared(crx),
    }
    .map_err(|e| format!("Cannot verify the package. {e}"))?;
    let mut nonce = [0u8; 16];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| "Could not create an extension staging area.")?;
    let path = profile.join(format!(".unpack-{:032x}", u128::from_le_bytes(nonce)));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .map_err(|e| e.to_string())?;
    let stage = Stage(path);
    crate::crx_unpack::unpack_stamped(&verified, &stage.0).map_err(|e| e.to_string())?;
    load(&stage.0).map_err(|e| e.to_string())
}
