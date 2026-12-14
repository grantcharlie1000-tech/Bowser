//! WebKitGTK cannot suspend a download. Hold the partial file open across
//! cancellation, then ask the same WebKit session for the remaining bytes.
//! Never append a range to a visible file or trust a server to honour If-Range.
use super::*;
use rustix::fs::{CWD, RenameFlags, renameat_with};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::PathBuf,
};
use webkit6::{URIRequest, URIResponse};

fn strong_tag(raw: &str) -> bool {
    raw.len() >= 2
        && raw.starts_with('"')
        && raw.ends_with('"')
        && raw.as_bytes()[1..raw.len() - 1]
            .iter()
            .all(|b| matches!(b, 0x21 | 0x23..=0x7e))
}

fn tag(response: &URIResponse) -> Option<String> {
    let headers = response.http_headers()?;
    if headers
        .one("Content-Encoding")
        .is_some_and(|s| !s.eq_ignore_ascii_case("identity"))
    {
        return None;
    }
    headers
        .one("ETag")
        .filter(|s| strong_tag(s))
        .map(Into::into)
}

fn regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != fs::metadata("/proc/self")?.uid() {
        return Err(io::Error::other("Unsafe partial download."));
    }
    Ok(file)
}

pub(super) struct Prefix {
    chunks: Vec<(File, u64)>,
    pub got: u64,
    pub total: i64,
    tag: String,
}

impl Prefix {
    pub fn capture(d: &webkit6::Download, url: &str, previous: Option<Self>) -> Option<Self> {
        let response = d.response()?;
        if response.uri().as_deref() != Some(url) {
            return None;
        }
        let mut prefix = if let Some(prefix) = previous {
            prefix
        } else {
            if response.status_code() != 200
                || !response
                    .http_headers()?
                    .header_contains("Accept-Ranges", "bytes")
            {
                return None;
            }
            Self {
                chunks: Vec::new(),
                got: 0,
                total: i64::try_from(response.content_length()).ok()?,
                tag: tag(&response)?,
            }
        };
        if prefix.chunks.len() >= 64 {
            return None;
        }
        let file = regular(Path::new(&format!("{}.wkdownload", d.destination()?))).ok()?;
        // Capture only bytes WebKit has confirmed. It can flush a final
        // buffer after cancellation and remove the name asynchronously.
        let len = d.received_data_length().min(file.metadata().ok()?.len());
        if len > 0 {
            prefix.got = prefix.got.checked_add(len)?;
            prefix.chunks.push((file, len));
        }
        (prefix.got > 0 && prefix.got < prefix.total as u64).then_some(prefix)
    }

    pub fn detached(&self) -> bool {
        self.chunks.iter().all(|(file, len)| {
            file.metadata()
                .is_ok_and(|m| m.nlink() == 0 && m.len() >= *len)
        })
    }

    pub fn request(&self, url: &str) -> Option<URIRequest> {
        let request = URIRequest::new(url);
        let headers = request.http_headers()?;
        headers.replace("Accept-Encoding", "identity");
        headers.replace("Range", &format!("bytes={}-", self.got));
        headers.replace("If-Range", &self.tag);
        Some(request)
    }

    pub fn matches(&self, response: &URIResponse, url: &str) -> bool {
        response.status_code() == 206
            && response.uri().as_deref() == Some(url)
            && tag(response).as_deref() == Some(&self.tag)
            && response.http_headers().and_then(|h| h.content_range())
                == Some((self.got as i64, self.total - 1, self.total))
            && response.content_length() == self.total as u64 - self.got
    }
}

// A private directory on the destination volume allows the last step to
// create the user's file atomically, without replacing a conflicting name.
pub(in crate::linux::browser) struct Assembly {
    pub(super) path: PathBuf,
    pub(super) prefix: Option<Prefix>,
    dir: PathBuf,
}

impl Drop for Assembly {
    fn drop(&mut self) {
        for name in ["tail.wkdownload", "tail", "whole"] {
            let _ = fs::remove_file(self.dir.join(name));
        }
        let _ = fs::remove_dir(&self.dir);
    }
}

