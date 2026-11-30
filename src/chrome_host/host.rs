//! Isolated WebView2 host for the HTML chrome toolbar (see docs/html-chrome-protocol.md).
//!
//! Each chrome view is one controller in the active browsing profile's tab environment (shared
//! browser, GPU and network processes), but in its own private, InPrivate WebView2 profile
//! (`CHROME_PROFILE`), so it shares no cookies, storage or permissions with browsing. The page can
//! reach nothing except the embedded assets served through the `bowser-ui` custom scheme, and its
//! only channel back to Rust is the string bridge in `protocol.rs`.

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::{Rc, Weak},
    time::Instant,
};

use url::Url;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, CoTaskMemPWSTR, CoreWebView2CustomSchemeRegistration,
    CreateCoreWebView2ControllerCompletedHandler, DownloadStartingEventHandler,
    FrameCreatedEventHandler, FrameNavigationStartingEventHandler, FocusChangedEventHandler, IFixedEnvironmentOptions4,
    NavigationCompletedEventHandler, NavigationStartingEventHandler, NewWindowRequestedEventHandler, ExecuteScriptCompletedHandler,
    PermissionRequestedEventHandler, ProcessFailedEventHandler, WebMessageReceivedEventHandler,
    WebResourceRequestedEventHandler, Microsoft::Web::WebView2::Win32::*,
};
use windows::{
    Win32::{
        Foundation::{E_FAIL, E_POINTER, HWND, RECT},
        System::Com::IStream,
        UI::{
            Input::KeyboardAndMouse::{GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_MENU, VK_SHIFT},
            Shell::SHCreateMemStream,
        },
    },
    core::{Error, Interface, PCWSTR, PWSTR, Result},
};

use super::{
    assets::{
        self, Asset, DIALOG_START_URL, HOVER_START_URL, NOTES_DIALOG_START_URL, PANEL_START_URL, POPUP_START_URL,
        PRIVACY_DIALOG_START_URL, RAIL_START_URL, RENAME_DIALOG_START_URL, ADDRESS_DIALOG_START_URL, BOOKMARK_BAR_START_URL, RESPONSE_HEADERS, SCHEME, SESSIONS_DIALOG_START_URL, FEEDS_DIALOG_START_URL, TOOLBAR_DIALOG_START_URL,
        SETTINGS_START_URL, START_URL, TABS_START_URL, HISTORY_PAGE_START_URL, DOWNLOADS_PAGE_START_URL,
    },
    protocol::{
        Command, PanelType, ToolBar, MESSAGE_BURST, MESSAGE_RATE_PER_SEC, POPUP_COMMAND_INTERVAL, Throttle,
        TokenBucket, is_popup_command, parse_command,
    },
};
// --- split view ---
use super::{assets::SPLIT_START_URL, protocol::SplitCommand};
// --- end split view ---
use crate::shortcuts::{self, Command as Shortcut};
use super::handshake::{self, ChromeView, DocumentToken, Session, StateIdentity};
use super::shared_renderer::{self, Coordinator, HostId, Step};

const VK_BACK: u32 = 0x08;
const VK_ESCAPE: u32 = 0x1B;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_RIGHT: u32 = 0x27;
const VK_DELETE: u32 = 0x2E;
const VK_A: u32 = 0x41;
const VK_C: u32 = 0x43;
const VK_V: u32 = 0x56;
const VK_X: u32 = 0x58;
const VK_Y: u32 = 0x59;
const VK_Z: u32 = 0x5A;

/// One key press the chrome page did not consume, read from an `AcceleratorKeyPressed` event.
/// Modifiers are the physical state at the time of the event (`GetKeyState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accel {
    pub vk: u32,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// KeyDown or SystemKeyDown. Key-up events are never claimed.
    pub key_down: bool,
    /// SystemKeyDown or SystemKeyUp (Alt is held, or F10).
    pub is_system: bool,
    /// `WasKeyDown`: this key press is an auto-repeat.
    pub repeat: bool,
}

/// Called for each key the chrome page did not consume. Returns true when the key was claimed; the
/// event is then marked handled and never reaches the page.
pub type AccelHandler = Rc<dyn Fn(Accel) -> bool>;

/// Maps a chrome key press to the browser command it runs, if any. Pure.
///
/// Uses the same chord table as the tab WebViews (`shortcuts::command_for`), so modifiers match
/// exactly. Escape never claims a key: it must reach the page (it cancels omnibox edits there).
/// While the HTML omnibox is being edited, editing chords are left to the field: Ctrl+A/C/V/X/Z,
/// Ctrl+Y, Ctrl+Shift+Z, and Ctrl or Shift with Left/Right/Home/End/Backspace/Delete. Alt+Left and
/// Alt+Right stay navigation. Repeats of toggle commands are not claimed.
pub fn accel_command(accel: Accel, omnibox_editing: bool) -> Option<Shortcut> {
    accel_command_gated(accel, omnibox_editing, shortcuts::GatedChords::default())
}

/// [`accel_command`] that also claims the setting-gated chords `gated` binds right now.
pub fn accel_command_gated(
    accel: Accel,
    omnibox_editing: bool,
    gated: shortcuts::GatedChords,
) -> Option<Shortcut> {
    if !accel.key_down || accel.vk == VK_ESCAPE {
        return None;
    }
    if omnibox_editing && is_editing_chord(accel) {
        return None;
    }
    // The live keymap (`crate::commands`): the defaults plus the user's assignments and options.
    let context = crate::commands::ResolveContext {
        gated,
        source: crate::commands::Source::Chrome,
        typing: omnibox_editing,
        host: None,
    };
    let command = crate::commands::resolve(accel.vk, accel.ctrl, accel.shift, accel.alt, &context)?;
    if accel.repeat && shortcuts::is_toggle(command) {
        return None;
    }
    Some(command)
}

/// Key chords the text field uses for editing or selection, so the omnibox keeps them.
fn is_editing_chord(accel: Accel) -> bool {
    match accel.vk {
        // Ctrl+Shift+Delete opens the Privacy dashboard even from the field.
        VK_DELETE if accel.ctrl && accel.shift => false,
        VK_LEFT | VK_RIGHT | VK_HOME | VK_END | VK_BACK | VK_DELETE => accel.ctrl || accel.shift,
        VK_V => accel.ctrl && !accel.shift,
        VK_A | VK_C | VK_X | VK_Z => accel.ctrl,
        VK_Y => accel.ctrl && !accel.shift,
        _ => false,
    }
}

/// Reads the key and modifier state of an accelerator event. `None` when the event cannot be read.
fn read_accel(args: &ICoreWebView2AcceleratorKeyPressedEventArgs) -> Option<Accel> {
    let mut vk = 0u32;
    let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
    let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
    unsafe {
        args.VirtualKey(&mut vk).ok()?;
        args.KeyEventKind(&mut kind).ok()?;
        args.PhysicalKeyStatus(&mut status).ok()?;
    }
    let held = |key: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(key.0)) < 0 };
    Some(Accel {
        vk,
        ctrl: held(VK_CONTROL),
        shift: held(VK_SHIFT),
        alt: held(VK_MENU),
        key_down: matches!(
            kind,
            COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
        ),
        is_system: matches!(
            kind,
            COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_UP
        ),
        repeat: status.WasKeyDown.as_bool(),
    })
}

const TRANSPARENT: COREWEBVIEW2_COLOR = COREWEBVIEW2_COLOR {
    A: 0,
    R: 0,
    G: 0,
    B: 0,
};

type ReadySlot<T> = Rc<RefCell<Option<Box<dyn FnOnce(Result<T>)>>>>;

/// Which page a chrome host shows. Each host accepts only its own start URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Toolbar,
    Tabs,
    Rail,
    Panel,
    Popup,
    Dialog,
    DialogNotes,
    DialogPrivacy,
    DialogRename,
    /// The address bar's QR code and bookmark dialogs (src/win32/address_dialog.rs).
    DialogAddress,
    /// The bookmarks bar under the toolbar (src/win32/bookmark_bar.rs).
    BookmarkBar,
    /// The Sessions panel (Settings > Tabs): saved sessions, saving the open tabs as one.
    DialogSessions,
    /// The Feeds panel: subscriptions, items, preview, OPML import (src/win32/feeds_panel.rs).
    DialogFeeds,
    /// The toolbar customiser docked beside the page (src/win32/toolbar_panel.rs): the address bar's and
    /// the tab bar's buttons as switches. Sends only `panel` (dismiss) and `tbar`.
    DialogToolbar,
    /// The no-activate hover layer: tooltips, the tab hover card and the island menu.
    Hover,
    // --- split view ---
    /// The split view's empty side ("choose a tab") and the tab drop-zone preview.
    Split,
    // --- end split view ---
    /// The settings page shown over a `bowser://settings` tab (docs/design/settings-page.md). The
    /// only view whose commands change settings.
    Settings,
    /// The history page shown over a `bowser://history` tab (docs/design/history-page.md). Sends
    /// only the `hpage` family.
    HistoryPage,
    /// The downloads page shown over a `bowser://downloads` tab (docs/design/downloads.md). Sends
    /// only the `dpage` family.
    DownloadsPage,
}

impl View {
    /// The views whose pages show `data-tip` tooltips through the hover layer (`installTooltips` in
    /// main.ts, panel.ts, dialog.ts and settings-page.ts; the bookmarks bar uses the same helper).
    pub fn shows_tooltips(self) -> bool {
        matches!(self, Self::Toolbar | Self::Tabs | Self::Rail | Self::BookmarkBar | Self::Panel | Self::Dialog | Self::DialogNotes
            | Self::DialogPrivacy | Self::DialogRename | Self::DialogAddress | Self::DialogSessions | Self::DialogFeeds | Self::DialogToolbar | Self::Settings)
    }

    fn persistent(self) -> Option<ChromeView> { match self { Self::Toolbar => Some(ChromeView::Toolbar), Self::Tabs => Some(ChromeView::Tabs), Self::Rail => Some(ChromeView::Rail), _ => None } }

    pub fn start_url(self) -> &'static str {
        match self {
            Self::Toolbar => START_URL,
            Self::Tabs => TABS_START_URL,
            Self::Rail => RAIL_START_URL,
            Self::Panel => PANEL_START_URL,
            Self::Popup => POPUP_START_URL,
            Self::Dialog => DIALOG_START_URL,
            Self::DialogNotes => NOTES_DIALOG_START_URL,
            Self::DialogPrivacy => PRIVACY_DIALOG_START_URL,
            Self::DialogRename => RENAME_DIALOG_START_URL,
            Self::DialogAddress => ADDRESS_DIALOG_START_URL,
            Self::BookmarkBar => BOOKMARK_BAR_START_URL,
            Self::DialogSessions => SESSIONS_DIALOG_START_URL,
            Self::DialogFeeds => FEEDS_DIALOG_START_URL,
            Self::DialogToolbar => TOOLBAR_DIALOG_START_URL,
            Self::Hover => HOVER_START_URL,
            Self::Split => SPLIT_START_URL,
            Self::Settings => SETTINGS_START_URL,
            Self::HistoryPage => HISTORY_PAGE_START_URL,
            Self::DownloadsPage => DOWNLOADS_PAGE_START_URL,
        }
    }
}

/// WebView2 profile that every chrome host runs in. It lives in the browsing profile's environment
/// (sharing its browser, GPU, network and utility processes) but is a separate, InPrivate WebView2
/// profile, so the chrome's cookies, storage, cache and permissions never mix with the tabs' and
/// nothing is written to disk.
pub const CHROME_PROFILE: &str = "BowserChrome";

/// Whether `name` is a valid WebView2 profile name: 1 to 64 ASCII letters, digits, `_` or `-`.
/// (WebView2 also accepts a few more punctuation characters; Bowser keeps to this strict subset.)
pub fn valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Registers the `bowser-ui` scheme on environment options that are about to create the tab
/// environment. Only the chrome webviews have a `WebResourceRequested` handler that serves it, and
/// tab navigation blocks the scheme, so a tab can never load chrome assets.
pub fn register_ui_scheme(options: &impl Interface) -> Result<()> {
    let options4: IFixedEnvironmentOptions4 = options.cast()?;
    let scheme: ICoreWebView2CustomSchemeRegistration =
        CoreWebView2CustomSchemeRegistration::new(SCHEME.to_owned()).into();
    unsafe {
        scheme.SetTreatAsSecure(true)?;
        scheme.SetHasAuthorityComponent(true)?;
        // The generated wrapper method is private (the macro drops the trait's visibility), so the
        // COM slot is called through the vtable; the signature is the same one webview2-com uses
        // in its own tests. No allowed origins are set, so no other origin may request the scheme.
        let schemes = [scheme.as_raw()];
        (Interface::vtable(&options4).SetCustomSchemeRegistrations)(
            Interface::as_raw(&options4),
            1,
            schemes.as_ptr(),
        )
        .ok()
    }
}

/// The WebView2 environment the chrome hosts are created in: the active browsing profile's tab
/// environment, created with the `bowser-ui` scheme registered (see [`register_ui_scheme`]). The
/// chrome itself runs in the private [`CHROME_PROFILE`]. Clones share one environment. Each live
/// host keeps a clone; the engine owns the environment's lifetime, and the window closes its chrome
/// hosts before the engine closes. Closing a host never touches the environment.
#[derive(Clone)]
pub struct ChromeEnv {
    inner: Rc<ICoreWebView2Environment>,
    diagnostic: Option<Rc<crate::performance::PerfLog>>,
    diagnostic_sequence: Rc<Cell<u64>>,
    interaction: Option<Rc<crate::performance::PerfLog>>,
    browser_attached: Rc<dyn Fn(u32) -> bool>,
}

impl ChromeEnv {
    /// Wraps the shared tab environment. It must have been created with [`register_ui_scheme`].
    pub fn new(environment: ICoreWebView2Environment, diagnostic: Option<Rc<crate::performance::PerfLog>>, interaction: Option<Rc<crate::performance::PerfLog>>, browser_attached: Rc<dyn Fn(u32) -> bool>) -> Self {
        Self {
            inner: Rc::new(environment),
            diagnostic,
            diagnostic_sequence: Rc::new(Cell::new(0)),
            interaction,
            browser_attached,
        }
    }
}

impl View {
    fn diagnostic_name(self) -> &'static str {
        match self {
            Self::Toolbar => "toolbar", Self::Tabs => "tabs", Self::Rail => "rail",
            Self::Panel => "panel", Self::Popup => "popup", Self::Dialog => "dialog",
            Self::DialogNotes => "dialog_notes", Self::DialogPrivacy => "dialog_privacy",
            Self::DialogRename => "dialog_rename", Self::DialogAddress => "dialog_address",
            Self::BookmarkBar => "bookmark_bar", Self::DialogSessions => "dialog_sessions",
            Self::DialogFeeds => "dialog_feeds", Self::DialogToolbar => "dialog_toolbar", Self::Hover => "hover", Self::Split => "split",
            Self::Settings => "settings", Self::HistoryPage => "history", Self::DownloadsPage => "downloads",
        }
    }
}

/// Exact embedded chrome URLs only. Unrecognized frame sources are never recorded.
fn diagnostic_frame_view(source: &str) -> Option<&'static str> {
    [View::Toolbar, View::Tabs, View::Rail, View::Panel, View::Popup, View::Dialog,
     View::DialogNotes, View::DialogPrivacy, View::DialogRename, View::DialogAddress,
     View::BookmarkBar, View::DialogSessions, View::DialogFeeds, View::DialogToolbar, View::Hover, View::Split,
     View::Settings, View::HistoryPage, View::DownloadsPage]
        .into_iter().find(|view| view.start_url() == source).map(View::diagnostic_name)
}

impl ChromeEnv {
    fn next_diagnostic_id(&self) -> u64 {
        if self.diagnostic.is_none() { return 0; }
        let id = self.diagnostic_sequence.get().saturating_add(1);
        self.diagnostic_sequence.set(id);
        id
    }
    fn detail(&self, event: &'static str, view: View, id: u64) {
        if let Some(log) = self.diagnostic.as_ref() {
            let _ = log.record_detail(event, view.diagnostic_name(), 0, 0, id);
        }
    }
    /// Detail-only asynchronous attribution. This is not executed by primary timing/resource arms.
    fn snapshot_renderers(&self) {
        let Some(log) = self.diagnostic.clone() else { return; };
        let snapshot = self.next_diagnostic_id();
        let _ = log.record_detail("chrome_snapshot_requested", "all", 0, 0, snapshot);
        let Ok(environment) = self.inner.cast::<ICoreWebView2Environment13>() else {
            let _ = log.record_detail("chrome_snapshot_unsupported", "all", 0, 0, snapshot);
            return;
        };
        let callback_log = log.clone();
        let handler = webview2_com::GetProcessExtendedInfosCompletedHandler::create(Box::new(move |status, infos| {
            let result = status.and_then(|()| {
                let infos = infos.ok_or_else(|| Error::from(E_POINTER))?;
                let mut count = 0u32;
                unsafe { infos.Count(&mut count)?; }
                if count > 512 { return Err(Error::from(E_FAIL)); }
                let mut seen = HashSet::new();
                let mut inventory_seen = HashSet::new();
                for index in 0..count.min(512) {
                    let info = unsafe { infos.GetValueAtIndex(index)? };
                    let process = unsafe { info.ProcessInfo()? };
                    let mut kind = COREWEBVIEW2_PROCESS_KIND::default();
                    let mut pid = 0i32;
                    unsafe { process.Kind(&mut kind)?; process.ProcessId(&mut pid)?; }
                    if kind != COREWEBVIEW2_PROCESS_KIND_RENDERER || pid <= 0 { continue; }
                    let frames = unsafe { info.AssociatedFrameInfos()? };
                    let iterator = unsafe { frames.GetIterator()? };
                    let mut labels = HashSet::new();
                    loop {
                        let mut has = windows::core::BOOL::default();
                        unsafe { iterator.HasCurrent(&mut has)?; }
                        if !has.as_bool() { break; }
                        let frame = unsafe { iterator.GetCurrent()? };
                        let mut source = PWSTR::null();
                        unsafe { frame.Source(&mut source)?; }
                        if let Some(view) = diagnostic_frame_view(&CoTaskMemPWSTR::from(source).to_string()) { labels.insert(view); }
                        let mut more = windows::core::BOOL::default();
                        unsafe { iterator.MoveNext(&mut more)?; }
                        if !more.as_bool() { break; }
                    }
                    // One native counter read per renderer, even if several chrome views share it.
                    let bytes = diagnostic_private_bytes(pid as u32);
                    let inventory_event = if bytes.is_some() { "renderer_private_inventory" } else { "renderer_private_inventory_unavailable" };
                    if inventory_seen.insert(pid) {
                        let _ = callback_log.record_detail(inventory_event, "all", pid as u32, bytes.unwrap_or(0), snapshot);
                    }
                    for label in labels {
                        if seen.insert((pid, label)) {
                            let event = if bytes.is_some() { "chrome_renderer_private" } else { "chrome_renderer_private_unavailable" };
                            let _ = callback_log.record_detail(event, label, pid as u32, bytes.unwrap_or(0), snapshot);
                        }
                    }
                }
                Ok(())
            });
            let event = if result.is_ok() { "chrome_snapshot_completed" } else { "chrome_snapshot_failed" };
            let _ = callback_log.record_detail(event, "all", 0, 0, snapshot);
            Ok(())
        }));
        if unsafe { environment.GetProcessExtendedInfos(&handler) }.is_err() {
            let _ = log.record_detail("chrome_snapshot_failed", "all", 0, 0, snapshot);
        }
    }
}

