//! Translation sends text only to the fixed HTTPS endpoint. It never follows
//! redirects, writes a file, or puts the form body in a process argument.
pub use super::NetError;
use crate::{
    blocker::fetch::{Deadline, FetchError},
    linux::fetch::{self, Reply},
};
use std::time::Instant;

pub(super) fn post_form(
    host: &str,
    path: &str,
    body: &[u8],
    max_answer: usize,
) -> Result<Vec<u8>, NetError> {
    if host != super::google::HOST || !path.starts_with("/translate_a/t?") {
        return Err(NetError::Network);
    }
    let url = url::Url::parse(&format!("https://{host}{path}")).map_err(|_| NetError::Network)?;
    match fetch::request(
        &url,
        max_answer,
        Deadline::after(Instant::now(), 20),
        Some(body),
    ) {
        Ok(Reply::Body(bytes)) => Ok(bytes),
        Err(FetchError::Status(code)) => Err(NetError::Status(code)),
        Err(FetchError::TooLarge) => Err(NetError::TooLarge),
        Ok(Reply::Redirect(_)) | Err(_) => Err(NetError::Network),
    }
}
