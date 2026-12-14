//! Filter lists, suggestions, feeds, translation and extension packages.
//! Validate each hop separately, including redirects. No cookies or user curl options.
use crate::blocker::fetch::{self, Deadline, FetchError};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    time::Instant,
};

pub(crate) fn get(input: &str, limit: usize) -> Result<Vec<u8>, FetchError> {
    let mut url = fetch::parse_https_url(input)?;
    let deadline = Deadline::after(Instant::now(), fetch::TOTAL_SECONDS);
    for _ in 0..6 {
        match hop(&url, limit, deadline)? {
            Reply::Body(bytes) => return Ok(bytes),
            Reply::Redirect(next) => {
                url = fetch::parse_https_url(&next).map_err(|_| FetchError::BadRedirect)?
            }
        }
    }
    Err(FetchError::BadRedirect)
}

pub(crate) enum Reply {
    Body(Vec<u8>),
    Redirect(String),
}

/// Callers enforce their own URL and redirect policy. Supply the URL over
/// stdin so a private query or token does not appear in the process list.
pub(crate) fn hop(url: &url::Url, limit: usize, deadline: Deadline) -> Result<Reply, FetchError> {
    request(url, limit, deadline, None)
}

/// An optional form body goes over stdin. Only translation uses POST and
/// its URL contains only a fixed endpoint and validated language codes.
pub(crate) fn request(
    url: &url::Url,
    limit: usize,
    deadline: Deadline,
    form: Option<&[u8]>,
) -> Result<Reply, FetchError> {
    let response = send(url, limit, deadline, form, None)?;
    match response.status {
        200 => Ok(Reply::Body(response.body)),
        301 | 302 | 303 | 307 | 308 if !response.redirect.is_empty() => {
            Ok(Reply::Redirect(response.redirect))
        }
        other => Err(FetchError::Status(other)),
    }
}

pub(crate) struct Response {
    pub status: u32,
    pub redirect: String,
    pub body: Vec<u8>,
}

/// The store caller needs the status and a bounded error excerpt for protocol errors.
/// Only the validated update-service headers are passed to curl.
pub(crate) fn store_get(
    url: &url::Url,
    limit: usize,
    deadline: Deadline,
    headers: &str,
) -> Result<Response, FetchError> {
    send(url, limit, deadline, None, Some(headers))
}

fn proxy_allowed(url: &url::Url, form: bool, store: bool) -> bool {
    if url.scheme() != "https" || url.port().is_some() {
        return false;
    }
    let host = url.host_str().unwrap_or_default();
    if form {
        return host == crate::translate::google::HOST;
    }
    if store {
        return matches!(
            host,
            "clients2.google.com" | "clients2.googleusercontent.com" | "edge.microsoft.com"
        );
    }
    matches!(
        host,
        "api.frankfurter.dev" | "suggestqueries.google.com" | "api.bing.com" | "search.brave.com"
    )
}