fn diagnostic_private_bytes(pid: u32) -> Option<u64> {
    use windows::Win32::{Foundation::CloseHandle, System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX},
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    }};
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut counters = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let ok = K32GetProcessMemoryInfo(handle, (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(), counters.cb).as_bool();
        let _ = CloseHandle(handle);
        ok.then_some(counters.PrivateUsage as u64)
    }
}

/// Where a chrome controller sits while its page loads: one pixel at the parent's top-left corner.
///
/// The controller must be visible while it loads. Chromium treats a hidden WebView2 as a background
/// page and drops its renderer to idle priority, so under CPU contention (parallel builds, benchmark
/// workloads) the page can take many seconds, or never, to run its script and post `ready`, and the
/// window keeps the native chrome. One visible pixel keeps the renderer at normal priority without
/// covering native controls (whose clicks a transparent full-size view would swallow) while it loads.
const LOADING_BOUNDS: RECT = RECT { left: 0, top: 0, right: 1, bottom: 1 };

/// Everything the creation callbacks need. Cheap to clone; all fields are shared or Copy.
#[derive(Clone)]
struct Setup {
    env: ChromeEnv,
    parent: HWND,
    bounds: RECT,
    view: View,
    on_command: Rc<dyn Fn(Command)>,
    on_failed: Rc<dyn Fn()>,
    on_accelerator: Option<AccelHandler>,
    ready: ReadySlot<ChromeHost>,
    is_current: Rc<dyn Fn() -> bool>,
}

struct State {
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    /// Keeps the shared environment alive for as long as this host exists.
    _env: ChromeEnv,
    is_current: Rc<dyn Fn() -> bool>,
    view: View,
    diagnostic_id: u64,
    /// Identity in the shared-renderer coordinator (see `shared_renderer.rs`).
    shared_id: HostId,
    focus_trace: Option<crate::performance::FocusTrace>,
    /// The window the controller is a child of; `applied_bounds` are in its client coordinates.
    parent: HWND,
    applied_bounds: RECT,
    /// Where the caller wants the view. Applied once the page has said `ready`; until then the
    /// controller is parked at `LOADING_BOUNDS`.
    wanted_bounds: RECT,
    /// What the caller last asked for. Defaults to visible; only shown once the page has said `ready`.
    wanted_visible: bool,
    applied_visible: Option<bool>,
    /// Set when the page posts `ready`.
    revealed: bool,
    document: Option<Session>,
    verifying_document: Option<u64>,
    closed: bool,
    removers: Vec<Box<dyn FnOnce()>>,
    failures: FailureCounter,
    on_failed: Rc<dyn Fn()>,
    /// Last default background sent to the controller: opaque theme colour, or transparent glass.
    backdrop: Option<(u8, u8, u8, u8)>,
}

#[derive(Default)]
struct FailureCounter {
    consecutive: u8,
    tripped: bool,
}

impl FailureCounter {
    /// Returns true exactly once, on the third consecutive failure.
    fn record(&mut self, success: bool) -> bool {
        if success {
            self.consecutive = 0;
            return false;
        }
        self.consecutive = self.consecutive.saturating_add(1);
        if self.consecutive >= 3 && !self.tripped {
            self.tripped = true;
            return true;
        }
        false
    }
}

/// A WebView2 controller showing one chrome view. Clones share one controller.
#[derive(Clone)]
pub struct ChromeHost {
    state: Rc<RefCell<State>>,
    focus_trace: Option<crate::performance::FocusTrace>,
}

/// Parent, geometry and callbacks used to create one HTML chrome controller.
pub struct ChromeHostOptions {
    pub parent: HWND,
    pub bounds: RECT,
    pub view: View,
    pub on_command: Rc<dyn Fn(Command)>,
    pub on_failed: Rc<dyn Fn()>,
    pub on_accelerator: Option<AccelHandler>,
}

impl ChromeHost {
    pub(crate) fn owner_current(&self) -> bool {
        self.state.try_borrow().ok().is_some_and(|s| !s.closed && (s.is_current)())
    }
    pub(crate) fn awaiting_initial(&self) -> bool {
        self.state.try_borrow().ok().is_some_and(|s| !s.closed && (s.is_current)() && s.document.as_ref().is_some_and(Session::awaiting_initial))
    }
    pub(crate) fn applied(&self) -> bool {
        self.state.try_borrow().ok().is_some_and(|s| !s.closed && (s.is_current)() && s.document.as_ref().is_some_and(Session::live))
    }

    pub(crate) fn document_current(&self, document: &DocumentToken) -> bool {
        self.state.try_borrow().ok().is_some_and(|s| !s.closed && (s.is_current)() && s.document.as_ref().is_some_and(|d| d.document_current(document)))
    }

    pub(crate) fn document_lease(&self, document: DocumentToken) -> Rc<dyn Fn() -> bool> {
        let weak = Rc::downgrade(&self.state);
        Rc::new(move || weak.upgrade().is_some_and(|state| state.try_borrow().ok().is_some_and(|s|
            !s.closed && (s.is_current)() && s.document.as_ref().is_some_and(|d| d.live() && d.document_current(&document)))))
    }

    pub(crate) fn document_epoch(&self) -> Option<u64> {
        self.state.try_borrow().ok()?.document.as_ref().map(Session::epoch)
    }

    fn navigation_started(&self) -> Option<u64> {
        let (epoch, controller, failed) = {
            let mut s = self.state.try_borrow_mut().ok()?;
            if s.closed || !(s.is_current)() { return None; }
            let epoch = s.document.as_mut()?.navigate()?;
            s.verifying_document = None;
            s.revealed = false;
            s.applied_bounds = UNKNOWN_BOUNDS;
            (epoch, s.controller.clone(), s.on_failed.clone())
        };
        let current = || self.state.try_borrow().ok().is_some_and(|s| !s.closed && (s.is_current)() && s.document.as_ref().is_some_and(|d| d.epoch() == epoch && d.awaiting_document()));
        let result = handshake::reveal_transaction(current, || unsafe { controller.SetBounds(LOADING_BOUNDS) }, || unsafe { controller.SetIsVisible(true) });
        if result.is_err() && current() {
            if let Ok(mut s) = self.state.try_borrow_mut() { if let Some(d) = &mut s.document { d.fail(); } }
            failed();
        } else if matches!(result, Ok(true)) && let Ok(mut s) = self.state.try_borrow_mut() {
            s.applied_bounds = LOADING_BOUNDS;
            s.applied_visible = Some(true);
        }
        Some(epoch)
    }

    fn verify_document(&self, view: ChromeView, document: DocumentToken, command: Rc<dyn Fn(Command)>) {
        let (epoch, webview) = {
            let Ok(mut s) = self.state.try_borrow_mut() else { return; };
            if s.closed || !(s.is_current)() || s.view.persistent() != Some(view) { return; }
            let Some(d) = &s.document else { return; };
            if !d.awaiting_document() || s.verifying_document.is_some() { return; }
            let epoch = d.epoch();
            s.verifying_document = Some(epoch);
            (epoch, s.webview.clone())
        };
        let weak = Rc::downgrade(&self.state);
        let script = wide(&format!("window.__bowserChromeDocument === \"{}\"", document.wire()));
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, result| {
            let Some(shared) = weak.upgrade() else { return Ok(()); };
            let accepted = shared.try_borrow_mut().ok().is_some_and(|mut s| {
                if s.verifying_document != Some(epoch) { return false; }
                s.verifying_document = None;
                status.is_ok() && result.to_string().trim() == "true" && !s.closed && (s.is_current)() && s.document.as_mut().is_some_and(|d| d.ready(epoch, document.clone()))
            });
            if accepted { command(Command::ChromeReady { view, document: document.clone() }); }
            Ok(())
        }));
        if unsafe { webview.ExecuteScript(PCWSTR(script.as_ptr()), &handler) }.is_err() {
            if let Ok(mut s) = self.state.try_borrow_mut() { if s.verifying_document == Some(epoch) { s.verifying_document = None; } }
        }
    }

    pub(crate) fn begin_initial_state(&self) -> Option<StateIdentity> {
        let mut s = self.state.try_borrow_mut().ok()?;
        if s.closed || !(s.is_current)() { return None; }
        s.document.as_mut()?.begin()
    }

    pub(crate) fn finish_initial_state(&self) -> Result<()> {
        let (id, parts, webview) = {
            let mut s = self.state.try_borrow_mut().map_err(|_| fail("Chrome host is busy"))?;
            if s.closed || !(s.is_current)() { return Err(fail("Chrome host is closed")); }
            let (id, parts) = s.document.as_mut().and_then(Session::finish).ok_or_else(|| fail("Incomplete chrome state"))?;
            (id, parts, s.webview.clone())
        };
        // Persistent chrome (tabs, toolbar, rail) never says `ready`: the spoiler setting goes out ahead of
        // its first state, so the tab strip and the address bar never render a title unmasked. The page
        // ignores it outside its own listener (`ui/src/spoiler-config.ts`); the state handshake never sees it.
        // Posted straight to the page, not through `post_json`: the state session would take it for state.
        {
            post_spoiler_messages(&webview, &spoiler_config_json(crate::spoiler::current()));
        }
        for frame in id.frames(parts) {
            if !self.document_current(&id.document) { return Err(fail("Chrome document changed")); }
            let message = wide(&frame);
            unsafe { webview.PostWebMessageAsJson(PCWSTR(message.as_ptr()))?; }
        }
        Ok(())
    }

    pub(crate) fn needs_initial_refresh(&self, id: &StateIdentity) -> bool {
        self.state.try_borrow().ok().is_some_and(|s| s.document.as_ref().is_some_and(|d| d.needs_refresh(id)))
    }

    /// The applied bundle is revealable but older than the current state (the resend budget is
    /// spent); the caller resends that view's state live after the reveal.
    pub(crate) fn applied_stale(&self, id: &StateIdentity) -> bool {
        self.state.try_borrow().ok().is_some_and(|s| s.document.as_ref().is_some_and(|d| d.stale(id)))
    }

    pub(crate) fn applied_identity(&self) -> Option<StateIdentity> {
        self.state.try_borrow().ok()?.document.as_ref()?.applied_identity()
    }

    pub(crate) fn reveal_applied(&self, id: &StateIdentity, bounds: RECT, visible: bool) -> Result<bool> {
        let controller = {
            let mut s = self.state.try_borrow_mut().map_err(|_| fail("Chrome host is busy"))?;
            s.wanted_bounds = bounds; s.wanted_visible = visible;
            s.controller.clone()
        };
        let current = || self.state.try_borrow().ok().is_some_and(|s| !s.closed && (s.is_current)() && same_rect(s.wanted_bounds, bounds) && s.wanted_visible == visible && s.document.as_ref().is_some_and(|d| d.can_reveal(id)));
        let shown = handshake::reveal_transaction(current, || unsafe { controller.SetBounds(bounds) }, || unsafe { controller.SetIsVisible(visible) })?;
        if !shown { return Ok(false); }
        let mut s = self.state.try_borrow_mut().map_err(|_| fail("Chrome host is busy"))?;
        if s.closed || !(s.is_current)() || !s.document.as_mut().is_some_and(|d| d.revealed(id)) { return Ok(false); }
        s.revealed = true;
        s.wanted_bounds = bounds;
        s.applied_bounds = bounds;
        s.wanted_visible = visible;
        s.applied_visible = Some(visible);
        s._env.detail("chrome_state_applied", s.view, s.diagnostic_id);
        let diagnostic = s.view == View::Toolbar && s._env.interaction.is_some();
        drop(s);
        if diagnostic { let _ = self.post_json(r#"{"v":1,"t":"diagnosticInteraction","enabled":true}"#); }
        Ok(true)
    }

    /// Starts creating a controller for `view` in the shared `env`, as a child of `parent`. `on_ready`
    /// runs once, with the host or the reason creation failed. Persistent chrome stays parked until
    /// its exact document/state handshake succeeds; other views retain their `ready` contract. `on_accelerator`, when given, sees each key the page did not consume (see
    /// [`AccelHandler`]). Returns an error only when the request could not be started; then
    /// `on_ready` never runs.
    pub fn create(
        env: &ChromeEnv,
        options: ChromeHostOptions,
        on_ready: impl FnOnce(Result<ChromeHost>) + 'static,
    ) -> Result<()> {
        Self::create_guarded(env, options, Rc::new(|| true), on_ready)
    }

    /// A revocable owner lease, checked before configuring an asynchronously returned controller.
    /// The window cannot enforce this boundary in on_ready: configure runs before that callback.
    pub(crate) fn create_guarded(
        env: &ChromeEnv,
        options: ChromeHostOptions,
        is_current: Rc<dyn Fn() -> bool>,
        on_ready: impl FnOnce(Result<ChromeHost>) + 'static,
    ) -> Result<()> {
        let ChromeHostOptions { parent, bounds, view, on_command, on_failed, on_accelerator } = options;
        let setup = Setup {
            env: env.clone(),
            parent,
            bounds,
            view,
            on_command,
            on_failed,
            on_accelerator,
            ready: Rc::new(RefCell::new(Some(Box::new(on_ready)))),
            is_current,
        };
        env.detail("chrome_host_requested", view, 0);
        create_controller(&env.inner, setup)
    }

    /// Opaque window colour while chrome floats over a page, or transparent so glass shows through.
    /// The same colour is not sent twice. A wrong colour here is the white or black frame during a slide.
    pub fn set_backdrop(&self, opaque: Option<(u8, u8, u8)>) -> Result<()> {
        let next = match opaque {
            Some((r, g, b)) => (r, g, b, 255),
            None => (0, 0, 0, 0),
        };
        let controller = {
            let state = self.state.try_borrow().map_err(|_| fail("Chrome host is busy"))?;
            if state.closed { return Err(fail("Chrome host is closed")); }
            if state.backdrop == Some(next) { return Ok(()); }
            state.controller.clone()
        };
        let controller2: ICoreWebView2Controller2 = controller.cast()?;
        let color = COREWEBVIEW2_COLOR { A: next.3, R: next.0, G: next.1, B: next.2 };
        self.observe(unsafe { controller2.SetDefaultBackgroundColor(color) })?;
        self.state.try_borrow_mut().map_err(|_| fail("Chrome host is busy"))?.backdrop = Some(next);
        Ok(())
    }

    pub fn set_bounds(&self, bounds: RECT) -> Result<()> {
        let controller = {
            let mut state = self.state.try_borrow_mut().map_err(|_| fail("Chrome host is busy"))?;
            if state.closed || !(state.is_current)() { return Err(fail("Chrome host is closed")); }
            state.wanted_bounds = bounds;
            if !state.revealed { return Ok(()); }
            if !needs_set_bounds(state.applied_bounds, bounds) { return Ok(()); }
            state.controller.clone()
        };
        self.observe(unsafe { controller.SetBounds(bounds) })?;
        self.state.try_borrow_mut().map_err(|_| fail("Chrome host is busy"))?.applied_bounds = bounds;
        Ok(())
    }

    /// The controller's bounds in screen coordinates, or `None` when the host is closed or busy.
    pub fn screen_bounds(&self) -> Option<RECT> {
        let (parent, bounds) = {
            let state = self.state.try_borrow().ok()?;
            if state.closed { return None; }
            (state.parent, state.applied_bounds)
        };
        if same_rect(bounds, UNKNOWN_BOUNDS) {
            return None;
        }
        let mut origin = windows::Win32::Foundation::POINT::default();
        if !unsafe { windows::Win32::Graphics::Gdi::ClientToScreen(parent, &mut origin) }.as_bool() {
            return None;
        }
        Some(RECT {
            left: origin.x + bounds.left,
            top: origin.y + bounds.top,
            right: origin.x + bounds.right,
            bottom: origin.y + bounds.bottom,
        })
    }

    // --- auto-hide (T11) ---
    /// Puts this view's window above its siblings (the tab pages, which are created later and so
    /// start on top). Auto-hide floats a revealed bar over the page with it. The controller does not
    /// expose its window, so it is found among the parent's children by its bounds; nothing happens
    /// when no child has exactly them. Never activates anything and moves and resizes nothing.
    pub fn raise_to_top(&self) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindow, GetWindowRect, HWND_TOP, GW_CHILD, GW_HWNDNEXT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
        };
        let (parent, revealed) = match self.state.try_borrow() {
            Ok(state) if !state.closed && state.revealed && state.applied_visible != Some(false) => (state.parent, true),
            _ => return,
        };
        let Some(want) = self.screen_bounds().filter(|_| revealed) else { return };
        let mut child = unsafe { GetWindow(parent, GW_CHILD) }.ok();
        let mut first = true;
        while let Some(window) = child {
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(window, &mut rect) }.is_ok()
                && rect.left == want.left
                && rect.top == want.top
                && rect.right == want.right
                && rect.bottom == want.bottom
            {
                if !first {
                    unsafe {
                        let _ = SetWindowPos(window, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                    }
                }
                return;
            }
            first = false;
            child = unsafe { GetWindow(window, GW_HWNDNEXT) }.ok();
        }
    }
    // --- end auto-hide ---

    /// Sends one JSON message to the page and reports failure to the caller.
    /// Posts a spoiler setting message straight to the page. Not through `post_json`: persistent chrome's
    /// state session would take it for state (a part of the initial bundle, or a reason to refresh).
    /// A page that has not loaded yet drops it and gets the setting at `ready` or with its initial state.
    fn post_spoiler_config(&self, json: &str) {
        let webview = {
            let Ok(state) = self.state.try_borrow() else { return; };
            if state.closed || !(state.is_current)() { return; }
            state.webview.clone()
        };
        post_spoiler_messages(&webview, json);
    }

    pub fn post_json(&self, json: &str) -> Result<()> {
        let webview = {
            let mut state = self.state.try_borrow_mut().map_err(|_| fail("Chrome host is busy"))?;
            if state.closed || !(state.is_current)() { return Err(fail("Chrome host is closed")); }
            if let Some(result) = state.document.as_mut().and_then(|d| d.capture(json)) {
                return if result { Ok(()) } else { Err(fail("Chrome state is not live")) };
            }
            state.webview.clone()
        };
        let message = wide(json);
        self.observe(unsafe { webview.PostWebMessageAsJson(PCWSTR(message.as_ptr())) })
    }

    /// Moves keyboard focus into the chrome page (programmatic move).
    pub(crate) fn focus_document(&self, document: &DocumentToken) -> Result<()> {
        if !self.applied() || !self.document_current(document) { return Err(fail("Chrome document changed")); }
        self.focus()
    }

    /// Moves keyboard focus into a normal host page (programmatic move).
    pub fn focus(&self) -> Result<()> {
        let controller = {
            let state = self.state.try_borrow().map_err(|_| {
                if let Some(trace)=&self.focus_trace {trace.record("interaction_chrome_move_busy",None);}
                fail("Chrome host is busy")
            })?;
            if state.closed {
                if let Some(trace)=&self.focus_trace {trace.record("interaction_chrome_move_closed",None);}
                return Err(fail("Chrome host is closed"));
            }
            state.controller.clone()
        };
        if let Some(trace)=&self.focus_trace {trace.record("interaction_chrome_move_request",None);}
        let result=unsafe { controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
        if let Some(trace)=&self.focus_trace {trace.result("interaction_chrome_move_result",&result);}
        self.observe(result)
    }

    /// Starts suspension. Initiation errors are returned; completion failures notify `on_failed`.
    pub fn try_suspend(&self) -> Result<()> {
        let webview = {
            let state = self.state.try_borrow().map_err(|_| fail("Chrome host is busy"))?;
            if state.closed { return Err(fail("Chrome host is closed")); }
            state.webview.clone()
        };
        let webview3: ICoreWebView2_3 = webview.cast()?;
        let weak = Rc::downgrade(&self.state);
        let handler = webview2_com::TrySuspendCompletedHandler::create(Box::new(
            move |result, suspended| {
                if result.is_err() || !suspended {
                    if let Some(state) = weak.upgrade() {
                        let callback = state
                            .try_borrow()
                            .ok()
                            .filter(|s| !s.closed)
                            .map(|s| s.on_failed.clone());
                        if let Some(callback) = callback { callback(); }
                    }
                }
                Ok(())
            },
        ));
        self.observe(unsafe { webview3.TrySuspend(&handler) })
    }

    /// Wakes a suspended page. COM and re-entry errors are returned to the caller.
    pub fn resume(&self) -> Result<()> {
        let webview = {
            let state = self.state.try_borrow().map_err(|_| fail("Chrome host is busy"))?;
            if state.closed { return Err(fail("Chrome host is closed")); }
            state.webview.clone()
        };
        let webview3: ICoreWebView2_3 = webview.cast()?;
        self.observe(unsafe { webview3.Resume() })
    }

    /// Records the caller's visibility. The controller is only shown once the page is ready.
    pub fn set_visible(&self, visible: bool) -> Result<()> {
        let controller = {
            let mut state = self.state.try_borrow_mut().map_err(|_| fail("Chrome host is busy"))?;
            if state.closed || !(state.is_current)() { return Err(fail("Chrome host is closed")); }
            state.wanted_visible = visible;
            if !state.revealed { return Ok(()); }
            if state.applied_visible == Some(visible) { return Ok(()); }
            state.controller.clone()
        };
        self.observe(unsafe { controller.SetIsVisible(visible) })?;
        let mut state = self.state.try_borrow_mut().map_err(|_| fail("Chrome host is busy"))?;
        state.applied_visible = Some(visible);
        state.applied_bounds = applied_after_visibility(state.applied_bounds, visible);
        state._env.detail(if visible { "chrome_host_shown" } else { "chrome_host_hidden" }, state.view, state.diagnostic_id);
        // Shown with no `set_bounds` since the hide: put the window back where the caller wants it.
        let wanted = state.wanted_bounds;
        let replace = visible && needs_set_bounds(state.applied_bounds, wanted);
        drop(state);
        if replace {
            self.set_bounds(wanted)?;
        }
        Ok(())
    }

    pub fn close(&self) {
        let (controller, removers) = {
            let Ok(mut state) = self.state.try_borrow_mut() else { return; };
            if state.closed { return; }
            state.closed = true;
            if let Some(document) = &mut state.document { document.fail(); }
            state._env.detail("chrome_host_close_requested", state.view, state.diagnostic_id);
            (state.controller.clone(), std::mem::take(&mut state.removers))
        };
        for remove in removers { remove(); }
        let closed = unsafe { controller.Close() }.is_ok();
        let shared_id = {
            let state = self.state.borrow();
            state._env.detail(if closed { "chrome_host_close_succeeded" } else { "chrome_host_close_failed" }, state.view, state.diagnostic_id);
            state.shared_id
        };
        // Nothing may wait for, or open through, this view any longer.
        run_steps(with_coordinator(|c, now| c.gone(shared_id, now)));
    }

    fn observe(&self, result: Result<()>) -> Result<()> {
        let failed = {
            let mut state = self.state.try_borrow_mut().map_err(|_| fail("Chrome host is busy"))?;
            if state.closed { return Err(fail("Chrome host is closed")); }
            if state.failures.record(result.is_ok()) { Some(state.on_failed.clone()) } else { None }
        };
        if let Some(on_failed) = failed { on_failed(); }
        result
    }
}

