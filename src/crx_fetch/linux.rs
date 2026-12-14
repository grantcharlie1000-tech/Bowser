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