fn send(
    url: &url::Url,
    limit: usize,
    deadline: Deadline,
    form: Option<&[u8]>,
    store: Option<&str>,
) -> Result<Response, FetchError> {
    let (port, proto) = match url.scheme() {
        "https" => (443, "=https"),
        "http" => (80, "=http"),
        _ => return Err(FetchError::Network),
    };
    let host = url.host_str().ok_or(FetchError::PrivateAddress)?;
    // The shared store tests use a local HTTP server with a random port.
    let local_test = cfg!(test) && store.is_some() && host == "127.0.0.1" && url.scheme() == "http";
    if !url.username().is_empty()
        || url.password().is_some()
        || (url.port().is_some() && !local_test)
        || url.as_str().len() > fetch::MAX_URL_BYTES
    {
        return Err(FetchError::Network);
    }
    let ips = if local_test {
        vec![std::net::Ipv4Addr::LOCALHOST.into()]
    } else {
        fetch::resolve_public_by(host, deadline)?
    };
    let port = url.port().unwrap_or(port);
    let mut resolve = format!("{host}:{port}:");
    for (i, ip) in ips.iter().take(8).enumerate() {
        if i != 0 {
            resolve.push(',')
        }
        if ip.is_ipv6() {
            resolve.push_str(&format!("[{ip}]"))
        } else {
            resolve.push_str(&ip.to_string())
        }
    }
    let time = deadline.remaining()?.as_secs().max(1).to_string();
    let mut command = Command::new("/usr/bin/curl");
    command.arg("-q");
    // Only fixed public service hosts may use the desktop's HTTPS proxy.
    // All arbitrary feeds, lists, custom searches and redirect targets must
    // connect directly to their checked address.
    if !proxy_allowed(url, form.is_some(), store.is_some()) {
        command.args(["--noproxy", "*"]);
    }
    command.args([
        "--silent",
        "--globoff",
        "--proto",
        proto,
        "--max-redirs",
        "0",
        "--resolve",
        &resolve,
        "--connect-timeout",
        "10",
        "--max-time",
        &time,
        "--max-filesize",
        &limit.to_string(),
        "--write-out",
        "\n%{http_code} %{redirect_url}",
    ]);
    if let Some(headers) = store {
        command.args([
            "--user-agent",
            concat!("Bowser-CrxFetch/", env!("CARGO_PKG_VERSION")),
        ]);
        for line in headers.lines() {
            command.args(["--header", line]);
        }
    }
    if form.is_some() {
        command.args(["--data-binary", "@-", "--url", url.as_str()]);
    } else {
        command.args(["--config", "-"]);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| FetchError::Network)?;
    let escaped = url.as_str().replace('\\', "\\\\").replace('"', "\\\"");
    let sent = match form {
        Some(bytes) => child.stdin.take().unwrap().write_all(bytes),
        None => writeln!(child.stdin.take().unwrap(), "url = \"{escaped}\""),
    };
    let mut data = Vec::new();
    let result = child
        .stdout
        .take()
        .unwrap()
        .take((limit + fetch::MAX_URL_BYTES + 10) as u64)
        .read_to_end(&mut data);
    let status = child.wait().map_err(|_| FetchError::Network)?;
    if status.code() == Some(63) || data.len() > limit + fetch::MAX_URL_BYTES + 6 {
        return Err(FetchError::TooLarge);
    }
    if sent.is_err() || !status.success() || result.is_err() {
        return Err(FetchError::Network);
    }
    let at = data
        .iter()
        .rposition(|&b| b == b'\n')
        .ok_or(FetchError::Network)?;
    let (status, next) = std::str::from_utf8(&data[at + 1..])
        .ok()
        .and_then(|s| s.split_once(' '))
        .ok_or(FetchError::Network)?;
    let status = status.parse().map_err(|_| FetchError::Network)?;
    if at > limit || next.len() > fetch::MAX_URL_BYTES {
        return Err(FetchError::TooLarge);
    }
    let redirect = next.to_owned();
    data.truncate(at);
    Ok(Response {
        status,
        redirect,
        body: data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proxy_is_limited_to_expected_https_service_and_request() {
        let allowed =
            |text: &str, form, store| proxy_allowed(&url::Url::parse(text).unwrap(), form, store);
        let google = format!(
            "https://{}/translate_a/single",
            crate::translate::google::HOST
        );
        assert!(allowed(&google, true, false));
        assert!(!allowed(&google, false, false));
        assert!(allowed(
            "https://clients2.googleusercontent.com/file",
            false,
            true
        ));
        assert!(!allowed(
            "https://clients2.googleusercontent.com/file",
            false,
            false
        ));
        assert!(allowed("https://api.frankfurter.dev/", false, false));
        for text in [
            "http://clients2.google.com/",
            "https://clients2.google.com:8443/",
            "https://clients2.google.com.evil.example/",
            "https://clients2.google.com@localhost/",
            "https://127.0.0.1/",
            "https://lists.example.org/",
            "https://example.net/?q=search.brave.com",
        ] {
            for (form, store) in [(false, false), (true, false), (false, true)] {
                assert!(!allowed(text, form, store), "{text}");
            }
        }
    }
}