impl Assembly {
    pub(super) fn new(path: PathBuf, prefix: Prefix) -> io::Result<Self> {
        let dir = path.with_file_name(format!(".bowser-{}", session::new_slot_id()));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self {
            dir,
            path,
            prefix: Some(prefix),
        })
    }
    pub(super) fn tail(&self) -> PathBuf {
        self.dir.join("tail")
    }

    fn save(mut self, cancel: &gio::Cancellable) -> io::Result<()> {
        let mut prefix = self
            .prefix
            .take()
            .ok_or_else(|| io::Error::other("Missing download prefix."))?;
        let tail = regular(&self.tail())?;
        let remaining = prefix.total as u64 - prefix.got;
        if tail.metadata()?.len() != remaining || !prefix.detached() {
            return Err(io::Error::other("The download length changed."));
        }
        prefix.chunks.push((tail, remaining));
        let whole = self.dir.join("whole");
        let mut out = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&whole)?;
        let mut buffer = vec![0; 256 * 1024];
        for (mut file, mut length) in prefix.chunks {
            while length > 0 {
                if cancel.is_cancelled() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let n = length.min(buffer.len() as u64) as usize;
                file.read_exact(&mut buffer[..n])?;
                out.write_all(&buffer[..n])?;
                length -= n as u64;
            }
        }
        out.sync_all()?;
        if cancel.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        renameat_with(CWD, whole, CWD, &self.path, RenameFlags::NOREPLACE).map_err(Into::into)
    }
}

impl Shared {
    pub(super) fn progress(&self, key: u64, d: &webkit6::Download) -> (u64, i64) {
        let got = d.received_data_length();
        if let Some(prefix) = self
            .ranges
            .borrow()
            .get(&key)
            .and_then(|range| range.prefix.as_ref())
        {
            return (prefix.got.saturating_add(got), prefix.total);
        }
        let total = d
            .response()
            .map(|r| r.content_length() as i64)
            .filter(|n| *n > 0)
            .unwrap_or(-1);
        (got, total)
    }

    pub(super) fn assemble(self: &Rc<Self>, key: u64, assembly: Assembly, got: u64) {
        let cancel = gio::Cancellable::new();
        self.assembling.borrow_mut().insert(key, cancel.clone());
        let path = assembly.path.display().to_string();
        let shared = self.clone();
        let hold = gio::Application::default().map(|app| app.hold());
        glib::spawn_future_local(async move {
            let _hold = hold;
            let result = gio::spawn_blocking(move || assembly.save(&cancel))
                .await
                .unwrap_or_else(|_| Err(io::Error::other("Could not assemble the download.")));
            shared.assembling.borrow_mut().remove(&key);
            let (state, err) = match result {
                Ok(()) => (OpState::Completed, String::new()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    (OpState::Cancelled, String::new())
                }
                Err(e) => (OpState::Failed, e.to_string()),
            };
            shared.finish_download(key, state, got, err, &path);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_resume_requires_a_strong_validator() {
        for value in [
            "",
            "a",
            "W/\"rev\"",
            "\"rev\", \"second\"",
            "\"a\nb\"",
            "\"a\\\"b\"",
        ] {
            assert!(!strong_tag(value), "{value:?}");
        }
        assert!(strong_tag("\"valid-rev_2:7\""));
    }

    #[test]
    fn joining_ranges_checks_lengths_cancellation_and_racing_destination() {
        let root = std::env::temp_dir().join(format!("bowser-range-{}", session::new_slot_id()));
        fs::create_dir(&root).unwrap();
        let dest = root.join("saved");
        let prepare = || {
            let path = root.join("part");
            fs::write(&path, b"ABC-late-data").unwrap();
            let prefix = Prefix {
                chunks: vec![(regular(&path).unwrap(), 3)],
                got: 3,
                total: 6,
                tag: "\"item\"".into(),
            };
            assert!(!prefix.detached());
            fs::remove_file(&path).unwrap();
            assert!(prefix.detached());
            let range = Assembly::new(dest.clone(), prefix).unwrap();
            fs::write(range.tail(), b"DEF").unwrap();
            range
        };
        let normal = gio::Cancellable::new();
        let cancelled = gio::Cancellable::new();
        cancelled.cancel();
        assert_eq!(
            prepare().save(&cancelled).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert!(!dest.exists());
        let short = prepare();
        fs::write(short.tail(), b"DE").unwrap();
        assert!(short.save(&normal).is_err());
        assert!(!dest.exists());
        let conflict = prepare();
        fs::write(&dest, b"Keep me").unwrap();
        assert_eq!(
            conflict.save(&normal).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&dest).unwrap(), b"Keep me");
        fs::remove_file(&dest).unwrap();
        prepare().save(&normal).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"ABCDEF");
        fs::remove_file(dest).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