impl Drop for ChromeHost {
    fn drop(&mut self) {
        if Rc::strong_count(&self.state) == 1 {
            self.close();
        }
    }
}

fn fail(message: &str) -> Error {
    Error::new(E_FAIL, message)
}

fn same_rect(a: RECT, b: RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

/// Bounds no `set_bounds` ever asks for: the controller's window is somewhere unknown.
const UNKNOWN_BOUNDS: RECT = RECT { left: i32::MIN, top: i32::MIN, right: i32::MIN, bottom: i32::MIN };

/// Whether `set_bounds(wanted)` must call the controller, given the bounds it last applied.
fn needs_set_bounds(applied: RECT, wanted: RECT) -> bool {
    !same_rect(applied, wanted)
}

/// What a host still knows of its window's position after a visibility change. A hidden
/// controller's window does not keep the bounds it was given: minimising the main window from
/// maximised moves it with the client origin (the frame inset, 8 px at 96 DPI), and nothing moves it
/// back. So after a hide the next `set_bounds` always re-applies, even with unchanged bounds.
fn applied_after_visibility(applied: RECT, visible: bool) -> RECT {
    if visible { applied } else { UNKNOWN_BOUNDS }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Runs the one-shot ready callback, if it has not run yet.
fn finish<T>(ready: &ReadySlot<T>, result: Result<T>) {
    let callback = ready.borrow_mut().take();
    if let Some(callback) = callback {
        callback(result);
    }
}

/// Whether a chrome host should fall back to native chrome after a `ProcessFailed` of `kind`.
///
/// The chrome shares the tab environment, so it also hears about shared processes that WebView2
/// restarts on its own (GPU, utility, sandbox helper, plugin, unknown); the chrome page survives
/// those and stays. A browser-process exit, or the chrome's own renderer exiting or hanging, ends
/// the chrome page: fall back. A failure whose kind cannot be read also falls back (`None`).
fn process_failure_is_fatal(kind: Option<COREWEBVIEW2_PROCESS_FAILED_KIND>) -> bool {
    !matches!(
        kind,
        Some(
            COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED
                | COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED
                | COREWEBVIEW2_PROCESS_FAILED_KIND_SANDBOX_HELPER_PROCESS_EXITED
                | COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_PLUGIN_PROCESS_EXITED
                | COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_BROKER_PROCESS_EXITED
                | COREWEBVIEW2_PROCESS_FAILED_KIND_UNKNOWN_PROCESS_EXITED
        )
    )
}

fn create_controller(environment: &ICoreWebView2Environment, setup: Setup) -> Result<()> {
    debug_assert!(valid_profile_name(CHROME_PROFILE));
    let environment10: ICoreWebView2Environment10 = environment.cast()?;
    let options = unsafe { environment10.CreateCoreWebView2ControllerOptions()? };
    // A separate, in-memory WebView2 profile: the chrome never shares cookies, storage, cache or
    // permissions with the browsing profile, and nothing persists on disk. Both are required; a
    // runtime that refuses either fails creation and the window keeps its native chrome.
    let profile_name = wide(CHROME_PROFILE);
    unsafe {
        options.SetProfileName(PCWSTR(profile_name.as_ptr()))?;
        options.SetIsInPrivateModeEnabled(true)?;
    }
    // Preferred path: transparent background set at creation. If the runtime lacks
    // ControllerOptions3 the value is applied right after creation instead (see `prepare`).
    let background_at_creation = unsafe {
        options
            .cast::<ICoreWebView2ControllerOptions3>()
            .and_then(|options3| options3.SetDefaultBackgroundColor(TRANSPARENT))
            .is_ok()
    };
    let environment = environment.clone();
    let handler_setup = setup.clone();
    let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
        move |status, controller| {
            if !(handler_setup.is_current)() {
                // No handler installation, navigation, or reveal on a dead/reused owner HWND.
                if let Some(controller) = controller { unsafe { let _ = controller.Close(); } }
                handler_setup.ready.borrow_mut().take();
                return Ok(());
            }
            handler_setup.env.detail("chrome_controller_result", handler_setup.view, 0);
            let result = match (status, controller) {
                (Ok(()), Some(controller)) => {
                    configure(&environment, controller, &handler_setup, background_at_creation)
                }
                (Err(error), _) => Err(error),
                _ => Err(Error::from(E_POINTER)),
            };
            finish(&handler_setup.ready, result);
            Ok(())
        },
    ));
    unsafe {
        environment10.CreateCoreWebView2ControllerWithOptions(setup.parent, &options, &handler)
    }
}

/// Builds the host around a fresh controller. Once the `ChromeHost` exists, dropping it on an
/// error closes the controller and removes any handlers already installed.
fn configure(
    environment: &ICoreWebView2Environment,
    controller: ICoreWebView2Controller,
    setup: &Setup,
    background_at_creation: bool,
) -> Result<ChromeHost> {
    let webview = match unsafe { controller.CoreWebView2() } {
        Ok(webview) => webview,
        Err(error) => {
            let _ = unsafe { controller.Close() };
            return Err(error);
        }
    };
    let focus_trace=setup.env.interaction.as_ref().map(|log|crate::performance::FocusTrace::new(log.clone(),setup.view.diagnostic_name(),0));
    let host = ChromeHost {
        focus_trace: focus_trace.clone(),
        state: Rc::new(RefCell::new(State {
            controller,
            webview,
            _env: setup.env.clone(),
            is_current: setup.is_current.clone(),
            view: setup.view,
            diagnostic_id: setup.env.next_diagnostic_id(),
            shared_id: next_shared_id(),
            focus_trace,
            parent: setup.parent,
            applied_bounds: LOADING_BOUNDS,
            wanted_bounds: setup.bounds,
            wanted_visible: true,
            applied_visible: Some(true),
            revealed: false,
            document: setup.view.persistent().map(Session::new),
            verifying_document: None,
            closed: false,
            removers: Vec::new(),
            failures: FailureCounter::default(),
            on_failed: setup.on_failed.clone(),
            backdrop: None,
        })),
    };
    setup.env.detail("chrome_configure_started", setup.view, host.state.borrow().diagnostic_id);
    prepare(&host, environment, setup, background_at_creation)?;
    setup.env.detail("chrome_configure_finished", setup.view, host.state.borrow().diagnostic_id);
    LIVE_HOSTS.with(|hosts| {
        let mut hosts = hosts.borrow_mut();
        hosts.retain(|weak| weak.strong_count() > 0);
        hosts.push(Rc::downgrade(&host.state));
    });
    Ok(host)
}

thread_local! {
    /// Every chrome host created on this (UI) thread, so a spoiler setting change can reach them all.
    static LIVE_HOSTS: RefCell<Vec<Weak<RefCell<State>>>> = const { RefCell::new(Vec::new()) };
}

