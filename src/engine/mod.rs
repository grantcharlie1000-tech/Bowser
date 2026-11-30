pub mod download;
pub mod web_app;
mod web_app_profile;
mod extension_page;
mod extension_links;
mod document_gate;
pub(crate) mod webview2;
#[cfg(test)]
mod capture_zoom_live;
#[cfg(test)]
mod extension_probe_live;
#[cfg(test)]
mod native_probe_pump;
#[cfg(test)]
mod native_menu_membership;
#[cfg(all(test, feature = "experimental-engine-context-menu"))]
pub(crate) mod app_context_menu_probe;
#[cfg(all(test, feature = "experimental-engine-context-menu"))]
pub(crate) mod app_host_menu_probe;
#[cfg(all(test, feature = "experimental-engine-context-menu"))]
pub(crate) use webview2::set_menu_probe_observer;
pub(crate) use webview2::password_login_messages_enabled;

pub use webview2::{RuntimeUnavailable, WebView2Engine};
#[cfg(feature = "experimental-engine-context-menu")]
pub(crate) use webview2::{engine_menu_continue, engine_menu_owner_destroyed, engine_menu_tick, engine_menu_drain_destroyed, ENGINE_MENU_TIMER};

/// Pause, resume and cancel act on the operation the `Started` event named; they work for tab and
/// web app downloads alike (see `download`).
pub use download::{
    cancel as cancel_download, owner_of as download_owner, pause as pause_download, resume as resume_download,
    review as review_download,
};

use windows::Win32::Foundation::RECT;

pub type TabMemoryUsageCallback = Box<dyn FnOnce(Vec<(crate::tabs::TabId, u64)>)>;
pub type FullscreenChangedCallback = std::rc::Rc<dyn Fn(crate::tabs::TabId, bool)>;
pub type LinkNavigationCallback = std::rc::Rc<dyn Fn(crate::tabs::TabId, &url::Url) -> bool>;
pub type BlockedChangedCallback = std::rc::Rc<dyn Fn(crate::tabs::TabId, u32, String)>;
pub type PermissionDeniedCallback =
    std::rc::Rc<dyn Fn(crate::tabs::TabId, crate::permissions::Permission, String)>;
pub type DownloadPlanCallback =
    std::rc::Rc<dyn Fn(&crate::downloads::DownloadRequest) -> crate::downloads::DownloadPlan>;
pub type ContextNotesCallback = std::rc::Rc<dyn Fn(crate::tabs::TabId) -> Vec<(u64, String)>>;

