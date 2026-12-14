//! Only a click on the browser toolbar can start a store review. The
//! trusted page can approve its own verified package once, by request ID.
use super::*;
use crate::{
    chrome_host::{
        assets,
        protocol::{Command, PanelFields, PanelType},
    },
    crx_fetch::{self, StoreSource},
    internal_page::{InternalPage, Section},
    linux::ui,
    store,
};
use std::sync::atomic::{AtomicBool, Ordering};

pub(in crate::linux::browser) struct Review {
    source: StoreSource,
    listing: String,
    token: String,
    phase: &'static str,
    name: String,
    version: String,
    icon: String,
    error: String,
    cancelled: Arc<AtomicBool>,
    package: Option<Package>,
}

impl Drop for Review {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Review {
    fn new(source: StoreSource, listing: String) -> Self {
        let name = store::entry(&listing)
            .filter(|_| source == StoreSource::Chrome)
            .map_or("", |entry| entry.name)
            .to_owned();
        Self {
            source,
            listing,
            name,
            phase: "downloading",
            token: store::request_id(),
            version: String::new(),
            icon: String::new(),
            error: String::new(),
            package: None,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    fn snapshot(&self) -> String {
        store::Snapshot {
            shown: true,
            phase: self.phase,
            source: self.source,
            request: &self.token,
            id: &self.listing,
            name: &self.name,
            version: &self.version,
            error: &self.error,
            restart: false,
            icon: &self.icon,
            manifest: self.package.as_ref().map(|p| &p.manifest),
        }
        .json()
    }

    fn fail(&mut self, error: &str) {
        self.package = None;
        self.icon.clear();
        self.phase = "error";
        self.error = error
            .chars()
            .filter(|c| !c.is_control() && !extensions::is_invisible_format(*c))
            .take(4000)
            .collect();
    }

    fn resolve(&mut self, result: Result<Package, String>) {
        let package = match result {
            Ok(package) => package,
            Err(e) => return self.fail(&e),
        };
        self.phase = "review";
        self.name.clone_from(&package.manifest.name);
        self.version.clone_from(&package.manifest.version);
        self.icon = store::review_icon(&package.config, |name| package.files.get(name).cloned());
        self.package = Some(package);
        if self.snapshot().len() > store::MAX_SNAPSHOT_BYTES {
            self.icon.clear();
            if self.snapshot().len() > store::MAX_SNAPSHOT_BYTES {
                self.fail("The complete permission review is too large to display safely.");
            }
        }
    }

    fn matches_listing(&self, text: &str) -> bool {
        match self.source {
            StoreSource::Chrome => text == self.listing,
            StoreSource::Edge => text.strip_prefix("edge:") == Some(self.listing.as_str()),
        }
    }

    fn act(&mut self, f: &PanelFields) -> Option<Action> {
        if f.on.is_some()
            || f.n.is_some()
            || f.url.is_some()
            || f.id.is_some()
            || f.parent.is_some()
            || f.before.is_some()
        {
            return None;
        }
        let text = f.text.as_deref()?;
        match f.a.as_str() {
            "section" if text == "extensions" => Some(Action::Manage),
            "storelisting" if self.matches_listing(text) => {
                Url::parse(&self.source.listing_url(&self.listing))
                    .ok()
                    .map(Action::Open)
            }
            "storeinstall"
                if self.matches_listing(text) && matches!(self.phase, "cancelled" | "error") =>
            {
                Some(Action::Retry(self.source, self.listing.clone()))
            }
            "storecancel"
                if self.token == text && matches!(self.phase, "downloading" | "review") =>
            {
                self.cancelled.store(true, Ordering::Release);
                self.phase = "cancelled";
                self.package.take();
                self.icon.clear();
                Some(Action::Refresh)
            }
            "storeapprove" if self.token == text && self.phase == "review" => {
                let package = self.package.take()?;
                self.phase = "installing";
                Some(Action::Install(Box::new(package)))
            }
            _ => None,
        }
    }
}

enum Action {
    Refresh,
    Manage,
    Retry(StoreSource, String),
    Open(Url),
    Install(Box<Package>),
}

impl Browser {
    pub(super) fn store_install(
        self: &Rc<Self>,
        view: &WebView,
        source: StoreSource,
        listing: String,
    ) {
        if self.shared.profile.is_guest()
            || self.private(self.active())
            || view.is_loading()
            || self.view().as_ref() != Some(view)
            || self.shared.extensions.catalog.borrow().error.is_some()
            || view
                .uri()
                .as_deref()
                .and_then(|u| crx_fetch::parse_listing_url(u).ok())
                .is_none_or(|(store, id)| store != source || id != listing)
        {
            return;
        }
        if self
            .reviews
            .borrow()
            .values()
            .filter(|r| matches!(r.phase, "review" | "downloading"))
            .count()
            >= 4
        {
            return self.message("Finish or cancel an extension review first.");
        }
        self.open_link(InternalPage::Store.url(), true);
        self.download_extension(source, listing);
    }

    fn refresh_review(&self, tab: TabId) {
        if self.active() == tab
            && self.url() == InternalPage::Store.url().as_str()
            && let Some(view) = self.stack.visible_child().and_downcast::<WebView>()
            && view.uri().as_deref() == Some(assets::SETTINGS_START_URL)
            && let Some(review) = self.reviews.borrow().get(&tab)
        {
            ui::send(&view, &[review.snapshot()]);
        }
    }

    fn download_extension(self: &Rc<Self>, source: StoreSource, listing: String) {
        let tab = self.active();
        let review = Review::new(source, listing.clone());
        let flag = review.cancelled.clone();
        let token = review.token.clone();
        self.reviews.borrow_mut().insert(tab, review);
        self.refresh_review(tab);
        let profile = self.shared.profile.root().to_owned();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                let result = gio::spawn_blocking(move || {
                    let _permit = store::acquire_download_permit().ok_or("Another download is in progress. Try again shortly.")?;
                    let installed = crx_fetch::installed_chromium_version();
                    let data = crx_fetch::download_crx_cancellable(
                        source,
                        &listing,
                        installed.as_deref().unwrap_or(env!("CARGO_PKG_VERSION")),
                        &flag,
                    )
                    .map_err(|e| match e {
                        crx_fetch::FetchError::NoUpdate if installed.is_none() =>
                            "The store offered no package for Bowser. Install Chromium to check for a compatible package or import a signed CRX file.".to_string(),
                        _ => e.to_string(),
                    })?;
                    if flag.load(Ordering::Acquire) {
                        return Err("Cancelled".into());
                    }
                    Package::from_store(&profile, &listing, &data)
                }).await.unwrap_or_else(|_| Err("Could not check this extension.".into()));
                if let Some(review) = w.reviews.borrow_mut().get_mut(&tab)
                    && review.token == token
                    && review.phase == "downloading"
                {
                    review.resolve(result);
                }
                w.refresh_review(tab);
            }
        ));
    }