/// The message that tells a chrome view whether Spoiler Firewall masks its lists and in which mode
/// (`ui/src/spoiler-config.ts`). Sent when a view says `ready` and whenever the setting changes.
pub fn spoiler_config_json(settings: crate::spoiler::SpoilerSettings) -> String {
    format!(r#"{{"v":1,"t":"spoiler","on":{},"mode":"{}"}}"#, settings.enabled, settings.mode.key())
}

/// The verified term update for the chrome views' own engine copy (SFW.lexicon.extend): the same
/// lexicon object the page bundle gets (spoiler_feed::current_lexicon_json), or None when no
/// feed is held. At most 256 KB, and only a balanced object with no raw line separators.
pub fn spoiler_feed_json() -> Option<String> {
    let lexicon = crate::spoiler_feed::current_lexicon_json()?;
    spoiler_feed_message(&lexicon)
}

fn spoiler_feed_message(lexicon: &str) -> Option<String> {
    if !crate::spoiler::is_embeddable_object(lexicon) {
        return None;
    }
    let message = format!(r#"{{"v":1,"t":"spoilerFeed","lexicon":{lexicon}}}"#);
    (message.len() <= 256 * 1024).then_some(message)
}

/// Posts the setting message, then the term update when one is held, straight to the page.
fn post_spoiler_messages(webview: &ICoreWebView2, config_json: &str) {
    let message = wide(config_json);
    let _ = unsafe { webview.PostWebMessageAsJson(PCWSTR(message.as_ptr())) };
    if let Some(feed) = spoiler_feed_json() {
        let message = wide(&feed);
        let _ = unsafe { webview.PostWebMessageAsJson(PCWSTR(message.as_ptr())) };
    }
}

/// Posts the live spoiler setting (and term update) to every chrome view.
pub fn broadcast_spoiler_config() {
    let json = spoiler_config_json(crate::spoiler::current());
    let targets: Vec<Rc<RefCell<State>>> = LIVE_HOSTS.with(|hosts| hosts.borrow().iter().filter_map(Weak::upgrade).collect());
    for shared in targets {
        ChromeHost { state: shared, focus_trace: None }.post_spoiler_config(&json);
    }
}

/// Geometry, settings, handlers, then the first navigation. Handlers exist before navigation.
fn prepare(
    host: &ChromeHost,
    environment: &ICoreWebView2Environment,
    setup: &Setup,
    background_at_creation: bool,
) -> Result<()> {
    let current = || if (setup.is_current)() { Ok(()) } else { Err(fail("Chrome owner changed")) };
    let (controller, webview) = {
        let state = host.state.borrow();
        (state.controller.clone(), state.webview.clone())
    };
    accept_browser_attachment(&*setup.is_current, || {
        let mut pid = 0;
        unsafe { webview.BrowserProcessId(&mut pid)?; }
        Ok(pid)
    }, &*setup.env.browser_attached)?;
    unsafe {
        // Loads while visible but parked at one pixel (see `LOADING_BOUNDS`); `reveal` moves it.
        current()?;
        controller.SetBounds(LOADING_BOUNDS)?;
        current()?;
        controller.SetIsVisible(true)?;
        current()?;
        if !background_at_creation {
            let controller2: ICoreWebView2Controller2 = controller.cast()?;
            controller2.SetDefaultBackgroundColor(TRANSPARENT)?;
        }
        if let Ok(controller4) = controller.cast::<ICoreWebView2Controller4>() {
            controller4.SetAllowExternalDrop(false)?;
        }
    }
    current()?;
    verify_chrome_profile(&webview)?;
    current()?;
    configure_settings(&webview)?;
    current()?;
    install_handlers(host, environment, setup, &webview)?;
    current()?;
    start_page(host, setup)
}

/// What a configured host still has to be given: its page.
#[derive(Clone)]
struct Pending {
    id: HostId,
    state: Weak<RefCell<State>>,
}

thread_local! {
    /// Which chrome views load on their own and which are opened by a loaded chrome view so they share
    /// its renderer process (`shared_renderer.rs`).
    static COORDINATOR: RefCell<Coordinator<Pending>> = RefCell::new(Coordinator::default());
    static NEXT_SHARED_ID: Cell<HostId> = const { Cell::new(1) };
    static OPEN_TIMER: Cell<usize> = const { Cell::new(0) };
    static CLOCK: Instant = Instant::now();
}

fn next_shared_id() -> HostId {
    NEXT_SHARED_ID.with(|next| { let id = next.get(); next.set(id + 1); id })
}

fn now_ms() -> u64 {
    CLOCK.with(|start| start.elapsed().as_millis() as u64)
}

/// Runs `f` on the coordinator. A re-entrant call (a close while a decision is being made) is a no-op;
/// the pending views are then picked up by the next event or by the timer.
fn with_coordinator(f: impl FnOnce(&mut Coordinator<Pending>, u64) -> Vec<Step<Pending>>) -> Vec<Step<Pending>> {
    COORDINATOR.with(|c| c.try_borrow_mut().map(|mut c| f(&mut c, now_ms())).unwrap_or_default())
}

/// Decides how this configured host gets its page: loading it itself (the first chrome view of the
/// environment, or any view when the shared-renderer path is unavailable) or waiting to be opened by
/// a loaded sibling. The host's own direct load happens here so its error fails the creation.
fn start_page(host: &ChromeHost, setup: &Setup) -> Result<()> {
    let (id, pending) = {
        let state = host.state.borrow();
        (state.shared_id, Pending { id: state.shared_id, state: Rc::downgrade(&host.state) })
    };
    let env = Rc::as_ptr(&setup.env.inner) as usize;
    let steps = with_coordinator(|c, now| c.register(id, env, setup.view.start_url(), setup.view != View::Split, pending, now));
    let mut own = Ok(());
    let mut rest = Vec::new();
    for step in steps {
        match step {
            Step::Navigate(pending) if pending.id == id => own = navigate_pending(&pending),
            other => rest.push(other),
        }
    }
    run_steps(rest);
    own
}

/// Loads a pending host's own start url.
fn navigate_pending(pending: &Pending) -> Result<()> {
    let Some(shared) = pending.state.upgrade() else { return Ok(()); };
    let (webview, url, live) = {
        let state = shared.try_borrow().map_err(|_| fail("Chrome host is busy"))?;
        (state.webview.clone(), state.view.start_url(), !state.closed && (state.is_current)())
    };
    if !live { return Ok(()); }
    let start = wide(url);
    unsafe { webview.Navigate(PCWSTR(start.as_ptr())) }
}

/// Carries out coordinator decisions, then re-arms the timer for the next deadline.
fn run_steps(steps: Vec<Step<Pending>>) {
    for step in steps {
        match step {
            Step::Navigate(pending) => {
                if navigate_pending(&pending).is_err() {
                    let failed = pending.state.upgrade().and_then(|s| s.try_borrow().ok().map(|s| s.on_failed.clone()));
                    if let Some(failed) = failed { failed(); }
                }
            }
            Step::Open { opener, url } => open_through(opener, url),
        }
    }
    rearm_open_timer();
}

/// Asks the loaded chrome view `opener` to `window.open` the waiting view's start url. Its
/// `NewWindowRequested` handler answers with the waiting view's pre-created WebView.
fn open_through(opener: HostId, url: &'static str) {
    let webview = LIVE_HOSTS.with(|hosts| {
        hosts.borrow().iter().filter_map(Weak::upgrade).find_map(|shared| {
            let state = shared.try_borrow().ok()?;
            (state.shared_id == opener && !state.closed).then(|| state.webview.clone())
        })
    });
    let started = match (webview, shared_renderer::open_script(url)) {
        (Some(webview), Some(script)) => {
            let script = wide(&script);
            let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, _| {
                if status.is_err() { run_steps(with_coordinator(|c, now| c.open_failed(now))); }
                Ok(())
            }));
            unsafe { webview.ExecuteScript(PCWSTR(script.as_ptr()), &handler) }.is_ok()
        }
        _ => false,
    };
    if !started {
        run_steps(with_coordinator(|c, now| c.open_failed(now)));
    }
}

fn rearm_open_timer() {
    use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
    let next = COORDINATOR.with(|c| c.try_borrow().ok().and_then(|c| c.next_deadline()));
    unsafe {
        let old = OPEN_TIMER.with(|t| t.replace(0));
        if old != 0 { let _ = KillTimer(None, old); }
        if let Some(deadline) = next {
            let delay = deadline.saturating_sub(now_ms()).clamp(1, u32::MAX as u64) as u32;
            let id = SetTimer(None, 0, delay, Some(open_timer_proc));
            OPEN_TIMER.with(|t| t.set(id));
        }
    }
}

unsafe extern "system" fn open_timer_proc(_: HWND, _: u32, id: usize, _: u32) {
    use windows::Win32::UI::WindowsAndMessaging::KillTimer;
    unsafe { let _ = KillTimer(None, id); }
    OPEN_TIMER.with(|t| if t.get() == id { t.set(0); });
    run_steps(with_coordinator(|c, now| c.tick(now)));
}

/// The getter may pump. Only a controller still authorized by its creation lease may attach.
fn accept_browser_attachment(current: &dyn Fn() -> bool, query: impl FnOnce() -> Result<u32>, observe: &dyn Fn(u32) -> bool) -> Result<()> {
    if !current() { return Err(fail("Chrome owner changed")); }
    let pid = query()?;
    if !current() || !observe(pid) || !current() { return Err(fail("Chrome browser attachment is obsolete")); }
    Ok(())
}

#[cfg(test)]
mod browser_attachment_tests {
    use super::*;
    #[test]
    fn actual_browser_identity_is_reported_before_configuration_can_continue() {
        let seen = Cell::new(0);
        assert!(accept_browser_attachment(&|| true, || Ok(732), &|pid| { seen.set(pid); true }).is_ok());
        assert_eq!(seen.get(), 732);
        assert!(accept_browser_attachment(&|| true, || Ok(733), &|_| false).is_err());
    }

    #[test]
    fn owner_revoked_during_the_getter_cannot_attach_to_the_replacement() {
        let current = Cell::new(true);
        let reported = Cell::new(false);
        assert!(accept_browser_attachment(&|| current.get(), || { current.set(false); Ok(732) }, &|_| {
            reported.set(true); true
        }).is_err());
        assert!(!reported.get());
    }

    #[test]
    fn failed_getter_or_obsolete_creation_cannot_authorize_configuration() {
        let reported = Cell::new(false);
        let observe = |_| { reported.set(true); true };
        assert!(accept_browser_attachment(&|| true, || Err(fail("PID unavailable")), &observe).is_err());
        assert!(accept_browser_attachment(&|| false, || panic!("obsolete controller must not be queried"), &observe).is_err());
        assert!(!reported.get());
    }
}

/// Confirms the controller really runs in the private chrome profile, so a runtime that ignored the
/// controller options can never put the chrome in the browsing profile.
fn verify_chrome_profile(webview: &ICoreWebView2) -> Result<()> {
    let webview13: ICoreWebView2_13 = webview.cast()?;
    let profile = unsafe { webview13.Profile()? };
    let mut name = PWSTR::null();
    let mut in_private = windows::core::BOOL::default();
    unsafe {
        profile.ProfileName(&mut name)?;
        profile.IsInPrivateModeEnabled(&mut in_private)?;
    }
    let name = CoTaskMemPWSTR::from(name).to_string();
    if name.eq_ignore_ascii_case(CHROME_PROFILE) && in_private.as_bool() {
        Ok(())
    } else {
        Err(fail("WebView2 did not use the private chrome profile"))
    }
}

fn configure_settings(webview: &ICoreWebView2) -> Result<()> {
    unsafe {
        let settings = webview.Settings()?;
        settings.SetIsWebMessageEnabled(true)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        settings.SetIsZoomControlEnabled(false)?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetAreDevToolsEnabled(cfg!(debug_assertions))?;
        let settings3: ICoreWebView2Settings3 = settings.cast()?;
        settings3.SetAreBrowserAcceleratorKeysEnabled(false)?;
        let settings4: ICoreWebView2Settings4 = settings.cast()?;
        settings4.SetIsPasswordAutosaveEnabled(false)?;
        let settings5: ICoreWebView2Settings5 = settings.cast()?;
        settings5.SetIsPinchZoomEnabled(false)?;
        let settings6: ICoreWebView2Settings6 = settings.cast()?;
        settings6.SetIsSwipeNavigationEnabled(false)?;
        settings6.SetIsGeneralAutofillEnabled(false)?;
    }
    Ok(())
}

