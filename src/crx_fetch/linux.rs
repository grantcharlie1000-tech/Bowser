//! Keep store credentials, redirects, accepted hashes and package identity
//! under the same rules on both platforms. Check each hop before using the Linux transport.
use super::*;
use crate::{
    blocker::fetch::{self, Deadline},
    linux::fetch as transport,
};
use std::time::Instant;

pub(super) fn transfer_checked(
    endpoint: &Endpoint,
    start: &Url,
    headers: Option<&str>,
    max_bytes: u64,
    cancelled: Option<&AtomicBool>,
    hashed: bool,
    sink: &mut dyn FnMut(&[u8]),
) -> Result<(), FetchError> {
    if !endpoint.allows(start.scheme(), hashed) {
        return Err(FetchError::BadRedirect("request is not for the endpoint"));
    }
    let active = || {
        if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(FetchError::Cancelled);
        }
        Ok(())
    };
    let mut url = start.clone();
    let deadline = Deadline::after(Instant::now(), fetch::TOTAL_SECONDS);
    for _ in 0..=MAX_REDIRECTS {
        active()?;
        let headers = headers
            .filter(|_| url.host_str() == Some(&endpoint.host))
            .unwrap_or("");
        let reply = transport::store_get(&url, max_bytes as usize, deadline, headers).map_err(
            |e| match e {
                fetch::FetchError::TooLarge => FetchError::Oversize,
                other => FetchError::Network(other.to_string()),
            },
        )?;
        active()?;
        match reply.status {
            301 | 302 | 303 | 307 | 308 if !reply.redirect.is_empty() => {
                url = redirect_target(endpoint, &url, &reply.redirect, hashed)?;
            }
            200 => {
                sink(&reply.body);
                return Ok(());
            }
            status => {
                let mut body = reply.body;
                body.truncate(ERROR_BODY_BYTES);
                return Err(FetchError::Http { status, body });
            }
        }
    }
    Err(FetchError::TooManyRedirects)
}

fn chromium_version(text: &str) -> Option<&str> {
    let version = text
        .strip_prefix("Chromium ")?
        .split_ascii_whitespace()
        .next()?;
    (valid_prodversion(version) && version.split('.').count() == 4).then_some(version)
}

/// Ask for a package for the locally installed Chromium, if available.
/// This probe only runs on an explicit store install. Do not read browser
/// profiles, guess an engine version, or search the user's PATH.
pub(crate) fn installed_chromium_version() -> Option<String> {
    use std::process::{Command, Stdio};
    for path in [
        "/usr/lib/chromium/chromium",
        "/usr/lib64/chromium-browser/chromium-browser",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/snap/bin/chromium",
    ] {
        if !Path::new(path).is_file() {
            continue;
        }
        if let Ok(output) = Command::new("/usr/bin/timeout")
            .args(["--kill-after=1", "3", path, "--version"])
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            && output.status.success()
            && let Ok(text) = std::str::from_utf8(&output.stdout)
            && let Some(version) = chromium_version(text)
        {
            return Some(version.to_owned());
        }
    }
    None
}

#[cfg(test)]
#[test]
fn only_use_a_real_chromium_version_for_store_requests() {
    assert_eq!(
        chromium_version("Chromium 145.1.2.3 built on Debian\n"),
        Some("145.1.2.3")
    );
    for bad in [
        "",
        "Chrome 115.2.3.4",
        "Chromium",
        "Chromium 1.2.3",
        "Chromium -1.2.3.4",
        "Chromium 1.2.3.4&extra",
        "Chromium 1..3.4",
    ] {
        assert_eq!(chromium_version(bad), None);
    }
}