    pub(in crate::linux::browser) fn review_command(self: &Rc<Self>, view: &WebView, cmd: Command) {
        let tab = self.active();
        if self.shared.profile.is_guest() || self.private(tab) || !self.showing(view) {
            return;
        }
        let action = match cmd {
            Command::Ready => Some(Action::Refresh),
            Command::Panel {
                kind: PanelType::Settings,
                f,
            } => self
                .reviews
                .borrow_mut()
                .get_mut(&tab)
                .and_then(|r| r.act(&f)),
            _ => None,
        };
        match action {
            None => return,
            Some(Action::Manage) => {
                return self.navigate(InternalPage::Settings(Some(Section::Extensions)).url());
            }
            Some(Action::Open(url)) => return self.open_link(url, true),
            Some(Action::Retry(source, id)) => return self.download_extension(source, id),
            Some(Action::Refresh) => {}
            Some(Action::Install(package)) => {
                self.refresh_review(tab);
                let id = package.id.clone();
                let result = self
                    .shared
                    .extensions
                    .catalog
                    .borrow_mut()
                    .install(*package);
                if let Some(review) = self.reviews.borrow_mut().get_mut(&tab) {
                    match &result {
                        Ok(()) => review.phase = "ready",
                        Err(e) => review.fail(e),
                    }
                }
                if result.is_ok() {
                    self.shared.extensions.start_backgrounds(Some(&id));
                    self.changed_extensions(view, wire::Ack::Installed);
                }
            }
        }
        self.refresh_review(tab);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn field(action: &str, text: &str) -> PanelFields {
        PanelFields {
            a: action.into(),
            text: Some(text.into()),
            ..Default::default()
        }
    }

    #[test]
    fn a_cancelled_review_cannot_grant_approval_or_change_the_package_on_retry() {
        let mut review = Review::new(StoreSource::Edge, LISTING.into());
        let token = review.token.clone();
        assert!(review.act(&field("storeapprove", &token)).is_none());
        let mut extra = field("storecancel", &token);
        extra.on = Some(true);
        assert!(review.act(&extra).is_none());
        assert!(review.act(&field("storecancel", "old")).is_none());
        assert!(matches!(
            review.act(&field("storecancel", &token)),
            Some(Action::Refresh)
        ));
        assert!(review.cancelled.load(Ordering::Acquire));
        assert!(review.act(&field("storeapprove", &token)).is_none());
        assert!(review.act(&field("storeinstall", LISTING)).is_none());
        assert!(
            review
                .act(&field(
                    "storeinstall",
                    "edge:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                ))
                .is_none()
        );
        assert!(
            matches!(review.act(&field("storeinstall", &format!("edge:{LISTING}"))),
                         Some(Action::Retry(StoreSource::Edge, id)) if id == LISTING)
        );
    }

    #[test]
    fn review_displays_the_full_manifest_and_approval_is_one_shot() {
        let dir = std::env::temp_dir().join(format!("bowser-review-{}", session::new_slot_id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            r#"{
            "name":"Demo","manifest_version":3,"version":"1.0",
            "permissions":["storage"],
            "content_scripts":[{"matches":["https://*.example.net/*"],"js":["main.js"]}]
        }"#,
        )
        .unwrap();
        std::fs::write(dir.join("main.js"), "void 0;").unwrap();
        let package = Package::prepare(&dir, &dir, false).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        let mut review = Review::new(StoreSource::Chrome, LISTING.into());
        review.resolve(Ok(package));
        let snap = serde_json::from_str::<serde_json::Value>(&review.snapshot()).unwrap();
        let data = &snap["d"];
        assert_eq!(data["phase"], "review");
        assert_eq!(data["name"], "Demo");
        assert_eq!(data["extensionId"], LISTING);
        assert_eq!(data["permissions"][0], "storage");
        assert_eq!(data["contentScripts"][0], "https://*.example.net/*");
        assert!(
            data["contentScriptDeclarations"][0]
                .as_str()
                .unwrap()
                .contains("main.js")
        );
        let confirm = field("storeapprove", &review.token);
        assert!(review.act(&field("storeapprove", "previous")).is_none());
        assert!(matches!(review.act(&confirm), Some(Action::Install(_))));
        assert!(review.act(&confirm).is_none());
    }
}
