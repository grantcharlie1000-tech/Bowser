//! WebKit discards session cookies at exit. Hand the ones from a confirmed
//! backup import to the replacement process once, without putting them in a
//! profile file, command line or environment variable.
use crate::backup::{self, CookieRecord, store};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    os::fd::{AsFd, AsRawFd, FromRawFd},
    path::Path,
};
use webkit6::{
    CookieManager, glib,
    soup::{Cookie, SameSitePolicy},
};
use zeroize::Zeroizing;

const SEALS: libc::c_int = libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW;

fn prepare(records: &[CookieRecord]) -> io::Result<Option<File>> {
    if records.is_empty() {
        return Ok(None);
    }
    // SAFETY: the name is a static C string and the new fd has a single owner.
    let fd = unsafe {
        libc::memfd_create(
            c"bowser-restore".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(&backup::encode_cookies(records))?;
    file.rewind()?;
    // SAFETY: the file owns fd, and F_ADD_SEALS takes an integer argument.
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, SEALS) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Some(file))
}

// Take the inherited file before GTK, update checks or any child processes.
pub(super) fn take() -> io::Result<Option<File>> {
    if fs::read_link("/proc/self/fd/0").ok().as_deref()
        != Some(Path::new("/memfd:bowser-restore (deleted)"))
    {
        return Ok(None);
    }
    let file = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let null = File::open("/dev/null")?;
    // SAFETY: replace only our own inherited stdin, retaining a close-on-exec copy.
    if unsafe { libc::dup2(null.as_raw_fd(), libc::STDIN_FILENO) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: F_GET_SEALS only reads the seals on this open file.
    let seals = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GET_SEALS) };
    if seals < 0 || seals & SEALS != SEALS {
        return Err(io::Error::other("Unsealed restore input"));
    }
    Ok(Some(file))
}

pub(super) async fn import(
    manager: &CookieManager,
    bytes: &[u8],
) -> Result<(usize, Option<File>), String> {
    let mut count = 0;
    let mut session = Vec::new();
    for record in backup::decode_cookies(bytes) {
        let Some(cookie) = restore_cookie(&record) else {
            continue;
        };
        manager
            .add_cookie_future(&cookie)
            .await
            .map_err(|e| format!("Cannot import cookies: {e}"))?;
        count += 1;
        if record.session {
            session.push(record);
        }
    }
    let file = prepare(&session).map_err(|e| format!("Cannot prepare session cookies: {e}"))?;
    Ok((count, file))
}

pub(super) fn finish(manager: CookieManager, file: File) -> Result<(), String> {
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(backup::MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > backup::MAX_FILE_BYTES {
        return Err("Invalid session cookie data.".into());
    }
    let records = backup::decode_cookies(&bytes);
    glib::MainContext::default().block_on(async {
        for record in records.iter().filter(|r| r.session) {
            if let Some(cookie) = restore_cookie(record) {
                manager
                    .add_cookie_future(&cookie)
                    .await
                    .map_err(|e| format!("Cannot restore session cookies: {e}"))?;
            }
        }
        Ok(())
    })
}

pub(super) fn cookie_record(mut c: Cookie) -> Option<CookieRecord> {
    let expires = c.expires();
    Some(CookieRecord {
        name: c.name()?.to_string(),
        value: c.value()?.to_string(),
        domain: c.domain()?.to_string(),
        path: c.path()?.to_string(),
        expires: expires.as_ref().map_or(-1., |d| d.to_unix() as f64),
        http_only: c.is_http_only(),
        secure: c.is_secure(),
        same_site: match c.same_site_policy() {
            SameSitePolicy::None => 0,
            SameSitePolicy::Strict => 2,
            _ => 1,
        },
        session: expires.is_none(),
    })
}

fn restore_cookie(r: &CookieRecord) -> Option<Cookie> {
    if !backup::cookie_alive(r, store::now_secs() as f64)
        || [&r.name, &r.value, &r.domain, &r.path]
            .iter()
            .any(|s| s.chars().any(char::is_control))
    {
        return None;
    }
    let mut c = Cookie::new(&r.name, &r.value, &r.domain, &r.path, -1);
    if !r.session {
        c.set_expires(&glib::DateTime::from_unix_utc(r.expires as i64).ok()?)
    }
    c.set_secure(r.secure);
    c.set_http_only(r.http_only);
    c.set_same_site_policy(match r.same_site {
        0 => SameSitePolicy::None,
        2 => SameSitePolicy::Strict,
        _ => SameSitePolicy::Lax,
    });
    Some(c)
}
