//! Public HTTPS resources selected by the user (filter lists and feeds).
//! Check and pin each hop separately, including redirects. No cookies or user curl options.
use crate::blocker::fetch::{self, Deadline, FetchError};
use std::{
    io::Read,
    process::{Command, Stdio},
    time::Instant,
};

pub(super) fn get(input: &str, limit: usize) -> Result<Vec<u8>, FetchError> {
    let mut url = fetch::parse_https_url(input)?;
    let deadline = Deadline::after(Instant::now(), fetch::TOTAL_SECONDS);
    for _ in 0..6 {
        let host = url.host_str().ok_or(FetchError::PrivateAddress)?;
        let ips = fetch::resolve_public_by(host, deadline)?;
        let mut resolve = format!("{host}:443:");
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
        let mut child = Command::new("/usr/bin/curl")
            .args([
                "-q",
                "--silent",
                "--globoff",
                "--noproxy",
                "*",
                "--proto",
                "=https",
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
                "--url",
                url.as_str(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| FetchError::Network)?;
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
        if !status.success() || result.is_err() {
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
                return Ok(data);
            }
            301 | 302 | 303 | 307 | 308 => {
                url = fetch::parse_https_url(next).map_err(|_| FetchError::BadRedirect)?
            }
            other => return Err(FetchError::Status(other)),
        }
    }
    Err(FetchError::BadRedirect)
}
