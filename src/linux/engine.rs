use super::storage_dir;
use std::path::Path;
use url::Url;
use webkit6::{
    CookiePersistentStorage, NavigationPolicyDecision, NetworkSession, PolicyDecisionType, WebView,
    prelude::*,
};

pub fn session(dir: Option<&Path>) -> Result<NetworkSession, String> {
    let session = if let Some(dir) = dir {
        let data = dir.join("WebKit");
        let cache = dir.join("Cache");
        storage_dir(&data)?;
        storage_dir(&cache)?;
        let session = NetworkSession::new(
            Some(data.to_str().ok_or("Invalid data directory")?),
            Some(cache.to_str().ok_or("Invalid cache directory")?),
        );
        let cookies = data.join("cookies.sqlite");
        session
            .cookie_manager()
            .ok_or("Cannot access cookies")?
            .set_persistent_storage(
                cookies.to_str().ok_or("Invalid data path")?,
                CookiePersistentStorage::Sqlite,
            );
        session
    } else {
        NetworkSession::new_ephemeral()
    };
    if let Some(manager) = session.website_data_manager() {
        manager.set_favicons_enabled(true);
    }
    session.set_itp_enabled(true);
    session.set_persistent_credential_storage_enabled(false);
    Ok(session)
}

pub fn web_url(text: &str) -> Option<Url> {
    Url::parse(text).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

pub fn restrict(
    view: &WebView,
    initial_file: Option<String>,
    open: impl Fn(&WebView, Url, bool) + 'static,
) {
    // Only the file the user launched can be read. Website links cannot open local files.
    let initial_file = std::cell::Cell::new(initial_file);
    view.connect_decide_policy(move |view, decision, kind| {
        let Some(nav) = decision.downcast_ref::<NavigationPolicyDecision>() else {
            return false;
        };
        if let Some(mut action) = nav.navigation_action()
            && let Some(uri) = action.request().and_then(|req| req.uri())
        {
            let local = initial_file.take().as_deref() == Some(uri.as_str());
            let url = web_url(&uri);
            if kind == PolicyDecisionType::NewWindowAction || action.mouse_button() == 2 {
                if let Some(url) = url {
                    open(view, url, action.is_user_gesture());
                }
            } else if url.is_some() || uri == "about:blank" || uri.starts_with("blob:") || local {
                return false;
            }
        }
        decision.ignore();
        true
    });
}

pub fn tracking(session: &NetworkSession, level: crate::settings::TrackingLevel) {
    if let Some(cookies) = session.cookie_manager() {
        cookies.set_accept_policy(match level {
            crate::settings::TrackingLevel::Strict => webkit6::CookieAcceptPolicy::NoThirdParty,
            crate::settings::TrackingLevel::Balanced => webkit6::CookieAcceptPolicy::Always,
        });
    }
}

pub async fn clear(
    manager: &webkit6::WebsiteDataManager,
    types: webkit6::WebsiteDataTypes,
    age: webkit6::glib::TimeSpan,
) -> Result<(), String> {
    use webkit6::gio;
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    manager.clear(types, age, gio::Cancellable::NONE, move |result| {
        let _ = sender.send(result);
    });
    gio::spawn_blocking(move || receiver.recv())
        .await
        .map_err(|_| "Could not clear website data.")?
        .map_err(|_| "Browser closed.")?
        .map_err(|e| e.to_string())
}