pub type FaviconChangedCallback = std::rc::Rc<dyn Fn(crate::tabs::TabId, Vec<u8>)>;
pub type AddressChangedCallback = std::rc::Rc<dyn Fn(crate::tabs::TabId, url::Url, AddressChange)>;
pub type HistoryChangedCallback = std::rc::Rc<dyn Fn(crate::tabs::TabId, bool, bool)>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AddressChange {
    Document,
    SameDocument,
    /// Successful NavigationCompleted fallback, in case SourceChanged did not deliver the URL.
    Completion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProcessFailureKind {
    BrowserExited,
    /// This controller's browser exited after another browser attached to the environment.
    /// Check the controller generation and retire only this tab; the shared engine remains live.
    ControllerBrowserExited,
    RendererExited,
    RendererUnresponsive,
    FrameRendererExited,
    GpuExited,
    UtilityExited,
    Other(i32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProcessFailure {
    pub tab: crate::tabs::TabId,
    pub controller_generation: u64,
    pub kind: ProcessFailureKind,
    pub reason: Option<i32>,
    pub exit_code: Option<i32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrackingPreventionLevel {
    Balanced,
    Strict,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryUsageTarget {
    Low,
    Normal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryTargetApply {
    Applied,
    Unsupported,
    Deferred,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowsingDataKind {
    SiteData,
    Cache,
    History,
    // --- Delete Browsing Data (thread T3) ---
    /// Cookies alone.
    Cookies,
    /// Local storage, IndexedDB and the other DOM storage, service workers and cache storage.
    Storage,
    /// Form autofill entries (names, addresses and the like) the browser engine saved.
    Autofill,
    /// The engine's per-site settings (its own saved permissions and content settings).
    SiteSettings,
    // --- end Delete Browsing Data ---
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowsingDataRange {
    LastHour,
    LastDay,
    LastSevenDays,
    // --- Delete Browsing Data (thread T3) ---
    LastFourWeeks,
    // --- end Delete Browsing Data ---
    AllTime,
}

impl BrowsingDataRange {
    /// How far back the range reaches, in seconds, or `None` for everything.
    pub fn seconds(self) -> Option<u64> {
        match self {
            Self::LastHour => Some(60 * 60),
            Self::LastDay => Some(24 * 60 * 60),
            Self::LastSevenDays => Some(7 * 24 * 60 * 60),
            Self::LastFourWeeks => Some(28 * 24 * 60 * 60),
            Self::AllTime => None,
        }
    }
}

pub type NativeDocumentQuery = Box<dyn FnOnce() -> Option<url::Url>>;

pub trait EngineAdapter {
    /// Identity of the current controller request, including creation still in flight.
    fn controller_generation(&self, _tab: crate::tabs::TabId) -> Option<u64> { None }
    /// Non-pumping attachment sink, retained separately while the engine is checked out.
    fn browser_process_observer(&self) -> Option<std::rc::Rc<dyn Fn(u32) -> bool>> { None }
    #[cfg(all(test, feature = "experimental-engine-context-menu"))]
    fn probe_native_context_handles(&self, _tab:crate::tabs::TabId) -> Option<app_context_menu_probe::NativeContextProbeHandles> {None}
    #[cfg(all(test, feature = "experimental-engine-context-menu"))]
    fn probe_owned_host_context_handles(&self, _tab:crate::tabs::TabId) -> Option<app_context_menu_probe::NativeContextProbeHandles> {None}
    #[cfg(all(test, feature = "experimental-engine-context-menu"))]
    fn probe_extension_receipt_handles(&self) -> Option<app_context_menu_probe::NativeReceiptHandles> {None}
    #[cfg(all(test, feature = "experimental-engine-context-menu"))]
    fn probe_open_extension_receipt(&mut self,_id:&str,_folder:&std::path::Path,done:Box<dyn FnOnce(Result<(),String>)>){done(Err("Hidden fixture receipt is unsupported.".into()));}

    /// Native controller evidence only; unsupported engines fail closed, never a requested URL.
    fn successful_document_query(&self, _tab: crate::tabs::TabId) -> Option<NativeDocumentQuery> { None }
    fn successful_document_url(&self, tab: crate::tabs::TabId) -> Option<url::Url> {
        let query = self.successful_document_query(tab)?;
        query()
    }
    fn navigate(&mut self, url: &url::Url) -> windows::core::Result<()>;
    fn navigate_tab(
        &mut self,
        _tab: crate::tabs::TabId,
        url: &url::Url,
    ) -> windows::core::Result<()> {
        self.navigate(url)
    }
    /// Navigates a tab by POSTing `body` (percent-encoded form fields) to an https address. Used for
    /// searches with an engine that takes its query that way. Engines that cannot refuse.
    fn navigate_tab_post(
        &mut self,
        _tab: crate::tabs::TabId,
        _url: &url::Url,
        _body: &str,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))
    }
    /// Executes a native-requested script only if the live top-level origin still matches.
    fn execute_script_for_origin(
        &mut self,
        _tab: crate::tabs::TabId,
        _origin: &str,
        _script: &str,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }
    /// Runs a short page script and returns its raw JSON result. The page's live
    /// address must be HTTP(S). A missing page, failed call, or oversized answer reports `None`.
    /// `done` may run before this returns.
    fn run_reader_script(
        &mut self,
        tab: crate::tabs::TabId,
        script: &str,
        done: Box<dyn FnOnce(Option<String>)>,
    ) {
        const SHORT_SCRIPT_RESULT_LIMIT: usize = 64;
        self.run_page_script(tab, script, SHORT_SCRIPT_RESULT_LIMIT, done);
    }
    /// Awaits a cooperative Reader scan and returns its bounded JSON string result under the
    /// same page restrictions as `run_reader_script`.
    fn run_reader_scan(
        &mut self,
        _tab: crate::tabs::TabId,
        _script: &str,
        done: Box<dyn FnOnce(Option<String>)>,
    ) {
        done(None);
    }
    /// Runs one page-translation script (see `crate::translate`) in a tab and hands back its raw
    /// result, under the same rules as `run_reader_script` (http(s) pages only, checked at the moment
    /// of the call) but with a larger answer limit, because the answer carries a batch of text.
    fn run_translate_script(
        &mut self,
        _tab: crate::tabs::TabId,
        _script: &str,
        done: Box<dyn FnOnce(Option<String>)>,
    ) {
        done(None);
    }
    /// Runs the feed-detection script (`app::feed_features`) in a tab and hands back its raw result,
    /// under the same rules as `run_reader_script` (http(s) pages only, checked at the moment of the
    /// call) with an answer limit of a few kilobytes: the answer is a short list of `<link>` tags.
    fn run_feed_script(
        &mut self,
        _tab: crate::tabs::TabId,
        _script: &str,
        done: Box<dyn FnOnce(Option<String>)>,
    ) {
        done(None);
    }
    /// Checks for a visible, currently playing video without installing page scripts or polling.
    fn picture_in_picture_eligible(
        &mut self,
        _tab: crate::tabs::TabId,
        done: Box<dyn FnOnce(bool)>,
    ) {
        done(false);
    }
    /// Re-registers the Spoiler Firewall script in every live tab from `crate::spoiler::current()`,
    /// so documents loaded from now on follow a changed setting. Pages already showing keep the
    /// script they were loaded with until they reload.
    fn refresh_spoiler_scripts(&mut self) {}
    /// Toggles Chromium's native video PiP for the selected tab, if supported by its runtime.
    fn toggle_picture_in_picture(&mut self, _tab: crate::tabs::TabId) {}
    /// Creates the active tab's controller without starting a navigation.
    /// Marks a tab private before its controller exists: it is then created InPrivate in the
    /// shared private profile (see `crate::private`). Must be called before the tab is first
    /// selected or navigated; a tab that already has a controller is unaffected.
    fn set_tab_private(&mut self, _tab: crate::tabs::TabId) {}
    fn prewarm_tab(&mut self, _tab: crate::tabs::TabId) -> windows::core::Result<()> {
        Ok(())
    }
    fn can_go_back(&self) -> bool;
    fn go_back(&mut self) -> windows::core::Result<()>;
    fn can_go_forward(&self) -> bool;
    fn go_forward(&mut self) -> windows::core::Result<()>;
    /// `(can_go_back, can_go_forward)` from one tab's real session history, or `None` when the
    /// tab has no live page. The toolbar's back/forward buttons follow this.
    fn tab_history(&self, _tab: crate::tabs::TabId) -> Option<(bool, bool)> {
        None
    }
    fn resize(&mut self, bounds: RECT) -> windows::core::Result<()>;
    /// The parent window moved on screen (its client-relative bounds did not change). WebView2
    /// needs `NotifyParentWindowPositionChanged` for this, or it keeps placing its own popups and
    /// accessibility rects at the old position.
    fn parent_window_moved(&mut self) {}
    fn reload(&mut self) -> windows::core::Result<()> {
        Ok(())
    }
    /// Reloads a particular tab without changing the active tab.
    fn reload_tab(&mut self, _tab: crate::tabs::TabId) -> windows::core::Result<()> {
        self.reload()
    }
    fn stop(&mut self) -> windows::core::Result<()> {
        Ok(())
    }
    /// Moves keyboard focus into the active tab's page, out of whatever control had it.
    fn focus_page(&mut self) -> windows::core::Result<()> {
        Ok(())
    }
    /// Opens the page DevTools window for the active tab. Does nothing when the tab has no live
    /// page, so the user never sees a failure on a blank or internal tab.
    fn open_dev_tools(&mut self) -> windows::core::Result<()> {
        Ok(())
    }
    fn set_visible(&mut self, _visible: bool) -> windows::core::Result<()> {
        Ok(())
    }
    /// Selects a logical tab, hiding the previous controller and showing/resuming the new one.
    fn select_tab(&mut self, _tab: crate::tabs::TabId) -> windows::core::Result<()> {
        Ok(())
    }
    /// Reconciles the controllers that should currently be visible, including their client bounds.
    /// The active tab remains the command target. Engines that support only one visible controller
    /// retain the active pane as a normal view.
    fn set_visible_tabs(
        &mut self,
        panes: &[(crate::tabs::TabId, RECT)],
        active: crate::tabs::TabId,
    ) -> windows::core::Result<()> {
        self.select_tab(active)?;
        if let Some((_, bounds)) = panes.iter().find(|(tab, _)| *tab == active) {
            self.resize(*bounds)?;
        }
        Ok(())
    }
    /// Closes the controller owned by one logical tab.
    fn close_tab(&mut self, _tab: crate::tabs::TabId) -> windows::core::Result<()> {
        self.close()
    }
    /// Reports whether a tab's document is playing audio. Unknown counts as silent.
    fn tab_playing_audio(&self, _tab: crate::tabs::TabId) -> bool {
        false
    }
    /// Whether one tab's WebView is muted, when the engine exposes audio controls.
    fn tab_muted(&self, _tab: crate::tabs::TabId) -> bool {
        false
    }
    fn supports_tab_muting(&self, _tab: crate::tabs::TabId) -> bool {
        false
    }
    /// Mutes or unmutes one tab. Engines without per-tab audio controls ignore the request.
    fn set_tab_muted(
        &mut self,
        _tab: crate::tabs::TabId,
        _muted: bool,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    /// Captures the tab's page as a JPEG no larger than `max_w` x `max_h` (a thumbnail for the tab
    /// hover card). Only a tab that is on screen can be captured; any other, and any failure, reports
    /// `None`. `done` may run later. Nothing is stored by the engine.
    fn capture_tab_thumbnail(
        &mut self,
        _tab: crate::tabs::TabId,
        _max_w: u32,
        _max_h: u32,
        done: Box<dyn FnOnce(Option<Vec<u8>>)>,
    ) {
        done(None);
    }
    /// The working set in bytes of the page process of each tab that can be told apart (the tab hover
    /// card's memory line). Tabs the engine cannot match to a process are left out. `done` may run later.
    fn tab_memory_usage(&mut self, done: TabMemoryUsageCallback) {
        done(Vec::new());
    }
    /// Asks whether sleeping a hidden tab could lose the user's work or interrupt media: unsaved
    /// form input, playing video, picture-in-picture or a live camera/microphone stream.
    /// `done(true)` means "keep it awake". It may run later (after the page answers) but never
    /// reports page data, only the verdict. Engines that cannot ask fail closed and report `true` at once.
    fn check_sleep_blocked(&mut self, _tab: crate::tabs::TabId, done: Box<dyn FnOnce(bool)>) {
        done(true);
    }
    /// After an unresponsive report: `done` runs once the tab's current document runs a trivial
    /// script again, which proves its renderer answers. It never runs for a failed request, a
    /// closed controller or an engine that cannot ask, so silence never clears a hang prompt.
    fn probe_responsive(&mut self, _tab: crate::tabs::TabId, _done: Box<dyn FnOnce()>) {}
    /// Suspends controllers that have been hidden for at least the supplied duration, except the
    /// tabs in `keep_awake` (the user chose "Never hibernate" for them).
    fn suspend_hidden_tabs(&mut self, _hidden_for_ms: u64, _keep_awake: &std::collections::HashSet<crate::tabs::TabId>) -> windows::core::Result<()> {
        Ok(())
    }
    /// Earliest deadline for a hidden controller with a completed document. In-flight native
    /// callbacks wake maintenance when they finish.
    fn next_hidden_suspend(&self, _after: std::time::Duration, _keep_awake: &std::collections::HashSet<crate::tabs::TabId>) -> Option<std::time::Instant> {
        None
    }
    /// Wakes a suspended tab without showing it (the user chose "Never hibernate" for it).
    fn resume_tab(&mut self, _tab: crate::tabs::TabId) -> windows::core::Result<()> {
        Ok(())
    }
    /// Completed automatic suspensions, revalidated against the current hidden document.
    fn take_suspended_tabs(&mut self) -> Vec<crate::tabs::TabId> {
        Vec::new()
    }
    /// Holds every hidden controller at the low memory target. Hiding a tab already does this, so
    /// the call only matters when efficiency mode switches on while tabs are already in the
    /// background. Returns how many tabs were set.
    fn force_background_memory_low(&mut self) -> usize {
        0
    }
    /// Runs the sleep guard and suspends one hidden controller in response to a user request.
    fn suspend_tab(&mut self, _tab: crate::tabs::TabId, done: Box<dyn FnOnce(bool)>) {
        done(false);
    }
    fn set_memory_usage_target(
        &mut self,
        target: MemoryUsageTarget,
    ) -> windows::core::Result<MemoryTargetApply>;
    fn close(&mut self) -> windows::core::Result<()>;
    /// Loads an installed unpacked extension (`enabled`) or disables a loaded one. `done` receives
    /// the outcome; it may run later. Engines without extension support report an error when
    /// enabling and succeed trivially when disabling.
    fn set_extension_enabled(
        &mut self,
        _id: &str,
        _folder: &std::path::Path,
        enabled: bool,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        if enabled {
            done(Err(
                "This browser engine does not support extensions.".to_owned()
            ));
        } else {
            done(Ok(()));
        }
    }
    /// Unloads an extension from the running profile. `done` runs once the browser has removed it.
    fn remove_extension(&mut self, _id: &str, done: Box<dyn FnOnce(Result<(), String>)>) {
        done(Ok(()));
    }
    /// Opens a loaded extension's popup or options page (read from its manifest in `folder`) in a
    /// Bowser-owned window. `done` receives the outcome and may run later.
    fn open_extension_page(
        &mut self,
        _id: &str,
        _folder: &std::path::Path,
        _kind: crate::extensions::PageKind,
        _title: &str,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        done(Err("This browser engine does not support extensions.".to_owned()));
    }
    /// Counts the cookies the browser would send to `url` from one tab. `done` may run later.
    fn site_cookie_count(
        &mut self,
        _tab: crate::tabs::TabId,
        _url: &url::Url,
        done: Box<dyn FnOnce(Result<usize, String>)>,
    ) {
        done(Err("This browser engine cannot read cookies.".to_owned()));
    }
    /// Every cookie of the profile `tab` belongs to, for a backup (`crate::backup`). `done` may run
    /// later.
    fn export_cookies(
        &mut self,
        _tab: crate::tabs::TabId,
        done: Box<dyn FnOnce(Result<Vec<crate::backup::CookieRecord>, String>)>,
    ) {
        done(Err("This browser engine cannot read cookies.".to_owned()));
    }
    /// Adds (or replaces) `cookies` in the profile `tab` belongs to, when restoring a backup, and
    /// reports how many were set. `done` may run later.
    fn import_cookies(
        &mut self,
        _tab: crate::tabs::TabId,
        _cookies: Vec<crate::backup::CookieRecord>,
        done: Box<dyn FnOnce(Result<usize, String>)>,
    ) {
        done(Err("This browser engine cannot set cookies.".to_owned()));
    }
    /// Deletes the cookies the browser would send to `url` from one tab and reports how many were
    /// removed. `done` may run later.
    fn clear_site_cookies(
        &mut self,
        _tab: crate::tabs::TabId,
        _url: &url::Url,
        done: Box<dyn FnOnce(Result<usize, String>)>,
    ) {
        done(Err("This browser engine cannot clear cookies.".to_owned()));
    }
    /// Erases what the site at `url` keeps in one tab's profile: its cookies and the data its scripts
    /// store (local and session storage, IndexedDB, service workers, Cache Storage). `done` may run
    /// later.
    fn clear_site_data(
        &mut self,
        _tab: crate::tabs::TabId,
        _url: &url::Url,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        done(Err("This browser engine cannot erase site data.".to_owned()));
    }
    /// Clears one category from the active engine profile. Saved passwords are never included.
    fn clear_browsing_data(
        &mut self,
        _tab: crate::tabs::TabId,
        _kind: BrowsingDataKind,
        _range: BrowsingDataRange,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        done(Err(
            "This browser engine cannot clear browsing data.".to_owned()
        ));
    }
    /// Clears several categories in one request (Delete Browsing Data). Saved passwords are never
    /// part of it: they live in Bowser's own vault.
    fn clear_browsing_data_set(
        &mut self,
        _tab: crate::tabs::TabId,
        _kinds: &[BrowsingDataKind],
        _range: BrowsingDataRange,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        done(Err(
            "This browser engine cannot clear browsing data.".to_owned()
        ));
    }
    /// Applies the website look (`website_look::current`: the colour scheme sites are told and
    /// forced dark mode) to every open tab. Tabs created later start with it.
    fn apply_website_look(&mut self) {}
    /// --- layout (thread T6) --- applies the status-bar choice (`layout_prefs::status_overlay_shown`:
    /// whether a page may show the link-address overlay) to every open tab. Tabs created later
    /// start with it.
    fn apply_status_overlay(&mut self) {}
    /// Settings > Privacy > Tracking: puts `level` in force for the normal profile now. The level
    /// belongs to the browsing profile, so every open normal tab follows at once, and tabs created
    /// later start with it. Private tabs keep Strict whatever the setting says.
    fn set_tracking_prevention(&mut self, _level: TrackingPreventionLevel) {}
    /// The profile's tracking-prevention level as the browser reports it now, or `None` when the
    /// engine cannot say.
    fn tracking_prevention_level(&self, _tab: crate::tabs::TabId) -> Option<&'static str> {
        None
    }
    /// The tab's page zoom in percent, or `None` when it has no live page.
    fn zoom_percent(&self, _tab: crate::tabs::TabId) -> Option<u16> {
        None
    }
    /// Sets the tab's page zoom (25 to 500). `Ok(false)` when the tab has no live page to zoom.
    /// The engine reports the change through `EngineEvents::zoom_changed`.
    fn set_zoom_percent(
        &mut self,
        _tab: crate::tabs::TabId,
        _percent: u16,
    ) -> windows::core::Result<bool> {
        Ok(false)
    }
    /// Current WebView2 reputation-checking setting, or `None` when the runtime cannot report it.
    fn smart_screen_enabled(&self, _tab: crate::tabs::TabId) -> Option<bool> {
        None
    }
    // --- page tools (T7) ---
    /// Calls one DevTools method of a tab and hands back the raw answer, for page capture only: the
    /// engine refuses every method but `crate::capture::METHOD_METRICS` and `METHOD_SHOT`, never runs
    /// for a page that is not http(s) (checked against the live address at the moment of the call) and
    /// drops an answer over the capture limit. `None` is a refusal or a failure. `done` may run later.
    fn devtools_call(
        &mut self,
        _tab: crate::tabs::TabId,
        _method: &str,
        _params: &str,
        done: Box<dyn FnOnce(Option<String>)>,
    ) {
        done(None);
    }
    /// Runs one read-only page-tools script (the selection) in a tab, under the same rules as
    /// `run_reader_script` (http(s) pages only) but with the answer limit the caller names.
    fn run_page_script(
        &mut self,
        _tab: crate::tabs::TabId,
        _script: &str,
        _limit: usize,
        done: Box<dyn FnOnce(Option<String>)>,
    ) {
        done(None);
    }
    /// Applies Settings > Page tools to every open tab (spatial navigation, Ctrl+scroll zoom). Tabs
    /// created later start with them.
    fn apply_page_tools(&mut self) {}
    // --- end page tools ---
}

/// Operations against one logical tab. Implementations may share an environment across tabs.
pub trait TabEngine {
    fn navigate(&mut self, tab: crate::tabs::TabId, url: &url::Url) -> windows::core::Result<()>;
    fn reload(&mut self, tab: crate::tabs::TabId) -> windows::core::Result<()>;
    fn stop(&mut self, tab: crate::tabs::TabId) -> windows::core::Result<()>;
    fn go_back(&mut self, tab: crate::tabs::TabId) -> windows::core::Result<()>;
    fn go_forward(&mut self, tab: crate::tabs::TabId) -> windows::core::Result<()>;
    fn can_go_back(&self, tab: crate::tabs::TabId) -> bool;
    fn can_go_forward(&self, tab: crate::tabs::TabId) -> bool;
    fn set_visible(&mut self, tab: crate::tabs::TabId, visible: bool) -> windows::core::Result<()>;
    fn resize(&mut self, tab: crate::tabs::TabId, bounds: RECT) -> windows::core::Result<()>;
    fn close_tab(&mut self, tab: crate::tabs::TabId) -> windows::core::Result<()>;
}

pub type DiagnosticNavigationCallback = std::rc::Rc<dyn Fn(&'static str, crate::tabs::TabId, u64, Option<bool>, &str)>;

pub type DiagnosticDetailCallback = std::rc::Rc<dyn Fn(&'static str, crate::tabs::TabId, u64)>;
/// Benchmark log only: label, tab, renderer process id, and a short frame token.
pub type RendererPidEventCallback = std::rc::Rc<dyn Fn(&'static str, crate::tabs::TabId, u64, &str)>;

#[derive(Clone, Default)]
pub struct EngineEvents {
    pub address_changed: Option<AddressChangedCallback>,
    pub history_changed: Option<HistoryChangedCallback>,
    pub title_changed: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId, String)>>,
    pub page_loaded: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId)>>,
    pub page_usable: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId)>>,
    pub controller_ready: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId)>>,
    /// A background operation finished; rearm maintenance outside the native callback.
    pub background_maintenance: Option<std::rc::Rc<dyn Fn()>>,
    /// A page element went full screen or left it (a video's full-screen button). The window then
    /// fills its monitor and every bar hides (auto-hide, `src/auto_hide.rs`).
    pub fullscreen_changed: Option<FullscreenChangedCallback>,
    /// A WebView2 pane received focus from the user.
    pub focus_changed: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId)>>,
    pub navigation_started: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId, u64)>>,
    pub navigation_progress:
        Option<std::rc::Rc<dyn Fn(crate::tabs::TabId, NavigationProgressEvent)>>,
    pub favicon_changed: Option<FaviconChangedCallback>,
    /// Validated top-frame credential-submit data; never generated from a payload origin claim.
    pub login_message:
        Option<std::rc::Rc<dyn Fn(crate::tabs::TabId, crate::passwords::LoginMessage)>>,
    pub new_window_requested: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId, url::Url)>>,
    /// A link the user followed is about to load in this tab (a new document, not a redirect or a typed
    /// address). Returning true cancels it: the app opened the page in a new tab instead ("Keep pinned
    /// tabs on their site").
    pub link_navigation: Option<LinkNavigationCallback>,
    /// Notification only: consumers must defer UI and teardown until the callback returns.
    pub process_failed: Option<std::rc::Rc<dyn Fn(ProcessFailure)>>,
    /// Shared browser loss, including environments with no content controller. Defer teardown.
    pub browser_lost: Option<std::rc::Rc<dyn Fn(u32)>>,
    #[allow(clippy::type_complexity)]
    pub controller_failed: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId, u64, i32)>>,
    /// A blocker stopped a request; includes the current-page count and page host when known.
    pub blocked_changed: Option<BlockedChangedCallback>,
    /// A top-level navigation in this tab finished with an error. The flag is true for certificate
    /// errors, which the Site information panel reports as a problem.
    pub navigation_failed: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId, bool)>>,
    pub failed: Option<std::rc::Rc<dyn Fn(windows::core::Error)>>,
    /// Escape went down in this tab's page (unmodified). The key still reaches the page; reader
    /// view uses it to leave itself.
    pub escape_pressed: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId)>>,
    /// A camera, microphone, location or notification request, or a script popup, from this tab's
    /// page was denied (no stored Allow). The origin is the page's canonical origin only.
    /// Bowser never prompts; the toolbar shows a passive indicator.
    pub permission_denied: Option<PermissionDeniedCallback>,
    /// The tab's zoom changed (our own set or the page's Ctrl+wheel). The value is in percent.
    pub zoom_changed: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId, u16)>>,
    pub policy_event: Option<std::rc::Rc<dyn Fn(&'static str)>>,
    /// Benchmark log only: one call per live renderer process (the process id as the count), or one
    /// with 0 when there is none. Used to see whether a first navigation swapped renderers.
    pub renderer_pid_event: Option<RendererPidEventCallback>,
    /// Synthetic-profile diagnostics only. No URLs or arbitrary page titles are recorded.
    pub diagnostic_navigation: Option<DiagnosticNavigationCallback>,
    /// Explicit detail-only native configure spans/counts; absent from ordinary timing arms.
    pub diagnostic_detail: Option<DiagnosticDetailCallback>,
    /// Interaction-only passive controller focus tracing; absent without the explicit opt-in.
    pub diagnostic_focus: Option<std::rc::Rc<crate::performance::PerfLog>>,
    /// A download from a normal tab started, moved or changed state (docs/design/downloads.md).
    /// Without this and `download_plan`, every download is cancelled.
    pub download_event: Option<std::rc::Rc<dyn Fn(crate::downloads::DownloadEvent)>>,
    /// Where a download from a normal tab goes (a path, the Save dialog, or none).
    pub download_plan: Option<DownloadPlanCallback>,
    /// Posts an opaque native menu continuation to the real owning window. No website message.
    #[cfg(feature = "experimental-engine-context-menu")]
    pub engine_menu_deferred: Option<std::rc::Rc<dyn Fn(usize) -> bool>>,
    /// Pure clone-only availability check. A mutable App guard is probed and dropped, never held.
    #[cfg(feature = "experimental-engine-context-menu")]
    pub engine_menu_available: Option<std::rc::Rc<dyn Fn() -> bool>>,
    // --- split view ---
    /// "Open link in split view" was picked on an http(s) link in this tab's page context menu.
    pub open_in_split: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId, url::Url)>>,
    // --- end split view ---
    // --- profiles ---
    /// The profiles other than this window's a link can be opened in, as (listed id, display
    /// name). Empty adds nothing to the menu. Never asked for a private tab.
    pub link_profiles: Option<LinkProfilesFn>,
    /// "Open link in profile" was picked: the listed profile id and the http(s) link.
    pub open_in_profile: Option<std::rc::Rc<dyn Fn(String, url::Url)>>,
    // --- end profiles ---
    // --- address bar, search and bookmarks ---
    /// The page context menu is about to open on a selection or an image: the labels of the search
    /// items to add (none for nothing to add).
    pub context_search: Option<ContextSearchLabelsFn>,
    /// One of those items was picked.
    pub context_search_pick: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId, ContextSearchPick)>>,
    // --- end address bar, search and bookmarks ---
    // --- page tools (T7) ---
    /// The page context menu opened on a text field: the notes it may insert, as (id, menu label).
    pub context_notes: Option<ContextNotesCallback>,
    /// One of those notes was picked.
    pub context_note_pick: Option<std::rc::Rc<dyn Fn(crate::tabs::TabId, u64)>>,
    // --- end page tools ---
}