/// Installs every event handler. Each handler holds only a `Weak` to the host state, so the
/// controller does not keep the host alive.
fn install_handlers(
    host: &ChromeHost,
    environment: &ICoreWebView2Environment,
    setup: &Setup,
    webview: &ICoreWebView2,
) -> Result<()> {
    let weak = Rc::downgrade(&host.state);
    let mut removers: Vec<Box<dyn FnOnce()>> = Vec::new();
    let mut token: i64 = 0;
    let view = setup.view;

    unsafe {
        // Passive interaction-only hooks. Callbacks hold only immutable log/identity context;
        // they do not call COM, borrow the host/App, change focus, or alter product handlers.
        if let Some(trace)=host.focus_trace.clone() {
            trace.record("interaction_focus_registration_started",None);
            let controller=host.state.borrow().controller.clone();
            let got=trace.clone();
            let result=controller.add_GotFocus(&FocusChangedEventHandler::create(Box::new(move |_,_|{
                got.record("interaction_controller_got_focus",None);Ok(())
            })),&mut token);
            trace.result("interaction_focus_got_registration",&result);
            if result.is_ok(){let c=controller.clone();let t=token;removers.push(Box::new(move ||{let _=c.remove_GotFocus(t);}));}
            let lost=trace.clone();
            let result=controller.add_LostFocus(&FocusChangedEventHandler::create(Box::new(move |_,_|{
                lost.record("interaction_controller_lost_focus",None);Ok(())
            })),&mut token);
            trace.result("interaction_focus_lost_registration",&result);
            if result.is_ok(){let c=controller.clone();let t=token;removers.push(Box::new(move ||{let _=c.remove_LostFocus(t);}));}
        }
        // Revoke document identity before any COM operation or queued callback can act.
        let navigation_host = host.clone();
        let navigation_weak = Rc::downgrade(&navigation_host.state);
        drop(navigation_host);
        let navigation_command = setup.on_command.clone();
        webview.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_sender, args| {
                if view.persistent().is_some() {
                    if let Some(shared) = navigation_weak.upgrade() {
                        let host = ChromeHost { state: shared, focus_trace: None };
                        if let Some(epoch) = host.navigation_started() {
                            navigation_command(Command::ChromeNavigating(epoch));
                        }
                    }
                }
                if let Some(args) = args {
                    let mut uri = PWSTR::null();
                    let allowed = args.Uri(&mut uri).is_ok()
                        && is_start_url(view, &CoTaskMemPWSTR::from(uri).to_string());
                    if !allowed {
                        args.SetCancel(true)?;
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        let w = webview.clone();
        removers.push(Box::new(move || {
            let _ = w.remove_NavigationStarting(token);
        }));

        // Subframes never navigate: each frame created gets a NavigationStarting that cancels.
        let webview4: ICoreWebView2_4 = webview.cast()?;
        webview4.add_FrameCreated(
            &FrameCreatedEventHandler::create(Box::new(move |_sender, args| {
                if let Some(args) = args {
                    let frame: ICoreWebView2Frame2 = args.Frame()?.cast()?;
                    let mut frame_token: i64 = 0;
                    frame.add_NavigationStarting(
                        &FrameNavigationStartingEventHandler::create(Box::new(
                            move |_frame, args| {
                                if let Some(args) = args {
                                    args.SetCancel(true)?;
                                }
                                Ok(())
                            },
                        )),
                        &mut frame_token,
                    )?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        let w = webview4.clone();
        removers.push(Box::new(move || {
            let _ = w.remove_FrameCreated(token);
        }));

        // Popups are swallowed, except the one `window.open` this host itself started for a waiting
        // chrome view (`shared_renderer.rs`): exactly that view's start url, from the chosen opener.
        #[cfg(test)] let window_probe=crate::extension_window_probe::Observer::prepare("privileged-chrome-host",webview);
        #[cfg(test)] let request_probe=window_probe.clone();
        let opener_weak = weak.clone();
        webview.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_sender, args| {
                if let Some(args) = args {
                    #[cfg(test)] let request_id=request_probe.enter(_sender.as_ref(),&args);
                    let mut uri = PWSTR::null();
                    let requested = args.Uri(&mut uri).ok().map(|()| CoTaskMemPWSTR::from(uri).to_string());
                    let opener = opener_weak.upgrade().and_then(|s| s.try_borrow().ok().filter(|s| !s.closed).map(|s| s.shared_id));
                    let claimed = match (opener, requested) {
                        (Some(opener), Some(uri)) => COORDINATOR.with(|c| c.try_borrow_mut().ok().and_then(|mut c| c.accept(opener, &uri))),
                        _ => None,
                    };
                    #[allow(unused_mut)]
                    let mut decision = "blocked-existing-policy";
                    if let Some(pending) = claimed {
                        decision = "shared-renderer-open";
                        let webview = pending.state.upgrade().and_then(|s| s.try_borrow().ok().filter(|s| !s.closed).map(|s| s.webview.clone()));
                        match webview {
                            Some(webview) if args.SetNewWindow(&webview).is_ok() => {}
                            // The view could not be handed over: load it on its own after all.
                            _ => { let _ = navigate_pending(&pending); }
                        }
                        // The next waiting view may go now.
                        run_steps(with_coordinator(|c, now| c.tick(now)));
                    }
                    args.SetHandled(true)?;
                    #[cfg(test)] request_probe.finish(request_id,&args,decision,false);
                    let _ = decision;
                }
                Ok(())
            })),
            &mut token,
        )?;
        #[cfg(test)] window_probe.installed();
        let w = webview.clone();
        removers.push(Box::new(move || {
            let _ = w.remove_NewWindowRequested(token);
        }));

        // A loaded chrome page may now open the views waiting behind it (`shared_renderer.rs`).
        let loaded_weak = weak.clone();
        webview.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                let (Some(sender), Some(args)) = (sender, args) else { return Ok(()); };
                let mut success = windows::core::BOOL::default();
                if args.IsSuccess(&mut success).is_err() || !success.as_bool() { return Ok(()); }
                let mut source = PWSTR::null();
                if sender.Source(&mut source).is_err() { return Ok(()); }
                if !is_start_url(view, &CoTaskMemPWSTR::from(source).to_string()) { return Ok(()); }
                let id = loaded_weak.upgrade().and_then(|s| s.try_borrow().ok().filter(|s| !s.closed).map(|s| s.shared_id));
                if let Some(id) = id { run_steps(with_coordinator(|c, now| c.loaded(id, now))); }
                Ok(())
            })),
            &mut token,
        )?;
        let w = webview.clone();
        removers.push(Box::new(move || {
            let _ = w.remove_NavigationCompleted(token);
        }));

        // Downloads are cancelled.
        webview4.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(move |_sender, args| {
                if let Some(args) = args {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        let w = webview4.clone();
        removers.push(Box::new(move || {
            let _ = w.remove_DownloadStarting(token);
        }));

        // Every permission request is denied.
        webview.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(move |_sender, args| {
                if let Some(args) = args {
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        let w = webview.clone();
        removers.push(Box::new(move || {
            let _ = w.remove_PermissionRequested(token);
        }));

        let on_failed = setup.on_failed.clone();
        let failed_weak = weak.clone();
        webview.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_sender, args| {
                let kind = args.and_then(|args| {
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                    args.ProcessFailedKind(&mut kind).ok().map(|()| kind)
                });
                if process_failure_is_fatal(kind) {
                    let mut shared_id = None;
                    if let Some(shared) = failed_weak.upgrade() {
                        if let Ok(mut state) = shared.try_borrow_mut() {
                            if let Some(document) = &mut state.document { document.fail(); }
                            state.revealed = false;
                            shared_id = Some(state.shared_id);
                        }
                    }
                    // The renderer is shared: every chrome view of the environment hears this and falls
                    // back; none of them may be asked to open a replacement.
                    if let Some(id) = shared_id { run_steps(with_coordinator(|c, now| c.failed(id, now))); }
                    on_failed();
                }
                Ok(())
            })),
            &mut token,
        )?;
        let w = webview.clone();
        removers.push(Box::new(move || {
            let _ = w.remove_ProcessFailed(token);
        }));

        // The bridge: top-level page only, string payloads only, and a rate limit per host. Dropped
        // messages never reach the parser or the caller.
        let on_command = setup.on_command.clone();
        let weak_bridge = weak.clone();
        let bridge_focus_trace=host.focus_trace.clone();
        let interaction=setup.env.interaction.clone();
        let diagnostic_enabled=Cell::new(false);
        let rate_drop_logged=Cell::new(false);
        let diagnostic_drop_logged=Cell::new(false);
        let mut diagnostic_bucket=TokenBucket::new(32,32);
        let diagnostic_checkpoint_done=Cell::new(false);
        let mut bucket = TokenBucket::new(MESSAGE_BURST, MESSAGE_RATE_PER_SEC);
        let mut popup_gate = Throttle::new(POPUP_COMMAND_INTERVAL);
        webview.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |sender, args| {
                let (Some(sender), Some(args)) = (sender, args) else {
                    return Ok(());
                };
                // Both the sender's source and the message's own source must be this host's page.
                let mut sender_source = PWSTR::null();
                if sender.Source(&mut sender_source).is_err() {
                    return Ok(());
                }
                let sender_uri = CoTaskMemPWSTR::from(sender_source).to_string();
                let mut message_source = PWSTR::null();
                if args.Source(&mut message_source).is_err() {
                    return Ok(());
                }
                let message_uri = CoTaskMemPWSTR::from(message_source).to_string();
                if !is_trusted_message(view, &sender_uri, &message_uri) {
                    return Ok(());
                }
                // Opt-in telemetry has a separate bounded NON-ACTION intake. It never spends
                // product action tokens. Unknown/malformed messages still take the original path.
                // OFF mode retains the original quota-before-string-read order unchanged.
                let diagnostic_raw=if interaction.is_some() && view==View::Toolbar {
                    let mut raw=PWSTR::null();
                    args.TryGetWebMessageAsString(&mut raw).ok().map(|()|CoTaskMemPWSTR::from(raw).to_string())
                }else{None};
                let product_allowed=if let Some(raw)=diagnostic_raw.as_ref() {
                    match interaction_admission(view,interaction.is_some(),raw,&mut diagnostic_bucket,&mut bucket,Instant::now()) {
                        InteractionAdmission::Diagnostic{event,count}=>{
                            if let Some(log)=&interaction {
                                let _=log.record_detail(event,"toolbar",0,0,u64::from(count));
                                if event=="interaction_dom_armed" && !diagnostic_checkpoint_done.replace(true){let _=log.diagnostic_checkpoint();}
                            }
                            return Ok(());
                        }
                        InteractionAdmission::DiagnosticDropped=>{
                            if !diagnostic_drop_logged.replace(true) && let Some(log)=&interaction {let _=log.record("interaction_diagnostic_rate_drop");}
                            return Ok(());
                        }
                        InteractionAdmission::Product(allowed)=>allowed,
                    }
                }else{bucket.take(Instant::now())};
                if !product_allowed {
                    if !rate_drop_logged.replace(true) && let Some(log)=&interaction {let _=log.record("interaction_bridge_rate_drop");}
                    return Ok(());
                }
                let raw=if let Some(raw)=diagnostic_raw {raw}else{
                    let mut raw = PWSTR::null();
                    if args.TryGetWebMessageAsString(&mut raw).is_err() {return Ok(());}
                    CoTaskMemPWSTR::from(raw).to_string()
                };
                let Ok(command) = parse_command(&raw) else {
                    if let Some(log)=&interaction {let _=log.record("interaction_bridge_parse_drop");}
                    return Ok(());
                };
                if !view_accepts_command(view, &command) { return Ok(()); }
                if matches!(command,Command::Interaction{..}) {
                    return Ok(()); // Unavailable without flag; never reaches action dispatch.
                }
                if let Some(log)=&interaction {
                    let action = if let Command::ChromeAction { command, .. } = &command { command.as_ref() } else { &command };
                    let event=match action {
                        Command::Submit(_)=>Some("interaction_bridge_submit"),
                        Command::SuggestPick{..}=>Some("interaction_bridge_suggestion_pick"),
                        Command::Focus(true)=>Some("interaction_bridge_focus_in"),
                        Command::Focus(false)=>Some("interaction_bridge_focus_out"),
                        _=>None,
                    };
                    if let Some(event)=event {let _=log.record(event);}
                }
                if view.persistent().is_some() {
                    let Some(shared) = weak_bridge.upgrade() else { return Ok(()); };
                    let host = ChromeHost { state: shared, focus_trace: bridge_focus_trace.clone() };
                    match &command {
                        Command::ChromeReady { view: chrome_view, document } => {
                            host.verify_document(*chrome_view, document.clone(), on_command.clone());
                            return Ok(());
                        }
                        Command::ChromeApplied(id) => {
                            let accepted = host.state.try_borrow_mut().ok().is_some_and(|mut s| !s.closed && (s.is_current)() && s.document.as_mut().is_some_and(|d| d.acknowledge(id)));
                            if !accepted { return Ok(()); }
                        }
                        Command::ChromeFailed(id) => {
                            let callback = host.state.try_borrow_mut().ok().and_then(|mut s| {
                                if s.closed || !(s.is_current)() || !s.document.as_ref().is_some_and(|d| d.accepts_failure(id)) { return None; }
                                s.document.as_mut()?.fail(); Some(s.on_failed.clone())
                            });
                            if let Some(callback) = callback { callback(); }
                            return Ok(());
                        }
                        Command::ChromeAction { document, command, .. } => {
                            if !host.applied() || !host.document_current(document) { return Ok(()); }
                            if is_popup_command(command) && !popup_gate.allow(Instant::now()) { return Ok(()); }
                        }
                        _ => return Ok(()),
                    }
                }
                if matches!(command, Command::Ready) {
                    // The setting goes out before the first content, so a list never renders unmasked.
                    if let Some(shared) = weak_bridge.upgrade() {
                        ChromeHost { state: shared, focus_trace: None }.post_spoiler_config(&spoiler_config_json(crate::spoiler::current()));
                    }
                    reveal(&weak_bridge);
                    if interaction.is_some() && view==View::Toolbar && !diagnostic_enabled.replace(true)
                        && let Some(state)=weak_bridge.upgrade()
                    {
                        let host=ChromeHost{state,focus_trace:bridge_focus_trace.clone()};
                        let event=if host.post_json(r#"{"v":1,"t":"diagnosticInteraction","enabled":true}"#).is_ok(){"interaction_observer_enable_sent"}else{"interaction_observer_enable_failed"};
                        if let Some(log)=&interaction {let _=log.record(event);}
                    }
                } else if is_popup_command(&command) && !popup_gate.allow(Instant::now()) {
                    return Ok(());
                }
                on_command(command);
                Ok(())
            })),
            &mut token,
        )?;
        let w = webview.clone();
        removers.push(Box::new(move || {
            let _ = w.remove_WebMessageReceived(token);
        }));

        // Keys the page does not consume reach the caller, which may claim them as browser
        // shortcuts. Browser accelerator keys are disabled in settings, so nothing else runs here.
        if let Some(on_accelerator) = setup.on_accelerator.clone() {
            let controller = host.state.borrow().controller.clone();
            let interaction_accel=setup.env.interaction.clone();
            controller.add_AcceleratorKeyPressed(
                &AcceleratorKeyPressedEventHandler::create(Box::new(move |_sender, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    if let Some(accel) = read_accel(&args) {
                        if accel.vk==13 && let Some(log)=&interaction_accel {
                            let flags=u64::from(accel.key_down)|(u64::from(accel.ctrl)<<1)|(u64::from(accel.shift)<<2)|(u64::from(accel.alt)<<3);
                            let _=log.record_detail("interaction_native_enter",view.diagnostic_name(),0,0,flags);
                        }
                        let handled=on_accelerator(accel); // Original handler called exactly once.
                        if accel.vk==13 && let Some(log)=&interaction_accel {
                            let _=log.record_detail("interaction_native_enter_handled",view.diagnostic_name(),0,0,u64::from(handled));
                        }
                        if handled{args.SetHandled(true)?;}
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let c = controller.clone();
            removers.push(Box::new(move || {
                let _ = c.remove_AcceleratorKeyPressed(token);
            }));
        }

        // Every `bowser-ui` request is answered here: embedded asset or 404. The filter below keeps
        // real network requests out of this handler, so a page load never wakes it.
        let env = environment.clone();
        webview.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_sender, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                // An unreadable URI yields an empty string, which matches no asset (fails closed).
                let uri = args
                    .Request()
                    .ok()
                    .and_then(|request| {
                        let mut uri = PWSTR::null();
                        request.Uri(&mut uri).ok()?;
                        Some(CoTaskMemPWSTR::from(uri).to_string())
                    })
                    .unwrap_or_default();
                let asset = request_path(&uri).and_then(|path| assets::lookup(&path));
                respond(&env, &args, asset, assets::RESPONSE_HEADERS)
            })),
            &mut token,
        )?;
        let w = webview.clone();
        removers.push(Box::new(move || {
            let _ = w.remove_WebResourceRequested(token);
        }));
        let filter = wide(UI_REQUEST_FILTER);
        webview.AddWebResourceRequestedFilter(
            PCWSTR(filter.as_ptr()),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        )?;
    }

    host.state.try_borrow_mut().map_err(|_| fail("Chrome host is busy"))?.removers.append(&mut removers);
    Ok(())
}

/// Answers one request with the asset, or a 404 with an empty body when there is no asset or the
/// asset response cannot be built.
fn respond(
    environment: &ICoreWebView2Environment,
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    asset: Option<Asset>,
    headers: &str,
) -> Result<()> {
    let found = asset.and_then(|asset| asset_response(environment, asset, headers).ok());
    let response = match found {
        Some(response) => response,
        None => {
            let headers = wide(RESPONSE_HEADERS);
            let reason = wide("Not Found");
            unsafe {
                environment.CreateWebResourceResponse(
                    None::<&IStream>,
                    404,
                    PCWSTR(reason.as_ptr()),
                    PCWSTR(headers.as_ptr()),
                )?
            }
        }
    };
    unsafe { args.SetResponse(&response) }
}

fn asset_response(
    environment: &ICoreWebView2Environment,
    asset: Asset,
    response_headers: &str,
) -> Result<ICoreWebView2WebResourceResponse> {
    // SHCreateMemStream copies the bytes, so the embedded slice is not referenced afterwards.
    let stream = unsafe { SHCreateMemStream(Some(asset.bytes)) }
        .ok_or_else(|| fail("Could not create the asset stream"))?;
    let headers = wide(&format!("Content-Type: {}\r\n{response_headers}", asset.mime));
    let reason = wide("OK");
    unsafe {
        environment.CreateWebResourceResponse(
            Some(&stream),
            200,
            PCWSTR(reason.as_ptr()),
            PCWSTR(headers.as_ptr()),
        )
    }
}

/// The page said `ready`: move the controller from its loading spot to the caller's bounds, and
/// show it there if the caller wants it visible (otherwise hide it before it moves).
fn reveal(weak: &Weak<RefCell<State>>) {
    let Some(shared) = weak.upgrade() else {
        return;
    };
    let (wanted_bounds, wanted_visible,focus_trace) = {
        let Ok(mut state) = shared.try_borrow_mut() else { return; };
        if state.closed || state.revealed || !(state.is_current)() { return; }
        state.revealed = true;
        state._env.detail("chrome_host_ready", state.view, state.diagnostic_id);
        state._env.snapshot_renderers();
        (state.wanted_bounds, state.wanted_visible,state.focus_trace.clone())
    };
    let host = ChromeHost { state: shared,focus_trace };
    if wanted_visible {
        let bounds_ok = host.set_bounds(wanted_bounds).is_ok();
        let visible_ok = host.set_visible(true).is_ok();
        // Initial hosts already have IsVisible=true at one-pixel loading bounds; reveal moves
        // them without another visibility COM call. Record that successful transition too.
        if bounds_ok && visible_ok {
            let state = host.state.borrow();
            state._env.detail("chrome_host_shown", state.view, state.diagnostic_id);
        }
    } else {
        let _ = host.set_visible(false);
        let _ = host.set_bounds(wanted_bounds);
    }
}

/// Exact match against the start URL of `view`. Nothing else may load in that chrome webview.
fn is_start_url(view: View, uri: &str) -> bool {
    uri == view.start_url()
}

/// Whether a web message came from this host's own page: the sender's source and the message's
/// source must both be exactly its start URL.
fn is_trusted_message(view: View, sender_uri: &str, message_uri: &str) -> bool {
    is_start_url(view, sender_uri) && is_start_url(view, message_uri)
}

/// The URL check establishes origin; this check limits each page to its own command family.
#[derive(Debug,PartialEq,Eq)]
enum InteractionAdmission {
    Diagnostic {event: &'static str,count: u32},
    DiagnosticDropped,
    Product(bool),
}
/// Caller has already applied the unchanged top-frame/source checks. Valid diagnostic-only
/// traffic is bounded separately and can neither spend product tokens nor admit an action.
fn interaction_admission(view: View,enabled: bool,raw: &str,diagnostic: &mut TokenBucket,product: &mut TokenBucket,now: Instant)->InteractionAdmission {
    if enabled && view==View::Toolbar && raw.len()<=128
        && let Ok(Command::Interaction{event,count})=parse_command(raw)
    {
        return if diagnostic.take(now){InteractionAdmission::Diagnostic{event,count}}else{InteractionAdmission::DiagnosticDropped};
    }
    InteractionAdmission::Product(product.take(now))
}

pub(crate) fn view_accepts_command(view: View, command: &Command) -> bool {
    match command {
        Command::ChromeAction { view: requested, command, .. } => return view.persistent() == Some(*requested) && view_accepts_command(view, command),
        Command::ChromeReady { view: requested, .. } => return view.persistent() == Some(*requested),
        Command::ChromeApplied(id) | Command::ChromeFailed(id) => return view.persistent() == Some(id.view),
        Command::ChromeNavigating(_) => return false,
        Command::Ready => return view.persistent().is_none(),
        // Every view whose page installs `data-tip` tooltips (ui/src/tooltip.ts) may ask for one;
        // its owner maps the rectangle from that view's own window (`window::html_view_tip`).
        Command::Tip { .. } | Command::TipOff => return view.shows_tooltips(),
        _ => {}
    }
    match view {
        View::Toolbar => matches!(command, Command::Interaction{..} | Command::Tool { bar: ToolBar::Address, .. } | Command::DownloadsToggle { .. } | Command::ExtensionsButton { .. } | Command::Nav(_) | Command::Edit { .. } | Command::Submit(_) | Command::Escape | Command::Focus(_) | Command::Open(_) | Command::BeginDrag | Command::Caption(_) | Command::SuggestPick { .. } | Command::SuggestPreview { .. } | Command::SuggestEnd | Command::Panel { kind: PanelType::Address, .. }),
        // `Group { .. }`: toggle, menu, and move (a whole group dragged by its handle).
        View::Tabs => matches!(command, Command::Tool { bar: ToolBar::Tabs, .. } | Command::Tab { .. } | Command::TabMove { .. } | Command::TabSelection { .. } | Command::ClosedTabs | Command::Group { .. } | Command::Side(_) | Command::BeginDrag | Command::Caption(_) | Command::Hover(_))
            // --- split view ---
            || matches!(command, Command::Split(SplitCommand::DragOver { .. } | SplitCommand::Drop { .. } | SplitCommand::DragEnd { .. }))
            // --- end split view ---
            || matches!(command, Command::TabDrag(_)) // --- tab ghost ---
            || matches!(command, Command::TabStack { .. } | Command::RailWheel { .. }), // --- tab stacks (T10): the sidebar's workspace header too ---
        View::Rail => matches!(command, Command::Rail { .. } | Command::RailMove { .. } | Command::RailWheel { .. }),
        View::Panel => matches!(command, Command::Panel { kind: PanelType::Panel | PanelType::History | PanelType::Bookmarks | PanelType::Customize, .. } | Command::ComposerOpen { .. }),
        View::Popup => matches!(command, Command::PopupSize { .. } | Command::PopupPick { .. } | Command::PopupDismiss { .. } | Command::PopupAct { .. } | Command::PopupCompose { .. } | Command::DownloadsAct { .. }),
        View::Dialog => matches!(command, Command::Panel { kind: PanelType::Panel, .. }),
        View::DialogNotes => matches!(command, Command::Panel { kind: PanelType::Panel | PanelType::Notes, .. }),
        View::DialogPrivacy => matches!(command, Command::Panel { kind: PanelType::Panel | PanelType::Privacy, .. }),
        View::DialogRename => matches!(command, Command::Panel { kind: PanelType::Panel | PanelType::Rename, .. }),
        View::DialogAddress => matches!(command, Command::Panel { kind: PanelType::Panel | PanelType::Address, .. }),
        View::BookmarkBar => matches!(command, Command::Panel { kind: PanelType::Address, .. }),
        View::DialogSessions => matches!(command, Command::Panel { kind: PanelType::Panel | PanelType::Sessions, .. }),
        View::DialogFeeds => matches!(command, Command::Panel { kind: PanelType::Panel | PanelType::Feeds, .. }),
        View::DialogToolbar => matches!(command, Command::Panel { kind: PanelType::Panel | PanelType::Toolbar, .. }),
        View::Hover => matches!(command, Command::PopupSize { .. } | Command::HoverAct { .. } | Command::SuggestPick { .. }),
        // --- split view ---
        View::Split => matches!(command, Command::Split(SplitCommand::Pick { .. } | SplitCommand::Reopen { .. } | SplitCommand::Go(_) | SplitCommand::Close | SplitCommand::CutOut | SplitCommand::Focus | SplitCommand::ClosePrivate))
            // --- start page --- the start page's own family (`spage`), nothing else of the panel family
            || matches!(command, Command::Panel { kind: PanelType::StartPage, .. }),
        // --- end split view ---
        // No `panel` family (dismiss): the page is a tab, closed like one.
        // The Privacy dashboard is a section of the page, so its `priv` family reaches this host too.
        View::Settings => matches!(command, Command::Panel { kind: PanelType::Settings | PanelType::Privacy, .. }),
        // Likewise a tab: only its own family, never the rail panel's `hist` or `panel`.
        View::HistoryPage => matches!(command, Command::Panel { kind: PanelType::HistoryPage, .. }),
        View::DownloadsPage => matches!(command, Command::Panel { kind: PanelType::DownloadsPage, .. }),
    }
}

#[cfg(test)]
mod restoration_admission_tests {
    use super::*;
    #[test]
    fn chrome_restoration_envelopes_keep_source_view_and_normal_host_boundaries() {
        for (view, name) in [(View::Toolbar, "toolbar"), (View::Tabs, "tabs"), (View::Rail, "rail")] {
            let ready = parse_command(&format!(r#"{{"v":1,"t":"chromeReady","view":"{name}","doc":"0123456789abcdef0123456789abcdef"}}"#)).unwrap();
            assert!(view_accepts_command(view, &ready));
            assert!(!view_accepts_command(view, &Command::Ready));
            for other in [View::Settings, View::HistoryPage, View::DownloadsPage, View::Popup, View::Split] {
                assert!(!view_accepts_command(other, &ready));
                assert!(view_accepts_command(other, &Command::Ready));
            }
        }
        let submit = parse_command(r#"{"v":1,"t":"chromeAction","view":"toolbar","doc":"0123456789abcdef0123456789abcdef","text":"{\"v\":1,\"t\":\"submit\",\"text\":\"hello\"}"}"#).unwrap();
        assert!(view_accepts_command(View::Toolbar, &submit));
        assert!(!view_accepts_command(View::Tabs, &submit));
        assert!(!view_accepts_command(View::Rail, &submit));
        assert!(!view_accepts_command(View::Settings, &submit));
    }

    #[test]
    fn only_the_tab_strip_moves_a_whole_group() {
        // `Command::Group { .. }` in the Tabs arm covers toggle, menu and move (a dragged group handle).
        let moved = parse_command(r#"{"v":1,"t":"chromeAction","view":"tabs","doc":"0123456789abcdef0123456789abcdef","text":"{\"v\":1,\"t\":\"group\",\"a\":\"move\",\"key\":7,\"before\":0}"}"#).unwrap();
        assert!(view_accepts_command(View::Tabs, &moved));
        let bare = parse_command(r#"{"v":1,"t":"group","a":"move","key":7,"before":3}"#).unwrap();
        assert!(view_accepts_command(View::Tabs, &bare));
        for other in [View::Toolbar, View::Rail, View::Panel, View::Popup, View::Hover, View::Split, View::Settings] {
            assert!(!view_accepts_command(other, &bare), "{other:?}");
        }
    }

    #[test]
    fn tooltip_requests_reach_every_view_that_installs_tooltips_and_no_other() {
        let tip = parse_command(r#"{"v":1,"t":"tip","text":"Close","r":"1,2,3,4"}"#).unwrap();
        let off = parse_command(r#"{"v":1,"t":"tipoff"}"#).unwrap();
        for view in [View::Toolbar, View::Tabs, View::Rail, View::BookmarkBar, View::Panel, View::Dialog, View::DialogNotes,
            View::DialogPrivacy, View::DialogRename, View::DialogAddress, View::DialogSessions, View::DialogFeeds, View::DialogToolbar, View::Settings] {
            assert!(view_accepts_command(view, &tip) && view_accepts_command(view, &off), "{view:?} shows tooltips");
        }
        for view in [View::Popup, View::Hover, View::Split, View::HistoryPage, View::DownloadsPage] {
            assert!(!view_accepts_command(view, &tip) && !view_accepts_command(view, &off), "{view:?} has no tooltips");
        }
    }
}

/// The only requests the chrome WebView2 raises `WebResourceRequested` for: its own scheme. A bare
/// `*` would hand every network request the chrome makes to the handler as well.
const UI_REQUEST_FILTER: &str = "bowser-ui://*";

/// The path of a `bowser-ui://app/...` URI, or `None` for any other scheme or host.
fn request_path(uri: &str) -> Option<String> {
    let url = Url::parse(uri).ok()?;
    if url.scheme() != SCHEME || url.host_str() != Some("app") {
        return None;
    }
    Some(url.path().to_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn diagnostic_intake_cannot_spend_or_admit_product_actions() {
        let now=Instant::now();
        let raw=r#"{"v":1,"t":"interaction","e":"armed","n":0}"#;
        let mut diagnostic=TokenBucket::new(1,0);let mut product=TokenBucket::new(1,0);
        assert!(matches!(interaction_admission(View::Toolbar,true,raw,&mut diagnostic,&mut product,now),InteractionAdmission::Diagnostic{..}));
        assert_eq!(interaction_admission(View::Toolbar,true,raw,&mut diagnostic,&mut product,now),InteractionAdmission::DiagnosticDropped);
        assert!(product.take(now));assert!(!product.take(now));
        for raw in ["{",r#"{"v":1,"t":"interaction","e":"unknown","n":0}"#,r#"{"v":1,"t":"unknown"}"#,r#"{"v":1,"t":"interaction","e":"armed","n":0,"text":"url"}"#,r#"{"v":1,"t":"submit","text":"bowser://settings"}"#] {
            let mut diagnostic=TokenBucket::new(1,0);let mut product=TokenBucket::new(1,0);
            assert_eq!(interaction_admission(View::Toolbar,true,raw,&mut diagnostic,&mut product,now),InteractionAdmission::Product(true));
            assert_eq!(interaction_admission(View::Toolbar,true,raw,&mut diagnostic,&mut product,now),InteractionAdmission::Product(false));
            assert!(diagnostic.take(now));
        }
        let mut diagnostic=TokenBucket::new(1,0);let mut product=TokenBucket::new(1,0);
        assert_eq!(interaction_admission(View::Toolbar,false,raw,&mut diagnostic,&mut product,now),InteractionAdmission::Product(true));
        assert!(diagnostic.take(now));
        let mut diagnostic=TokenBucket::new(1,0);let mut product=TokenBucket::new(1,0);
        assert_eq!(interaction_admission(View::Settings,true,raw,&mut diagnostic,&mut product,now),InteractionAdmission::Product(true));
        assert!(diagnostic.take(now));
        let padded=format!("{raw}{}"," ".repeat(129));
        let mut diagnostic=TokenBucket::new(1,0);let mut product=TokenBucket::new(1,0);
        assert_eq!(interaction_admission(View::Toolbar,true,&padded,&mut diagnostic,&mut product,now),InteractionAdmission::Product(true));
        assert!(diagnostic.take(now));
    }
    #[test]
    fn interaction_telemetry_is_toolbar_only() {
        let command=Command::Interaction{event:"interaction_dom_armed",count:0};
        assert!(view_accepts_command(View::Toolbar,&command));
        for view in [View::Tabs,View::Rail,View::Panel,View::Popup,View::Dialog,View::Settings,View::HistoryPage,View::DownloadsPage,View::Split] {
            assert!(!view_accepts_command(view,&command));
        }
    }
    #[test]
    fn diagnostic_sources_are_exact_fixed_chrome_views() {
        assert_eq!(super::diagnostic_frame_view(super::START_URL), Some("toolbar"));
        assert_eq!(super::diagnostic_frame_view(super::TABS_START_URL), Some("tabs"));
        assert_eq!(super::diagnostic_frame_view("https://example.test/private?secret=1"), None);
        assert_eq!(super::diagnostic_frame_view(&format!("{}&private=1", super::START_URL)), None);
    }
    use super::*;

    impl ChromeHost {
        /// Rust-only ignored diagnostics. Never a host object, message command or production API.
        pub(crate) fn probe_native_webview(&self) -> ICoreWebView2 { self.state.borrow().webview.clone() }
    }

    #[test]
    fn spoiler_feed_message_is_exact_bounded_and_safe() {
        assert_eq!(
            spoiler_feed_message(r#"{"terms":["a"]}"#).as_deref(),
            Some(r#"{"v":1,"t":"spoilerFeed","lexicon":{"terms":["a"]}}"#)
        );
        assert!(spoiler_feed_message("[1]").is_none());
        assert!(spoiler_feed_message("{\"a\":\"x\ty\"}").is_none(), "a raw control character");
        assert!(spoiler_feed_message("{\"a\":\"x\u{2028}y\"}").is_none(), "a raw line separator");
        let big = format!("{{\"a\":\"{}\"}}", "x".repeat(256 * 1024));
        assert!(spoiler_feed_message(&big).is_none());
    }

    #[test]
    fn spoiler_config_message_is_exact() {
        use crate::spoiler::{Mode, SpoilerSettings};
        let on = SpoilerSettings { enabled: true, mode: Mode::Balanced, ..SpoilerSettings::default() };
        assert_eq!(spoiler_config_json(on), r#"{"v":1,"t":"spoiler","on":true,"mode":"balanced"}"#);
        let off = SpoilerSettings { enabled: false, mode: Mode::Strict, ..SpoilerSettings::default() };
        assert_eq!(spoiler_config_json(off), r#"{"v":1,"t":"spoiler","on":false,"mode":"strict"}"#);
    }

    #[test]
    fn three_consecutive_com_failures_trip_and_success_resets() {
        let mut failures = FailureCounter::default();
        assert!(!failures.record(false));
        assert!(!failures.record(false));
        assert!(!failures.record(true));
        assert!(!failures.record(false));
        assert!(!failures.record(false));
        assert!(failures.record(false));
        assert!(!failures.record(false));
    }

    #[test]
    fn loading_bounds_are_one_visible_pixel_and_never_match_real_bounds() {
        assert_eq!((LOADING_BOUNDS.right - LOADING_BOUNDS.left, LOADING_BOUNDS.bottom - LOADING_BOUNDS.top), (1, 1));
        assert!(!same_rect(LOADING_BOUNDS, RECT { left: 0, top: 0, right: 800, bottom: 40 }));
        assert!(same_rect(LOADING_BOUNDS, LOADING_BOUNDS));
    }

    /// L-1: maximise, minimise, restore. The toolbar host is hidden while the window is iconic and
    /// its window moves with the client origin; on restore the layout gives the same bounds as
    /// before, and they must be applied again, not skipped as unchanged. At every DPI.
    #[test]
    fn a_host_hidden_and_shown_again_reapplies_unchanged_bounds() {
        for dpi in [96, 120, 144, 168, 192] {
            let m = crate::chrome::layout::Metrics::new(dpi);
            let layout = crate::chrome::layout::compute(m.px(1920), m.px(1040), dpi, 3, true);
            let bounds = crate::chrome_host::toolbar_bounds(&layout).expect("a maximised window has a toolbar");
            assert!(!needs_set_bounds(bounds, bounds), "dpi {dpi}: a visible host skips unchanged bounds");
            let hidden = applied_after_visibility(bounds, false);
            assert!(needs_set_bounds(hidden, bounds), "dpi {dpi}: after a hide the same bounds are applied again");
            let shown = applied_after_visibility(hidden, true);
            assert!(needs_set_bounds(shown, bounds), "dpi {dpi}: showing again does not pretend to know where it is");
            assert!(!needs_set_bounds(applied_after_visibility(bounds, true), bounds), "dpi {dpi}");
        }
    }

    #[test]
    fn the_request_filter_is_the_ui_scheme_only() {
        assert_eq!(UI_REQUEST_FILTER, format!("{SCHEME}://*"));
        assert_ne!(UI_REQUEST_FILTER, "*");
        // Everything the filter lets through is something `request_path` understands.
        assert!(request_path("bowser-ui://app/index.html").is_some());
        assert!(request_path("https://example.com/").is_none());
    }

    #[test]
    fn start_url_must_match_exactly() {
        assert!(is_start_url(View::Toolbar, START_URL));
        assert!(is_start_url(View::Tabs, TABS_START_URL));
        assert!(is_start_url(View::Toolbar, "bowser-ui://app/index.html?view=toolbar"));
        assert!(is_start_url(View::Tabs, "bowser-ui://app/index.html?view=tabs"));
        for uri in [
            "",
            " bowser-ui://app/index.html?view=toolbar",
            "bowser-ui://app/index.html",
            "bowser-ui://app/index.html?view=toolbar&x=1",
            "bowser-ui://app/index.html?view=toolbar#top",
            "bowser-ui://app/index.html?view=toolbar/",
            "bowser-ui://app/?view=toolbar",
            "bowser-ui://app/app.js?view=toolbar",
            "BOWSER-UI://app/index.html?view=toolbar",
            "bowser-ui://APP/index.html?view=toolbar",
            "bowser-ui://app/index.html?view=tabs",
            "https://example.com/",
        ] {
            assert!(
                !is_start_url(View::Toolbar, uri),
                "{uri:?} should not be the toolbar start URL"
            );
        }
        for uri in [
            "",
            "bowser-ui://app/index.html",
            "bowser-ui://app/index.html?view=tabs&x=1",
            "bowser-ui://app/index.html?view=Tabs",
            "bowser-ui://app/index.html?view=toolbar",
            "bowser-ui://app/?view=tabs",
            "https://example.com/",
        ] {
            assert!(
                !is_start_url(View::Tabs, uri),
                "{uri:?} should not be the tabs start URL"
            );
        }
    }

    #[test]
    fn web_messages_need_both_sources_to_be_the_host_page() {
        assert!(is_trusted_message(View::Toolbar, START_URL, START_URL));
        assert!(is_trusted_message(View::Tabs, TABS_START_URL, TABS_START_URL));
        for (view, sender, message) in [
            (View::Toolbar, START_URL, "https://example.com/"),
            (View::Toolbar, "https://example.com/", START_URL),
            (View::Toolbar, TABS_START_URL, START_URL),
            (View::Tabs, TABS_START_URL, START_URL),
            (View::Toolbar, "", ""),
        ] {
            assert!(!is_trusted_message(view, sender, message), "{view:?} {sender:?} {message:?}");
        }
    }

    #[test]
    fn chrome_profile_name_is_a_valid_webview2_profile_name() {
        assert!(valid_profile_name(CHROME_PROFILE));
        assert_eq!(CHROME_PROFILE, "BowserChrome");
        for name in ["a", "Default_2", "x-y", &"a".repeat(64)] {
            assert!(valid_profile_name(name), "{name:?}");
        }
        for name in [
            "",
            &"a".repeat(65),
            "Bowser Chrome",
            "Bowser.Chrome",
            "..",
            "a/b",
            "a\\b",
            "Bowsér",
            "name\0",
        ] {
            assert!(!valid_profile_name(name), "{name:?}");
        }
    }

    #[test]
    fn only_restartable_shared_process_failures_keep_the_chrome() {
        for kind in [
            COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_SANDBOX_HELPER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_PLUGIN_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_BROKER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_UNKNOWN_PROCESS_EXITED,
        ] {
            assert!(!process_failure_is_fatal(Some(kind)), "{kind:?}");
        }
        for kind in [
            Some(COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED),
            Some(COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED),
            Some(COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE),
            Some(COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED),
            Some(COREWEBVIEW2_PROCESS_FAILED_KIND(99)),
            None,
        ] {
            assert!(process_failure_is_fatal(kind), "{kind:?}");
        }
    }

    #[test]
    fn each_view_has_its_own_start_url() {
        assert_eq!(View::Toolbar.start_url(), "bowser-ui://app/index.html?view=toolbar");
        assert_eq!(View::Tabs.start_url(), "bowser-ui://app/index.html?view=tabs");
        assert_eq!(View::Rail.start_url(), "bowser-ui://app/index.html?view=rail");
        assert_eq!(View::Panel.start_url(), "bowser-ui://app/index.html?view=panel");
        assert_eq!(View::Popup.start_url(), "bowser-ui://app/index.html?view=popup");
        assert_eq!(View::Dialog.start_url(), "bowser-ui://app/index.html?view=dialog");
        assert_eq!(View::DialogNotes.start_url(), "bowser-ui://app/index.html?view=dialog&p=notes");
        assert_eq!(View::Settings.start_url(), "bowser-ui://app/index.html?view=settings");
        assert_eq!(View::DialogPrivacy.start_url(), "bowser-ui://app/index.html?view=dialog&p=privacy");
        assert_eq!(View::DialogRename.start_url(), "bowser-ui://app/index.html?view=dialog&p=rename");
        assert_eq!(View::Hover.start_url(), "bowser-ui://app/index.html?view=hover");
        let views = [View::Toolbar, View::Tabs, View::Rail, View::Panel, View::Popup, View::Dialog, View::DialogNotes, View::Settings, View::DialogPrivacy, View::DialogRename, View::Hover, View::HistoryPage, View::DownloadsPage];
        for view in views {
            assert!(is_start_url(view, view.start_url()), "{view:?}");
            for other in views.iter().filter(|other| **other != view) {
                assert!(!is_start_url(view, other.start_url()), "{view:?} accepted {other:?}");
            }
        }
    }

    #[test]
    fn the_settings_page_is_trusted_only_from_its_exact_url_and_only_for_settings_commands() {
        let url = View::Settings.start_url();
        assert!(is_trusted_message(View::Settings, url, url));
        for other in [
            "bowser-ui://app/index.html?view=settings#privacy",
            "bowser-ui://app/index.html?view=settings&p=x",
            "bowser-ui://app/index.html?view=dialog&p=settings",
            "bowser-ui://APP/index.html?view=settings",
            "bowser-ui://app/index.html?view=Settings",
            "https://evil.example/index.html?view=settings",
            "bowser://settings",
            START_URL,
            "",
        ] {
            assert!(!is_start_url(View::Settings, other), "{other}");
            assert!(!is_trusted_message(View::Settings, other, url), "sender {other}");
            assert!(!is_trusted_message(View::Settings, url, other), "message {other}");
        }
        let save = parse_command(r#"{"v":1,"t":"set","a":"save","text":"x"}"#).unwrap();
        let section = parse_command(r#"{"v":1,"t":"set","a":"section","text":"privacy"}"#).unwrap();
        for command in [&save, &section] {
            assert!(view_accepts_command(View::Settings, command));
            for view in [View::Toolbar, View::Tabs, View::Rail, View::Panel, View::Popup, View::Dialog, View::DialogNotes, View::DialogPrivacy, View::DialogRename, View::Hover, View::Split] {
                assert!(!view_accepts_command(view, command), "{view:?}");
            }
        }
        for foreign in [
            r#"{"v":1,"t":"panel","a":"dismiss"}"#,
            r#"{"v":1,"t":"hist","a":"open","id":1}"#,
            r#"{"v":1,"t":"notes","a":"add-note"}"#,
            r#"{"v":1,"t":"nav","a":"back"}"#,
            r#"{"v":1,"t":"open","a":"menu"}"#,
            r#"{"v":1,"t":"pick","tok":1,"id":2}"#,
        ] {
            let command = parse_command(foreign).unwrap();
            assert!(!view_accepts_command(View::Settings, &command), "{foreign}");
        }
        // The Privacy dashboard is a section of this page, so its own family is allowed here.
        let privacy = parse_command(r#"{"v":1,"t":"priv","a":"clear-stats"}"#).unwrap();
        assert!(view_accepts_command(View::Settings, &privacy));
        assert!(view_accepts_command(View::Settings, &Command::Ready));
    }

    // --- start page (docs/design/start-page.md) ---
    #[test]
    fn the_start_page_family_reaches_only_the_split_host_and_is_trusted_only_from_its_exact_url() {
        let url = View::Split.start_url();
        assert!(is_trusted_message(View::Split, url, url));
        // A frame inside the page (the webpage widget) posts from its own address: dropped.
        for foreign in ["https://widget.example/", "https://evil.example/index.html?view=split", "about:blank", "", "bowser-ui://app/index.html?view=split#x", "bowser-ui://app/index.html?view=settings"] {
            assert!(!is_trusted_message(View::Split, foreign, url), "sender {foreign}");
            assert!(!is_trusted_message(View::Split, url, foreign), "message {foreign}");
        }
        let commands = [
            r#"{"v":1,"t":"spage","a":"open","id":3}"#,
            r#"{"v":1,"t":"spage","a":"add","parent":1,"text":"A","url":"https://a.example/"}"#,
            r#"{"v":1,"t":"spage","a":"wurl","id":2,"url":"https://widget.example/"}"#,
            r#"{"v":1,"t":"spage","a":"refresh"}"#,
        ];
        for text in commands {
            let command = parse_command(text).unwrap_or_else(|e| panic!("{text}: {e:?}"));
            assert!(view_accepts_command(View::Split, &command), "{text}");
            for view in [View::Toolbar, View::Tabs, View::Rail, View::Panel, View::Popup, View::Dialog, View::DialogNotes, View::DialogPrivacy, View::DialogRename, View::Hover, View::Settings, View::HistoryPage, View::DownloadsPage] {
                assert!(!view_accepts_command(view, &command), "{view:?} accepted {text}");
            }
        }
        // The split host takes the start page's family and its own, not another page's.
        for foreign in [
            r#"{"v":1,"t":"hpage","a":"open","id":1}"#,
            r#"{"v":1,"t":"dpage","a":"refresh"}"#,
            r#"{"v":1,"t":"set","a":"reset"}"#,
            r#"{"v":1,"t":"panel","a":"dismiss"}"#,
            r#"{"v":1,"t":"hist","a":"open","id":1}"#,
            r#"{"v":1,"t":"notes","a":"add-note"}"#,
            r#"{"v":1,"t":"nav","a":"back"}"#,
        ] {
            let command = parse_command(foreign).unwrap();
            assert!(!view_accepts_command(View::Split, &command), "{foreign}");
        }
        assert!(view_accepts_command(View::Split, &parse_command(r#"{"v":1,"t":"split","a":"close"}"#).unwrap()));
        // Strictness of the family's grammar: a fifth field, a bad type or a number where text goes.
        for bad in [
            r#"{"v":1,"t":"spage"}"#,
            r#"{"v":1,"t":"spage","a":"Open","id":1}"#,
            r#"{"v":1,"t":"spage","a":"open","id":-1}"#,
            r#"{"v":1,"t":"spage","a":"add","parent":1,"text":5,"url":"https://a.example/"}"#,
            r#"{"v":1,"t":"spage","a":"open","id":1,"extra":1}"#,
            r#"{"v":2,"t":"spage","a":"refresh"}"#,
        ] {
            assert!(parse_command(bad).is_err(), "{bad}");
        }
    }

    // --- history page (docs/design/history-page.md) ---
    #[test]
    fn the_history_page_is_trusted_only_from_its_exact_url_and_only_for_its_own_commands() {
        let url = View::HistoryPage.start_url();
        assert_eq!(url, "bowser-ui://app/index.html?view=history");
        assert!(is_trusted_message(View::HistoryPage, url, url));
        for other in [
            "bowser-ui://app/index.html?view=history#today",
            "bowser-ui://app/index.html?view=history&q=x",
            "bowser-ui://app/index.html?view=History",
            "bowser-ui://APP/index.html?view=history",
            "bowser-ui://app/index.html?view=panel",
            "https://evil.example/index.html?view=history",
            "bowser://history",
            View::Settings.start_url(),
            View::Panel.start_url(),
            START_URL,
            "",
        ] {
            assert!(!is_start_url(View::HistoryPage, other), "{other}");
            assert!(!is_trusted_message(View::HistoryPage, other, url), "sender {other}");
            assert!(!is_trusted_message(View::HistoryPage, url, other), "message {other}");
        }
        let all = [View::Toolbar, View::Tabs, View::Rail, View::Panel, View::Popup, View::Dialog, View::DialogNotes, View::Settings, View::DialogPrivacy, View::DialogRename, View::Hover, View::Split];
        for view in all {
            assert!(!is_start_url(view, url), "{view:?} accepted the history page URL");
        }
        let open = parse_command(r#"{"v":1,"t":"hpage","a":"open","id":7}"#).unwrap();
        let search = parse_command(r#"{"v":1,"t":"hpage","a":"search","text":"rust"}"#).unwrap();
        let remove = parse_command(r#"{"v":1,"t":"hpage","a":"remove","id":7}"#).unwrap();
        for command in [&open, &search, &remove] {
            assert!(view_accepts_command(View::HistoryPage, command));
            for view in all {
                assert!(!view_accepts_command(view, command), "{view:?}");
            }
        }
        for foreign in [
            r#"{"v":1,"t":"hist","a":"open","id":1}"#,
            r#"{"v":1,"t":"hist","a":"clear","n":2}"#,
            r#"{"v":1,"t":"panel","a":"dismiss"}"#,
            r#"{"v":1,"t":"set","a":"history","on":true}"#,
            r#"{"v":1,"t":"set","a":"privacy"}"#,
            r#"{"v":1,"t":"priv","a":"clear-stats"}"#,
            r#"{"v":1,"t":"bm","a":"open","id":1}"#,
            r#"{"v":1,"t":"nav","a":"back"}"#,
            r#"{"v":1,"t":"submit","text":"https://example.com/"}"#,
            r#"{"v":1,"t":"tab","a":"close","id":1}"#,
            r#"{"v":1,"t":"pick","tok":1,"id":2}"#,
        ] {
            let command = parse_command(foreign).unwrap();
            assert!(!view_accepts_command(View::HistoryPage, &command), "{foreign}");
        }
        assert!(view_accepts_command(View::HistoryPage, &Command::Ready));
    }

    #[test]
    fn history_page_commands_parse_strictly_and_share_the_bridge_rate_limit() {
        for bad in [
            r#"{"v":1,"t":"hpage"}"#,
            r#"{"v":1,"t":"hpage","a":"Open","id":1}"#,
            r#"{"v":1,"t":"hpage","a":"open","id":-1}"#,
            r#"{"v":1,"t":"hpage","a":"open","id":"1"}"#,
            r#"{"v":1,"t":"hpage","a":"open","id":1,"extra":1}"#,
            r#"{"v":1,"t":"hpage","a":"search","text":5}"#,
            r#"{"v":2,"t":"hpage","a":"refresh"}"#,
            r#"{"v":1,"t":"HPAGE","a":"refresh"}"#,
        ] {
            assert!(parse_command(bad).is_err(), "{bad}");
        }
        // One bucket per host: a page flooding its bridge is cut off after the burst.
        let mut bucket = TokenBucket::new(MESSAGE_BURST, MESSAGE_RATE_PER_SEC);
        let now = Instant::now();
        let passed = (0..MESSAGE_BURST * 2).filter(|_| bucket.take(now)).count();
        assert_eq!(passed, MESSAGE_BURST as usize);
    }
    // --- end history page ---

    // --- downloads (docs/design/downloads.md) ---
    #[test]
    fn the_downloads_page_is_trusted_only_from_its_exact_url_and_only_for_its_own_commands() {
        let url = View::DownloadsPage.start_url();
        assert_eq!(url, "bowser-ui://app/index.html?view=downloads");
        assert!(is_trusted_message(View::DownloadsPage, url, url));
        for other in [
            "bowser-ui://app/index.html?view=downloads#today",
            "bowser-ui://app/index.html?view=downloads&q=x",
            "bowser-ui://app/index.html?view=Downloads",
            "bowser-ui://APP/index.html?view=downloads",
            "bowser-ui://app/index.html?view=history",
            "https://evil.example/index.html?view=downloads",
            "bowser://downloads",
            View::HistoryPage.start_url(),
            View::Popup.start_url(),
            START_URL,
            "",
        ] {
            assert!(!is_start_url(View::DownloadsPage, other), "{other}");
            assert!(!is_trusted_message(View::DownloadsPage, other, url), "sender {other}");
            assert!(!is_trusted_message(View::DownloadsPage, url, other), "message {other}");
        }
        let all = [View::Toolbar, View::Tabs, View::Rail, View::Panel, View::Popup, View::Dialog, View::DialogNotes, View::Settings, View::DialogPrivacy, View::DialogRename, View::Hover, View::Split, View::HistoryPage];
        for view in all {
            assert!(!is_start_url(view, url), "{view:?} accepted the downloads page URL");
        }
        // The page speaks `dpage` and nothing else; no other host accepts `dpage`.
        for raw in [
            r#"{"v":1,"t":"dpage","a":"open","id":7}"#,
            r#"{"v":1,"t":"dpage","a":"search","text":"zip"}"#,
            r#"{"v":1,"t":"dpage","a":"clear"}"#,
        ] {
            let command = parse_command(raw).unwrap();
            assert!(view_accepts_command(View::DownloadsPage, &command), "{raw}");
            for view in all {
                assert!(!view_accepts_command(view, &command), "{view:?} {raw}");
            }
        }
        for foreign in [
            r#"{"v":1,"t":"hpage","a":"open","id":1}"#,
            r#"{"v":1,"t":"hist","a":"open","id":1}"#,
            r#"{"v":1,"t":"panel","a":"dismiss"}"#,
            r#"{"v":1,"t":"set","a":"downloadask","on":true}"#,
            r#"{"v":1,"t":"dlact","tok":1,"id":1,"n":0}"#,
            r#"{"v":1,"t":"dl","a":"toggle","text":"1,2,3,4"}"#,
            r#"{"v":1,"t":"submit","text":"https://example.com/"}"#,
            r#"{"v":1,"t":"pick","tok":1,"id":2}"#,
        ] {
            let command = parse_command(foreign).unwrap();
            assert!(!view_accepts_command(View::DownloadsPage, &command), "{foreign}");
        }
        assert!(view_accepts_command(View::DownloadsPage, &Command::Ready));
    }

    #[test]
    fn the_download_button_and_bubble_commands_reach_only_their_own_hosts() {
        let toggle = parse_command(r#"{"v":1,"t":"dl","a":"toggle","text":"640,3,28,28"}"#).unwrap();
        let act = parse_command(r#"{"v":1,"t":"dlact","tok":3,"id":9,"n":2}"#).unwrap();
        let others = [View::Tabs, View::Rail, View::Panel, View::Popup, View::Dialog, View::DialogNotes, View::Settings, View::DialogPrivacy, View::DialogRename, View::Hover, View::Split, View::HistoryPage, View::DownloadsPage];
        assert!(view_accepts_command(View::Toolbar, &toggle));
        assert!(!view_accepts_command(View::Toolbar, &act));
        assert!(view_accepts_command(View::Popup, &act));
        assert!(!view_accepts_command(View::Popup, &toggle));
        for view in others {
            assert!(!view_accepts_command(view, &toggle), "{view:?}");
            assert!(view == View::Popup || !view_accepts_command(view, &act), "{view:?}");
        }
        // The toggle shares the popup-command gate (one per 250 ms); the bubble's actions do not.
        let mut gate = Throttle::new(POPUP_COMMAND_INTERVAL);
        let now = Instant::now();
        assert!(is_popup_command(&toggle) && gate.allow(now));
        assert!(!gate.allow(now));
        assert!(!is_popup_command(&act));
    }
    // --- end downloads ---

    // --- omnibox suggest ---
    #[test]
    fn suggest_commands_come_only_from_the_toolbar_and_the_hover_layer() {
        let pick = parse_command(r#"{"v":1,"t":"suggestPick","seq":3,"i":1}"#).unwrap();
        let preview = parse_command(r#"{"v":1,"t":"suggestPreview","seq":3,"i":1}"#).unwrap();
        let end = parse_command(r#"{"v":1,"t":"suggestEnd"}"#).unwrap();
        for command in [&pick, &preview, &end] {
            assert!(view_accepts_command(View::Toolbar, command));
            for view in [View::Tabs, View::Rail, View::Panel, View::Popup, View::Dialog] {
                assert!(!view_accepts_command(view, command), "{view:?}");
            }
        }
        assert!(view_accepts_command(View::Hover, &pick));
        assert!(!view_accepts_command(View::Hover, &preview));
        assert!(!view_accepts_command(View::Hover, &end));
    }
    // --- end omnibox suggest ---

    #[test]
    fn new_views_reject_nearby_urls_and_foreign_command_families() {
        for view in [View::Panel, View::Popup, View::Dialog, View::DialogNotes, View::Settings, View::DialogPrivacy, View::DialogRename, View::HistoryPage, View::DownloadsPage] {
            let url = view.start_url();
            assert!(is_trusted_message(view, url, url));
            assert!(!is_start_url(view, &format!("{url}&x=1")));
            assert!(!is_start_url(view, &format!("{url}#top")));
            assert!(!is_trusted_message(view, START_URL, url));
            assert!(!is_trusted_message(view, url, START_URL));
        }
        // The vertical sidebar (the Tabs view) sends workspace, new tab and collapse; no other view may.
        for action in ["workspace", "newtab", "collapse"] {
            let side = parse_command(&format!(r#"{{"v":1,"t":"side","a":"{action}"}}"#)).unwrap();
            assert!(view_accepts_command(View::Tabs, &side), "{action}");
            for view in [View::Toolbar, View::Rail, View::Panel, View::Popup, View::Dialog] {
                assert!(!view_accepts_command(view, &side), "{view:?} {action}");
            }
        }
        let hover = parse_command(r#"{"v":1,"t":"side","a":"hover","on":true}"#).unwrap();
        assert!(view_accepts_command(View::Tabs, &hover));
        assert!(!is_popup_command(&hover));
        for view in [View::Toolbar, View::Rail, View::Panel, View::Popup, View::Dialog] {
            assert!(!view_accepts_command(view, &hover), "{view:?}");
        }
        let panel = parse_command(r#"{"v":1,"t":"hist","a":"open","id":1}"#).unwrap();
        let popup = parse_command(r#"{"v":1,"t":"pick","tok":1,"id":2}"#).unwrap();
        for view in [View::Toolbar, View::Tabs, View::Rail] {
            assert!(!view_accepts_command(view, &panel));
            assert!(!view_accepts_command(view, &popup));
        }
        assert!(view_accepts_command(View::Panel, &panel));
        assert!(!view_accepts_command(View::Dialog, &panel));
        let dialog = parse_command(r#"{"v":1,"t":"set","a":"open"}"#).unwrap();
        assert!(view_accepts_command(View::Settings, &dialog));
        assert!(!view_accepts_command(View::DialogNotes, &dialog));
        assert!(!view_accepts_command(View::Panel, &dialog));
        let notes = parse_command(r#"{"v":1,"t":"notes","a":"add-note"}"#).unwrap();
        assert!(view_accepts_command(View::DialogNotes, &notes));
        assert!(!view_accepts_command(View::DialogPrivacy, &notes));
        let privacy = parse_command(r#"{"v":1,"t":"priv","a":"clear-stats"}"#).unwrap();
        assert!(view_accepts_command(View::DialogPrivacy, &privacy));
        assert!(view_accepts_command(View::Settings, &privacy));
        assert!(!view_accepts_command(View::DialogNotes, &privacy));
        assert!(!view_accepts_command(View::Popup, &panel));
        assert!(view_accepts_command(View::Popup, &popup));
        assert!(!view_accepts_command(View::Panel, &popup));
        // Popup page actions (site info toggles) reach only the popup host; the rename dialog's
        // family reaches only the rename dialog.
        let act = parse_command(r#"{"v":1,"t":"act","tok":1,"id":2,"n":0}"#).unwrap();
        assert!(view_accepts_command(View::Popup, &act));
        for view in [View::Toolbar, View::Tabs, View::Rail, View::Panel, View::Dialog, View::DialogRename] {
            assert!(!view_accepts_command(view, &act), "{view:?}");
        }
        // The composer's submit reaches only the popup host; the Customize flyout alone may open one.
        let compose = parse_command(r#"{"v":1,"t":"compose","tok":1,"name":"Work"}"#).unwrap();
        assert!(view_accepts_command(View::Popup, &compose));
        let open_composer = parse_command(r#"{"v":1,"t":"composeopen","a":"app-add","r":"1,2,3,4"}"#).unwrap();
        assert!(view_accepts_command(View::Panel, &open_composer));
        for view in [View::Toolbar, View::Tabs, View::Rail, View::Dialog, View::DialogRename, View::Hover] {
            assert!(!view_accepts_command(view, &compose), "{view:?}");
            assert!(!view_accepts_command(view, &open_composer), "{view:?}");
        }
        assert!(!view_accepts_command(View::Panel, &compose));
        assert!(!view_accepts_command(View::Popup, &open_composer));
        let rename = parse_command(r#"{"v":1,"t":"ren","a":"save","text":"Work"}"#).unwrap();
        assert!(view_accepts_command(View::DialogRename, &rename));
        for view in [View::Popup, View::Panel, View::Dialog, View::DialogNotes, View::Settings, View::DialogPrivacy] {
            assert!(!view_accepts_command(view, &rename), "{view:?}");
        }
        let dismiss = parse_command(r#"{"v":1,"t":"panel","a":"dismiss"}"#).unwrap();
        assert!(view_accepts_command(View::DialogRename, &dismiss));
    }

    #[test]
    fn hover_commands_reach_only_their_views() {
        let tip = parse_command(r#"{"v":1,"t":"tip","text":"Back","r":"0,0,28,28"}"#).unwrap();
        let off = parse_command(r#"{"v":1,"t":"tipoff"}"#).unwrap();
        let hover = parse_command(r#"{"v":1,"t":"hover","k":"tab","id":1,"r":"0,0,9,9"}"#).unwrap();
        let act = parse_command(r#"{"v":1,"t":"hact","tok":1,"a":"next"}"#).unwrap();
        let size = parse_command(r#"{"v":1,"t":"size","tok":1,"w":10,"h":10}"#).unwrap();
        for view in [View::Toolbar, View::Tabs, View::Rail] {
            assert!(view_accepts_command(view, &tip), "{view:?}");
            assert!(view_accepts_command(view, &off), "{view:?}");
            assert!(!view_accepts_command(view, &act), "{view:?}");
        }
        assert!(view_accepts_command(View::Tabs, &hover));
        assert!(!view_accepts_command(View::Toolbar, &hover));
        assert!(!view_accepts_command(View::Rail, &hover));
        assert!(view_accepts_command(View::Hover, &act));
        assert!(view_accepts_command(View::Hover, &size));
        for command in [&tip, &off, &hover] {
            assert!(!view_accepts_command(View::Hover, command));
        }
        for view in [View::Panel, View::Popup, View::Dialog, View::DialogNotes] {
            assert!(!view_accepts_command(view, &act), "{view:?}");
            // Panels and dialogs show tooltips (their buttons have them); a popup does not.
            assert_eq!(view_accepts_command(view, &tip), view.shows_tooltips(), "{view:?}");
        }
        assert!(!view_accepts_command(View::Popup, &tip));
        assert!(is_trusted_message(View::Hover, HOVER_START_URL, HOVER_START_URL));
        assert!(!is_trusted_message(View::Hover, POPUP_START_URL, HOVER_START_URL));
        assert!(!is_start_url(View::Hover, "bowser-ui://app/index.html?view=hover&x=1"));
    }

    #[test]
    fn rail_start_url_matches_exactly_and_nothing_else() {
        assert!(is_start_url(View::Rail, RAIL_START_URL));
        for uri in [
            "bowser-ui://app/index.html?view=rail&x=1",
            "bowser-ui://app/index.html?view=Rail",
            "bowser-ui://app/index.html?view=rail ",
            "bowser-ui://app/index.html?view=rails",
            "bowser-ui://app/index.html?view=",
            "bowser-ui://app/index.html",
            "bowser-ui://app/?view=rail",
            "https://app/index.html?view=rail",
        ] {
            assert!(!is_start_url(View::Rail, uri), "{uri:?}");
        }
    }

    #[test]
    fn rail_messages_need_the_rail_page_as_both_sources() {
        assert!(is_trusted_message(View::Rail, RAIL_START_URL, RAIL_START_URL));
        assert!(!is_trusted_message(View::Rail, RAIL_START_URL, TABS_START_URL));
        assert!(!is_trusted_message(View::Rail, TABS_START_URL, RAIL_START_URL));
        assert!(!is_trusted_message(View::Toolbar, RAIL_START_URL, RAIL_START_URL));
    }

    #[test]
    fn request_path_reads_app_host_only() {
        assert_eq!(
            request_path("bowser-ui://app/index.html").as_deref(),
            Some("/index.html")
        );
        assert_eq!(request_path("bowser-ui://app/").as_deref(), Some("/"));
        assert_eq!(
            request_path("bowser-ui://app/app.css?v=3#x").as_deref(),
            Some("/app.css")
        );
        for uri in [
            "",
            "not a url",
            "bowser-ui:index.html",
            "bowser-ui://other/index.html",
            "bowser-ui://app.example/index.html",
            "https://app/index.html",
            "http://example.com/index.html",
            "https://example.com/",
            "file:///C:/Windows/win.ini",
            "about:blank",
            "data:text/html,hi",
        ] {
            assert_eq!(request_path(uri), None, "{uri:?}");
        }
    }

    #[test]
    fn encoded_traversal_is_not_an_asset() {
        let path = request_path("bowser-ui://app/..%2Fapp.js").expect("app host");
        assert!(assets::lookup(&path).is_none(), "{path:?}");
    }

    fn key(vk: u32, ctrl: bool, shift: bool, alt: bool) -> Accel {
        Accel {
            vk,
            ctrl,
            shift,
            alt,
            key_down: true,
            is_system: alt,
            repeat: false,
        }
    }

    #[test]
    fn accelerator_maps_chords_through_the_shared_table() {
        assert_eq!(
            accel_command(key(0x54, true, false, false), false),
            Some(Shortcut::NewTab)
        );
        assert_eq!(
            accel_command(key(0x74, false, false, false), false),
            Some(Shortcut::Reload)
        );
        assert_eq!(
            accel_command(key(0x52, true, false, false), false),
            Some(Shortcut::Reload)
        );
        assert_eq!(
            accel_command(key(0x74, true, false, false), false),
            Some(Shortcut::HardReload)
        );
        assert_eq!(
            accel_command(key(0x25, false, false, true), false),
            Some(Shortcut::Back)
        );
        assert_eq!(
            accel_command(key(0x44, true, false, false), false),
            Some(Shortcut::AddBookmark)
        );
        assert_eq!(
            accel_command(key(0x4B, true, true, false), false),
            Some(Shortcut::ShowCommandPalette)
        );
        assert_eq!(
            accel_command(key(0x09, true, false, false), false),
            Some(Shortcut::NextTab)
        );
        assert_eq!(
            accel_command(key(0x39, true, false, false), false),
            Some(Shortcut::SelectLastTab)
        );
    }

    #[test]
    fn accelerator_modifiers_must_match_exactly() {
        // Ctrl+Alt (AltGr) and extra Shift never run a command.
        assert_eq!(accel_command(key(0x54, true, false, true), false), None);
        assert_eq!(accel_command(key(0x54, true, true, true), false), None);
        assert_eq!(accel_command(key(0x54, true, true, false), false), Some(Shortcut::ReopenClosedTab), "Ctrl+Shift+T reopens the closed tab");
        assert_eq!(accel_command(key(0x74, false, true, false), false), None);
        // A bare letter is never a shortcut.
        assert_eq!(accel_command(key(0x54, false, false, false), false), None);
    }

    #[test]
    fn ctrl_alt_r_toggles_reader_view_and_does_not_repeat() {
        let mut chord = key(0x52, true, false, true);
        assert_eq!(accel_command(chord, false), Some(Shortcut::ToggleReader));
        // Reader view stays available from the omnibox: it is not an editing chord.
        assert_eq!(accel_command(chord, true), Some(Shortcut::ToggleReader));
        chord.repeat = true;
        assert_eq!(accel_command(chord, false), None, "a held chord must not flip it again");
        // Neighbours stay as they were.
        assert_eq!(accel_command(key(0x52, true, false, false), false), Some(Shortcut::Reload));
        assert_eq!(accel_command(key(0x52, false, false, true), false), None);
    }

    #[test]
    fn accelerator_ignores_key_up_and_escape() {
        let mut up = key(0x54, true, false, false);
        up.key_down = false;
        assert_eq!(accel_command(up, false), None);
        assert_eq!(accel_command(key(0x1B, false, false, false), false), None);
        assert_eq!(accel_command(key(0x1B, false, false, false), true), None);
    }

    #[test]
    fn accelerator_repeat_does_not_flip_toggles() {
        let mut toggle = key(0x42, true, true, false); // Ctrl+Shift+B, blocker toggle.
        assert_eq!(accel_command(toggle, false), Some(Shortcut::ToggleBlocker));
        toggle.repeat = true;
        assert_eq!(accel_command(toggle, false), None);
        // Non-toggles still repeat, as in the tab WebViews.
        let mut next = key(0x09, true, false, false);
        next.repeat = true;
        assert_eq!(accel_command(next, false), Some(Shortcut::NextTab));
    }

    #[test]
    fn accelerator_claims_gated_chords_only_when_bound() {
        let copy = key(0x43, true, true, false); // Ctrl+Shift+C
        let save = key(0x53, true, false, false); // Ctrl+S
        let all = shortcuts::GatedChords::new(true, true, true);
        assert_eq!(accel_command(copy, false), None);
        assert_eq!(accel_command(save, false), None);
        assert_eq!(accel_command_gated(copy, false, all), Some(Shortcut::CopyLink));
        assert_eq!(accel_command_gated(save, false, all), Some(Shortcut::ToggleSidebar));
        // The omnibox field keeps Ctrl+C-style editing: Ctrl+Shift+C is claimed by neither while editing.
        assert_eq!(accel_command_gated(copy, true, all), None);
        // Holding Ctrl+S does not flip the sidebar again.
        let mut held = save;
        held.repeat = true;
        assert_eq!(accel_command_gated(held, false, all), None);
    }

    #[test]
    fn omnibox_editing_keeps_editing_chords() {
        for accel in [
            key(0x41, true, false, false), // Ctrl+A
            key(0x43, true, false, false), // Ctrl+C
            key(0x56, true, false, false), // Ctrl+V
            key(0x58, true, false, false), // Ctrl+X
            key(0x5A, true, false, false), // Ctrl+Z
            key(0x59, true, false, false), // Ctrl+Y
            key(0x5A, true, true, false),  // Ctrl+Shift+Z (the field's redo)
            key(0x25, true, false, false), // Ctrl+Left
            key(0x27, true, true, false),  // Ctrl+Shift+Right
            key(0x24, false, true, false), // Shift+Home
            key(0x23, true, true, false),  // Ctrl+Shift+End
            key(0x08, true, false, false), // Ctrl+Backspace
            key(0x2E, false, true, false), // Shift+Delete
            key(0x25, false, true, false), // Shift+Left
        ] {
            assert_eq!(accel_command(accel, true), None, "{accel:?}");
        }
    }

    #[test]
    fn omnibox_editing_does_not_swallow_ctrl_shift_v_or_ctrl_shift_delete() {
        assert_eq!(accel_command(key(0x56, true, true, false), true), None);
        assert_eq!(
            accel_command(key(0x2E, true, true, false), true),
            Some(Shortcut::OpenPrivacyDashboard)
        );
        assert_eq!(
            accel_command(key(0xDC, true, true, false), true),
            Some(Shortcut::ToggleSplit)
        );
    }

    #[test]
    fn omnibox_editing_still_runs_other_shortcuts() {
        // Alt+Left/Right navigate, and the field ignores them.
        assert_eq!(
            accel_command(key(0x25, false, false, true), true),
            Some(Shortcut::Back)
        );
        assert_eq!(
            accel_command(key(0x27, false, false, true), true),
            Some(Shortcut::Forward)
        );
        for (vk, ctrl, shift, alt, expected) in [
            (0x54, true, false, false, Shortcut::NewTab),
            (0x57, true, false, false, Shortcut::CloseTab),
            (0x09, true, false, false, Shortcut::NextTab),
            (0x09, true, true, false, Shortcut::PrevTab),
            (0x31, true, false, false, Shortcut::SelectTab(0)),
            (0x4C, true, false, false, Shortcut::FocusOmnibox),
            (0x44, false, false, true, Shortcut::FocusOmnibox),
            (0x75, false, false, false, Shortcut::FocusOmnibox),
            (0x74, false, false, false, Shortcut::Reload),
            (0x74, true, false, false, Shortcut::HardReload),
            (0x44, true, false, false, Shortcut::AddBookmark),
            (0x4C, true, true, false, Shortcut::FillPassword),
            (0x4B, true, true, false, Shortcut::ShowCommandPalette),
            (0x45, true, true, false, Shortcut::ShowExtensionsMenu),
        ] {
            assert_eq!(
                accel_command(key(vk, ctrl, shift, alt), true),
                Some(expected),
                "vk {vk:#04X} ctrl={ctrl} shift={shift} alt={alt}"
            );
        }
    }

    #[test]
    fn unknown_app_paths_are_not_assets() {
        let path = request_path("bowser-ui://app/missing.html").expect("app host");
        assert_eq!(path, "/missing.html");
        assert!(assets::lookup(&path).is_none());
        let page = request_path(START_URL).and_then(|path| assets::lookup(&path));
        assert!(page.is_some());
    }
}

// --- toolbars and feeds (thread T13) ---
#[cfg(test)]
mod toolbar_view_tests {
    use super::*;

    #[test]
    fn a_command_button_is_accepted_only_from_the_bar_it_belongs_to() {
        let address = parse_command(r#"{"v":1,"t":"tool","b":"address","k":"cmd:new-tab","i":0}"#).unwrap();
        let tabs = parse_command(r#"{"v":1,"t":"tool","b":"tabs","k":"cmd:new-tab","i":0}"#).unwrap();
        assert!(view_accepts_command(View::Toolbar, &address));
        assert!(!view_accepts_command(View::Toolbar, &tabs));
        assert!(view_accepts_command(View::Tabs, &tabs));
        assert!(!view_accepts_command(View::Tabs, &address));
        for view in [View::Rail, View::Panel, View::Popup, View::Dialog, View::DialogFeeds, View::DialogSessions, View::Hover, View::Split, View::Settings, View::HistoryPage, View::DownloadsPage] {
            assert!(!view_accepts_command(view, &address), "{view:?}");
            assert!(!view_accepts_command(view, &tabs), "{view:?}");
        }
    }

    #[test]
    fn the_feeds_window_takes_its_own_family_and_the_dismiss_and_nothing_else() {
        let feed = parse_command(r#"{"v":1,"t":"feed","a":"refresh"}"#).unwrap();
        let dismiss = parse_command(r#"{"v":1,"t":"panel","a":"dismiss"}"#).unwrap();
        assert!(view_accepts_command(View::DialogFeeds, &feed));
        assert!(view_accepts_command(View::DialogFeeds, &dismiss));
        for foreign in [r#"{"v":1,"t":"sess","a":"save","text":"x","n":0}"#, r#"{"v":1,"t":"set","a":"reset"}"#, r#"{"v":1,"t":"notes","a":"add-note"}"#, r#"{"v":1,"t":"open","a":"feeds"}"#, r#"{"v":1,"t":"nav","a":"back"}"#] {
            assert!(!view_accepts_command(View::DialogFeeds, &parse_command(foreign).unwrap()), "{foreign}");
        }
        for view in [View::Toolbar, View::Tabs, View::Rail, View::Panel, View::Popup, View::Dialog, View::DialogNotes, View::DialogSessions, View::Settings] {
            assert!(!view_accepts_command(view, &feed), "{view:?} accepted the feed family");
        }
        // The address bar's feed button is the toolbar's own `open` command.
        assert!(view_accepts_command(View::Toolbar, &parse_command(r#"{"v":1,"t":"open","a":"feeds"}"#).unwrap()));
        assert!(!view_accepts_command(View::Tabs, &parse_command(r#"{"v":1,"t":"open","a":"feeds"}"#).unwrap()));
    }

    #[test]
    fn the_toolbar_customiser_takes_its_own_family_and_the_dismiss_and_nothing_else() {
        let set = parse_command(r#"{"v":1,"t":"tbar","a":"set","text":"toolbar_buttons=back,forward,reload"}"#).unwrap();
        let dismiss = parse_command(r#"{"v":1,"t":"panel","a":"dismiss"}"#).unwrap();
        assert!(view_accepts_command(View::DialogToolbar, &set));
        assert!(view_accepts_command(View::DialogToolbar, &dismiss));
        for foreign in [r#"{"v":1,"t":"feed","a":"refresh"}"#, r#"{"v":1,"t":"set","a":"reset"}"#, r#"{"v":1,"t":"nav","a":"back"}"#] {
            assert!(!view_accepts_command(View::DialogToolbar, &parse_command(foreign).unwrap()), "{foreign}");
        }
        for view in [View::Toolbar, View::Tabs, View::Rail, View::Panel, View::Popup, View::Dialog, View::DialogNotes, View::DialogSessions, View::DialogFeeds, View::Settings] {
            assert!(!view_accepts_command(view, &set), "{view:?} accepted the tbar family");
        }
    }
}
// --- end toolbars and feeds ---
