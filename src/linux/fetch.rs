//! Filter lists, suggestions and feed requests. Only feeds allow a plain HTTP hop.
//! Check and pin each hop separately, including redirects. No cookies or user curl options.
use crate::blocker::fetch::{self, Deadline, FetchError};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    time::Instant,
};

pub(super) fn get(input: &str, limit: usize) -> Result<Vec<u8>, FetchError> {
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
    let (port, proto) = match url.scheme() {
        "https" => (443, "=https"),
        "http" => (80, "=http"),
        _ => return Err(FetchError::Network),
    };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.as_str().len() > fetch::MAX_URL_BYTES
    {
        return Err(FetchError::Network);
    }
    let host = url.host_str().ok_or(FetchError::PrivateAddress)?;
    let ips = fetch::resolve_public_by(host, deadline)?;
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
    command.args([
        "-q",
        "--silent",
        "--globoff",
        "--noproxy",
        "*",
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
    match status.parse::<u32>().map_err(|_| FetchError::Network)? {
        200 => {
            if at > limit {
                return Err(FetchError::TooLarge);
            }
            data.truncate(at);
            Ok(Reply::Body(data))
        }
        301 | 302 | 303 | 307 | 308 if !next.is_empty() && next.len() <= fetch::MAX_URL_BYTES => {
            Ok(Reply::Redirect(next.to_owned()))
        }
        other => Err(FetchError::Status(other)),
    }
}