/// Lists the profiles a link can be opened in, as (listed id, display name).
pub type LinkProfilesFn = std::rc::Rc<dyn Fn() -> Vec<(String, String)>>;

/// Asks for the labels of the search items a page context menu gets.
pub type ContextSearchLabelsFn = std::rc::Rc<dyn Fn(crate::tabs::TabId, &ContextSearchInfo) -> ContextSearchLabels>;

/// What the page context menu was opened on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextSearchInfo {
    /// The selected text, trimmed and cut, when there is a selection.
    pub selection: Option<String>,
    /// The address of the image under the pointer (http or https only).
    pub image: Option<url::Url>,
}

/// The labels of the search items to add to that menu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextSearchLabels {
    pub selection: Option<String>,
    pub image: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextSearchPick {
    Selection(String),
    Image(url::Url),
}

/// Per-site permission decisions, shared between the UI (Site information) and the WebView2 request
/// hook.
pub type PermissionsHandle = std::rc::Rc<std::cell::RefCell<crate::permissions::PermissionStore>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NavigationProgressEvent {
    ContentLoading(u64),
    DomContentLoaded(u64),
    Completed(u64),
}

/// The ad/tracker blocker shared between the UI (site toggle) and the WebView2 request hook.
pub type BlockerHandle = std::rc::Rc<std::cell::RefCell<crate::blocker::BlockerState>>;

/// Optional engine features. The default (nothing) is what benchmark launches use.
#[derive(Clone, Default)]
pub struct EngineExtras {
    /// When set, subresource requests on every tab are checked against the blocker.
    pub blocker: Option<BlockerHandle>,
    /// The blocker private tabs use. It is always consulted for private tabs, whatever the global
    /// switch says (`BlockerState::should_block_private`). Without it, private tabs cannot be
    /// created: they fail closed rather than run unblocked.
    pub private_blocker: Option<BlockerHandle>,
    /// Creates the WebView2 environment with browser extensions enabled. Set only when the
    /// profile has an installed extension, so profiles without one pay nothing.
    pub browser_extensions: bool,
    /// Enabled unpacked extensions, as (id, folder), added once the first page is ready.
    pub startup_extensions: Vec<(String, std::path::PathBuf)>,
    /// Every installed extension as (id, enabled). Once the profile is ready, extensions the
    /// profile still holds that are not enabled here are removed or disabled.
    pub known_extensions: Vec<(String, bool)>,
    /// File that maps Bowser extension ids to WebView2's ids, which differ. Without it a restart
    /// cannot tell which profile extension is which.
    pub extension_ids_file: Option<std::path::PathBuf>,
    /// Owning profile record file; native lifecycle operations revalidate it under a runtime lease.
    pub extension_records_file: Option<std::path::PathBuf>,
    /// Stored per-site permission decisions, consulted for every permission request.
    pub permissions: Option<PermissionsHandle>,
    /// HTML chrome mode: registers the `bowser-ui` scheme on the environment so the chrome views
    /// can be hosted in it (in their own private WebView2 profile). Off in native mode, which
    /// leaves the environment options exactly as before.
    pub chrome_ui_scheme: bool,
}
