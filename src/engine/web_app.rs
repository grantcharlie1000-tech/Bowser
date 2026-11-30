//! Isolated WebView2 host for pinned web apps.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use url::Url;
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, CoTaskMemPWSTR, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DocumentTitleChangedEventHandler, DownloadStartingEventHandler, FaviconChangedEventHandler,
    GetFaviconCompletedHandler, NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler,
    ProcessFailedEventHandler, TrySuspendCompletedHandler, Microsoft::Web::WebView2::Win32::*,
};
use windows::{
    Win32::{
        Foundation::{HWND, RECT},
        System::Com::IStream,
    },
    core::{BOOL, Error, Interface, PCWSTR, PWSTR, Result},
};

use crate::web_app_lifecycle::{CreationGate, HostOwners, Lease};

type TitleChangedCallback = Rc<dyn Fn(&str, String)>;
type FaviconChangedCallback = Rc<dyn Fn(&str, Option<Url>, Option<Vec<u8>>)>;
type NavigationCallback = Rc<dyn Fn(&str, AppNavigationState)>;
type FailureCallback = Rc<dyn Fn(&str, String)>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppNavigationState {
    Loading,
    Ready,
    Failed,
}

#[derive(Clone, Default)]
pub struct WebAppEvents {
    pub diagnostic_lifecycle: Option<std::rc::Weak<crate::performance::PerfLog>>,
    pub title_changed: Option<TitleChangedCallback>,
    pub favicon_changed: Option<FaviconChangedCallback>,
    pub navigation_state: Option<NavigationCallback>,
    pub failed: Option<FailureCallback>,
    pub on_open_in_tab: Option<Rc<dyn Fn(Url)>>,
    /// Downloads from a web app panel are tracked like a tab's (engine/download.rs); without both
    /// hooks they are cancelled.
    pub download_event: Option<Rc<dyn Fn(crate::downloads::DownloadEvent)>>,
    pub download_plan: Option<super::DownloadPlanCallback>,
    pub policy_event: Option<Rc<dyn Fn(&'static str)>>,
}

impl WebAppEvents {
    /// Gate only UI deliveries and newly requested download plans. Existing download tracking and
    /// all permission/navigation/new-window security decisions continue to run after retirement.
    pub(crate) fn with_lease(mut self, lease: Lease) -> Self {
        if let Some(callback) = self.title_changed.take() {
            let live = lease.clone();
            self.title_changed = Some(Rc::new(move |id, title| { if live.is_live() { callback(id, title); } }));
        }
        if let Some(callback) = self.favicon_changed.take() {
            let live = lease.clone();
            self.favicon_changed = Some(Rc::new(move |id, url, bytes| { if live.is_live() { callback(id, url, bytes); } }));
        }
        if let Some(callback) = self.navigation_state.take() {
            let live = lease.clone();
            self.navigation_state = Some(Rc::new(move |id, state| { if live.is_live() { callback(id, state); } }));
        }
        if let Some(callback) = self.failed.take() {
            let live = lease.clone();
            self.failed = Some(Rc::new(move |id, error| { if live.is_live() { callback(id, error); } }));
        }
        if let Some(callback) = self.on_open_in_tab.take() {
            let live = lease.clone();
            self.on_open_in_tab = Some(Rc::new(move |url| { if live.is_live() { callback(url); } }));
        }
        if let Some(callback) = self.download_plan.take() {
            self.download_plan = Some(Rc::new(move |request| {
                if lease.is_live() { callback(request) } else { crate::downloads::DownloadPlan::Cancel }
            }));
        }
        self
    }
}

/// The Spoiler Firewall registration of one pinned web app view (the same rules as a tab, see
/// `webview2::install_spoiler_script`): the id WebView2 returned and an epoch for stale completions.
struct SpoilerReg {
    webview: ICoreWebView2,
    controller: ICoreWebView2Controller,
    id: RefCell<Option<String>>,
    epoch: Cell<u64>,
}

thread_local! {
    /// Every live pinned web app view's registration, so a changed setting or term update reaches them.
    static SPOILER_REGS: RefCell<Vec<std::rc::Weak<SpoilerReg>>> = const { RefCell::new(Vec::new()) };
}

/// Replaces the Spoiler Firewall script of every live pinned web app view from the current setting
/// (documents loaded from now on). Called from the settings and term-update paths on the UI thread.
pub fn refresh_spoiler_scripts() {
    let regs: Vec<Rc<SpoilerReg>> = SPOILER_REGS.with(|regs| {
        let mut regs = regs.borrow_mut();
        regs.retain(|reg| reg.strong_count() > 0);
        regs.iter().filter_map(std::rc::Weak::upgrade).collect()
    });
    for reg in regs {
        unsafe { install_spoiler(&reg) };
    }
}

unsafe fn install_spoiler(reg: &Rc<SpoilerReg>) {
    unsafe {
        let epoch = reg.epoch.get().wrapping_add(1);
        reg.epoch.set(epoch);
        if let Some(old) = reg.id.borrow_mut().take() {
            let old = CoTaskMemPWSTR::from(old.as_str());
            let _ = reg.webview.RemoveScriptToExecuteOnDocumentCreated(*old.as_ref().as_pcwstr());
        }
        // Web apps have no OCR hooks; the engine runs text-only there.
        let Some(script) = crate::spoiler::script_for(&crate::spoiler::current(), false, None) else {
            // Protection off: a view hidden by a failed registration is shown again.
            let _ = reg.controller.SetIsVisible(true);
            return;
        };
        if register_spoiler(reg, Rc::new(script), epoch, 0).is_err() {
            protect_view(reg);
        }
    }
}

/// A web app view whose protection could not start: stop it and hide it. Nothing unprotected shows.
unsafe fn protect_view(reg: &SpoilerReg) {
    unsafe {
        let _ = reg.webview.Stop();
        let _ = reg.controller.SetIsVisible(false);
    }
}

unsafe fn register_spoiler(reg: &Rc<SpoilerReg>, script: Rc<String>, epoch: u64, attempt: u8) -> Result<()> {
    unsafe {
        let text = CoTaskMemPWSTR::from(script.as_str());
        let done = reg.clone();
        reg.webview.AddScriptToExecuteOnDocumentCreated(
            *text.as_ref().as_pcwstr(),
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |status, id| {
                let registered = status.is_ok() && !id.is_empty();
                if done.epoch.get() != epoch {
                    if registered {
                        let stale = CoTaskMemPWSTR::from(id.as_str());
                        let _ = done.webview.RemoveScriptToExecuteOnDocumentCreated(*stale.as_ref().as_pcwstr());
                    }
                    return Ok(());
                }
                match crate::spoiler::injection_step(attempt, registered) {
                    crate::spoiler::InjectionStep::Registered => {
                        *done.id.borrow_mut() = Some(id);
                        let _ = done.controller.SetIsVisible(true);
                    }
                    crate::spoiler::InjectionStep::Retry => {
                        if register_spoiler(&done, script.clone(), epoch, attempt + 1).is_err() {
                            protect_view(&done);
                        }
                    }
                    crate::spoiler::InjectionStep::Protect => protect_view(&done),
                }
                Ok(())
            })),
        )
    }
}

struct WebAppView {
    lease: Lease,
    trace: Option<crate::performance::WebAppTrace>,
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    remove_handlers: Vec<Box<dyn Fn()>>,
    sleep: Rc<WebAppSleep>,
    /// Keeps the Spoiler Firewall registration alive as long as the view.
    _spoiler: Option<Rc<SpoilerReg>>,
}

#[derive(Default)]
struct WebAppSleep {
    hidden_since: Cell<Option<Instant>>,
    visibility: Cell<u64>,
    document: RefCell<super::document_gate::DocumentGate>,
    pending: Cell<bool>,
    suspended: Cell<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WebAppSuspendStamp {
    visibility: u64,
    document: (u64, u64, u64),
}

impl WebAppSleep {
    fn stamp(&self) -> Option<WebAppSuspendStamp> {
        self.hidden_since.get()?;
        Some(WebAppSuspendStamp {
            visibility: self.visibility.get(),
            document: self.document.try_borrow().ok()?.proof()?,
        })
    }

    fn set_visible(&self, visible: bool, now: Instant) {
        let hidden = self.hidden_since.get();
        if visible == hidden.is_some() {
            self.visibility.set(self.visibility.get().wrapping_add(1));
            self.hidden_since.set((!visible).then_some(now));
        }
    }

    fn complete(&self, stamp: WebAppSuspendStamp, live: bool, success: bool) -> bool {
        let pending = self.pending.replace(false);
        if pending && success && live && self.stamp() == Some(stamp) {
            self.suspended.set(true);
            true
        } else {
            false
        }
    }
}

struct HostState {
    creation: CreationGate,
    profile: super::web_app_profile::EnvironmentLease,
    trace: Option<crate::performance::WebAppTrace>,
    parent: HWND,
    bounds: RECT,
    environment: ICoreWebView2Environment,
    current_app: Option<String>,
    apps: HashMap<String, WebAppView>,
    events: WebAppEvents,
    closed: bool,
}

/// One secondary environment shared by all pinned web apps. Web apps do not use Bowser's
/// WebMessageReceived bridge or any native script injection.
#[derive(Clone)]
pub struct WebAppHost {
    owners: HostOwners,
    state: Rc<RefCell<HostState>>,
}

impl WebAppHost {
    /// Starts the shared WebApps environment. Call only when the first app panel is opened.
    pub fn begin_create<F>(
        parent: HWND,
        bounds: RECT,
        web_apps_user_data_dir: &Path,
        events: WebAppEvents,
        on_ready: F,
    ) -> Result<()>
    where
        F: FnOnce(Result<Self>) + 'static,
    {
        let request = super::web_app_profile::NativeRequest::environment(web_apps_user_data_dir)?;
        let _preparing = request.preparing();
        let trace=events.diagnostic_lifecycle.as_ref().and_then(std::rc::Weak::upgrade).and_then(crate::performance::WebAppTrace::environment);
        std::fs::create_dir_all(web_apps_user_data_dir).map_err(|error| {
            Error::new(
                windows::core::HRESULT(0x80070005u32 as i32),
                format!("Could not create isolated WebApps profile: {error}"),
            )
        })?;
        let profile: Vec<u16> = web_apps_user_data_dir
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let expected = std::fs::canonicalize(web_apps_user_data_dir)
            .unwrap_or_else(|_| web_apps_user_data_dir.to_path_buf());
        let options = CoreWebView2EnvironmentOptions::default();
        let options2: ICoreWebView2EnvironmentOptions2 = options.into();
        unsafe { options2.SetExclusiveUserDataFolderAccess(true)?; }
        let options1: ICoreWebView2EnvironmentOptions = options2.cast()?;
        let completion_request = request.clone();
        let completion = Rc::new(RefCell::new(Some(on_ready)));
        let done = completion.clone();
        let completion_trace=trace.clone();
        let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |status, environment| {
                let _retire = completion_request.completing();
                #[cfg(test)]
                lifecycle_live::environment_completion_entry(&completion_request,
                    status.is_ok() && environment.is_some());
                let profile = environment.as_ref().and_then(|environment| completion_request.observe_environment(environment));
                if let Some(trace)=&completion_trace {trace.result("webapp_environment_callback",&status);}
                let result = match (status, environment) {
                    (Ok(()), Some(environment)) => {
                        let path_result = (|| -> Result<super::web_app_profile::EnvironmentLease> {
                            let environment7: ICoreWebView2Environment7 = environment.cast()?;
                            let mut actual_path = PWSTR::null();
                            unsafe { environment7.UserDataFolder(&mut actual_path)?; }
                            let actual = CoTaskMemPWSTR::from(actual_path).to_string();
                            let actual = std::fs::canonicalize(&actual)
                                .unwrap_or_else(|_| PathBuf::from(&actual));
                            if !actual.to_string_lossy().eq_ignore_ascii_case(
                                expected.to_string_lossy().as_ref(),
                            ) {
                                return Err(Error::new(
                                    windows::core::HRESULT(0x80070005u32 as i32),
                                    "WebView2 did not use the isolated WebApps profile directory",
                                ));
                            }
                            profile.ok_or_else(|| Error::from(windows::Win32::Foundation::E_FAIL))
                        })();
                        path_result.map(|profile| WebAppHost {
                            owners: HostOwners::default(),
                            state: Rc::new(RefCell::new(HostState {
                                trace: completion_trace.clone(),
                                creation: CreationGate::default(),
                                profile,
                                parent,
                                bounds,
                                environment,
                                current_app: None,
                                apps: HashMap::new(),
                                events: events.clone(),
                                closed: false,
                            })),
                        })
                    }
                    (Err(error), _) => Err(error),
                    _ => Err(Error::from(windows::Win32::Foundation::E_POINTER)),
                };
                if let Some(trace)=&completion_trace {trace.result("webapp_environment_configure_result",&result);}
                let callback = done.borrow_mut().take();
                if let Some(callback) = callback {
                    callback(result);
                }
                Ok(())
            },
        ));
        if let Some(trace)=&trace {trace.record("webapp_environment_requested");}
        request.dispatch();
        let result=unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(profile.as_ptr()),
                &options1,
                &handler,
            )
        };
        if let Some(trace)=&trace {trace.result("webapp_environment_begin_result",&result);}
        if result.is_err() { request.finish(); }
        result
    }

    /// Shows an existing app or coalesces one in-flight creation per app generation.
    pub fn open_app(&self, app_id: &str, url: &str) -> Result<()> {
        let origin = validate_app_url(url).map_err(|_| Error::new(
            windows::core::HRESULT(0x80070057u32 as i32), "Invalid web app URL"))?;
        let reservation = {
            let mut state = self.state.borrow_mut();
            if state.closed || state.profile.is_clearing() { return Err(Error::from(windows::Win32::Foundation::E_FAIL)); }
            // Reserve before any COM call can reenter. Pending opens still update active/bounds,
            // but cannot dispatch another native request.
            let reservation = state.creation.reserve(app_id).map_err(|()| Error::from(windows::Win32::Foundation::E_FAIL))?;
            state.current_app = Some(app_id.to_owned());
            let visibility = state.apps.iter_mut().try_for_each(|(id, app)| app.set_visible(id == app_id));
            if let Err(error) = visibility {
                if let Some(lease) = &reservation { state.creation.fail(app_id, lease); }
                return Err(error);
            }
            if let Some(app) = state.apps.get(app_id) {
                unsafe { app.controller.SetBounds(state.bounds)?; }
                let mut current = PWSTR::null();
                unsafe { app.webview.Source(&mut current)?; }
                if CoTaskMemPWSTR::from(current).to_string().is_empty() {
                    unsafe { app.webview.Navigate(PCWSTR::from_raw(wide(origin.as_ref()).as_ptr()))?; }
                }
            }
            reservation
        };
        let Some(lease) = reservation else { return Ok(()); };
        let (environment, parent, bounds, weak, trace, profile) = {
            let state = self.state.borrow();
            (state.environment.clone(), state.parent, state.bounds, Rc::downgrade(&self.state),
                state.trace.as_ref().map(|trace| trace.request(app_id)), state.profile.clone())
        };
        let request = match profile.request() {
            Ok(request) => request,
            Err(error) => { self.state.borrow_mut().creation.fail(app_id, &lease); return Err(error); }
        };
        let completion_request = request.clone();
        let app_id = app_id.to_owned();
        let completion_id = app_id.clone();
        let completion_lease = lease.clone();
        let completion_trace = trace.clone();
        if let Some(trace) = &trace { trace.record("webapp_controller_requested"); }
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |status, controller| {
            let _retire = completion_request.completing();
            if let Some(controller) = &controller { profile.observe_controller(&completion_request, controller); }
            if let Some(trace) = &completion_trace { trace.result("webapp_controller_callback", &status); }
            let Some(state_rc) = weak.upgrade() else {
                completion_lease.invalidate();
                if let Some(trace) = &completion_trace { trace.record("webapp_controller_host_gone"); }
                if let Some(controller) = controller { close_observed(&controller, completion_trace.as_ref()); }
                return Ok(());
            };
            let current = state_rc.borrow().creation.pending(&completion_id, &completion_lease);
            if !current {
                if let Some(controller) = controller { close_observed(&controller, completion_trace.as_ref()); }
                return Ok(());
            }
            let controller = match (status, controller) {
                (Ok(()), Some(controller)) => controller,
                (_, controller) => {
                    if let Some(trace) = &completion_trace { trace.record("webapp_controller_unavailable"); }
                    let callback = {
                        let mut state = state_rc.borrow_mut();
                        state.creation.fail(&completion_id, &completion_lease)
                            .then(|| state.events.failed.clone()).flatten()
                    };
                    if let Some(callback) = callback { callback(&completion_id, "The web app could not be opened.".to_owned()); }
                    if let Some(controller) = controller { close_observed(&controller, completion_trace.as_ref()); }
                    return Ok(());
                }
            };
            let (events, env) = {
                let state = state_rc.borrow();
                (state.events.clone(), state.environment.clone())
            };
            let configuration = WebAppConfiguration { events: events.with_lease(completion_lease.clone()),
                trace: completion_trace.clone(), lease: completion_lease.clone() };
            let configured = unsafe { configure_web_app_controller(&env, controller.clone(), parent, bounds,
                &completion_id, origin.clone(), configuration) };
            if let Some(trace) = &completion_trace { trace.result("webapp_controller_configure_result", &configured); }
            match configured {
                Ok(mut app) => {
                    if let Some(trace) = &completion_trace { trace.record("webapp_controller_configured"); }
                    let applied = crate::web_app_lifecycle::apply_current(|| {
                        let state = state_rc.borrow();
                        state.creation.pending(&completion_id, &completion_lease).then_some((
                            [state.bounds.left, state.bounds.top, state.bounds.right, state.bounds.bottom],
                            state.current_app.as_deref() == Some(completion_id.as_str())))
                    }, |(bounds, visible)| {
                        unsafe { app.controller.SetBounds(RECT { left: bounds[0], top: bounds[1], right: bounds[2], bottom: bounds[3] })?; }
                        app.set_visible(*visible)
                    });
                    if !matches!(applied, Ok(true)) {
                        let message = match &applied {
                            Err(error) => format!("The web app layout could not be applied: {error}"),
                            _ => "The web app layout changed while opening. Retry opening it.".to_owned(),
                        };
                        let callback = {
                            let mut state = state_rc.borrow_mut();
                            if state.creation.fail(&completion_id, &completion_lease) { state.events.failed.clone() } else { None }
                        };
                        if let Some(callback) = callback { callback(&completion_id, message); }
                        app.close();
                        return Ok(());
                    }
                    // Visibility/configuration can reenter. Recheck before install; never close
                    // while a HostState RefCell borrow is held.
                    let retired = {
                        let mut state = state_rc.borrow_mut();
                        if state.creation.commit(&completion_id, &completion_lease) {
                            let replaced = state.apps.insert(completion_id.clone(), app);
                            if replaced.is_some() {
                                if let Some(trace) = &completion_trace { trace.record("webapp_controller_replaced"); }
                            }
                            if let Some(trace) = &completion_trace { trace.record("webapp_controller_installed"); }
                            replaced
                        } else { Some(app) }
                    };
                    if let Some(app) = retired { app.close(); }
                }
                Err(error) => {
                    let callback = {
                        let mut state = state_rc.borrow_mut();
                        state.creation.fail(&completion_id, &completion_lease)
                            .then(|| state.events.failed.clone()).flatten()
                    };
                    if let Some(callback) = callback { callback(&completion_id, format!("The web app could not be configured: {error}")); }
                    close_observed(&controller, completion_trace.as_ref());
                }
            }
            Ok(())
        }));
        request.dispatch();
        let result = unsafe { environment.CreateCoreWebView2Controller(parent, &handler) };
        if let Some(trace) = &trace { trace.result("webapp_controller_begin_result", &result); }
        crate::web_app_lifecycle::dispatch_outcome(result, || {
            request.finish();
            self.state.borrow_mut().creation.fail(&app_id, &lease)
        })
    }

    pub fn set_bounds(&self, bounds: RECT) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.bounds = bounds;
        for app in state.apps.values() {
            unsafe { app.controller.SetBounds(bounds)?; }
        }
        Ok(())
    }

    /// Moves every controller to `bounds` and makes `app_id` the visible one, hiding the rest.
    /// Idempotent: safe to call on every bounds change, not just when the active app changes.
    pub fn show_app(&self, app_id: &str, bounds: RECT) -> Result<()> {
        let mut state = self.state.borrow_mut();
        if state.closed {
            return Ok(());
        }
        state.bounds = bounds;
        state.current_app = Some(app_id.to_owned());
        for (id, app) in state.apps.iter_mut() {
            unsafe {
                app.controller.SetBounds(bounds)?;
            }
            app.set_visible(id == app_id)?;
        }
        Ok(())
    }

    pub fn hide_all(&self) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.current_app = None;
        for app in state.apps.values_mut() {
            app.set_visible(false)?;
        }
        Ok(())
    }

    /// Asks WebView2 to suspend long-hidden apps. COM can reenter, so dispatch without a host
    /// borrow and scope the result to the live view, its hidden interval and its document.
    pub fn suspend_hidden(&self, now: Instant, after: Duration) {
        let candidates = {
            let state = self.state.borrow();
            if state.closed {
                return;
            }
            state
                .apps
                .iter()
                .filter_map(|(id, app)| {
                    let sleep = &app.sleep;
                    let hidden_for = sleep
                        .hidden_since
                        .get()
                        .map(|since| now.saturating_duration_since(since));
                    if sleep.pending.get()
                        || !web_app_suspend_due(hidden_for, sleep.suspended.get(), false, after)
                    {
                        return None;
                    }
                    Some((
                        id.clone(),
                        app.lease.clone(),
                        sleep.clone(),
                        sleep.stamp()?,
                        app.webview.clone(),
                    ))
                })
                .collect::<Vec<_>>()
        };
        for (id, lease, sleep, stamp, webview) in candidates {
            let live = || lease.is_live() && sleep.stamp() == Some(stamp);
            if !live() || sleep.suspended.get() || sleep.pending.replace(true) {
                continue;
            }
            // Claim the view before any COM call, including the native media/download queries.
            let current = || {
                live()
                    && !super::download::owner_downloading(super::download::app_owner(&id))
                    && live()
            };
            if !current() || super::webview2::webview_audio_blocks_sleep(&webview) {
                sleep.pending.set(false);
                continue;
            }
            let Ok(api) = webview.cast::<ICoreWebView2_3>() else {
                sleep.pending.set(false);
                continue;
            };
            if !current() {
                sleep.pending.set(false);
                continue;
            }
            let callback_sleep = sleep.clone();
            let callback_api = api.clone();
            let handler = TrySuspendCompletedHandler::create(Box::new(move |status, suspended| {
                let success = status.is_ok() && suspended;
                let current = lease.is_live()
                    && !super::download::owner_downloading(super::download::app_owner(&id))
                    && lease.is_live();
                if !callback_sleep.complete(stamp, current, success) && success && lease.is_live() {
                    let _ = unsafe { callback_api.Resume() };
                }
                Ok(())
            }));
            if unsafe { api.TrySuspend(&handler) }.is_err() {
                sleep.pending.set(false);
            }
        }
    }

    /// Whether any app is hidden and still awake, so an idle timer has more work to do.
    pub fn has_pending_suspend(&self) -> bool {
        let state = self.state.borrow();
        !state.closed
            && state
                .apps
                .values()
                .any(|app| app.sleep.hidden_since.get().is_some() && !app.sleep.suspended.get())
    }

    /// Retries the current document for an app after a load error.
    pub fn retry_app(&self, app_id: &str) -> Result<()> {
        let state = self.state.borrow();
        let app = state.apps.get(app_id).ok_or_else(|| {
            Error::new(
                windows::core::HRESULT(0x80070002u32 as i32),
                "The web app is not open",
            )
        })?;
        unsafe { app.webview.Reload() }
    }

    // --- window and panels (thread T9) --- per-panel zoom, mute and reload (src/panel_prefs.rs)
    /// Whether the app's page has been created (a panel nobody has opened has no page to touch).
    pub fn has_app(&self, app_id: &str) -> bool {
        self.state.borrow().apps.contains_key(app_id)
    }

    /// Sets the app's zoom (percent) and returns whether a page was there to take it.
    pub fn set_zoom_percent(&self, app_id: &str, percent: u16) -> Result<bool> {
        let state = self.state.borrow();
        let Some(app) = state.apps.get(app_id) else { return Ok(false); };
        unsafe { app.controller.SetZoomFactor(crate::site_prefs::factor_of_percent(percent))?; }
        Ok(true)
    }

    /// Mutes or unmutes the app's page and returns whether a page was there to take it.
    pub fn set_muted(&self, app_id: &str, muted: bool) -> Result<bool> {
        let state = self.state.borrow();
        let Some(app) = state.apps.get(app_id) else { return Ok(false); };
        let audio: ICoreWebView2_8 = app.webview.cast()?;
        unsafe { audio.SetIsMuted(muted)?; }
        Ok(true)
    }

    /// Reloads the app's current page when it exists. Hidden pages reload too, so the next look is fresh.
    pub fn reload_if_open(&self, app_id: &str) -> bool {
        let state = self.state.borrow();
        let Some(app) = state.apps.get(app_id) else { return false; };
        // A suspended page is asleep on purpose; it loads fresh when it is next shown.
        !app.sleep.suspended.get() && !app.sleep.pending.get() && unsafe { app.webview.Reload() }.is_ok()
    }
    // --- end window and panels ---

    pub fn navigate_app(&self, app_id: &str, url: &str) -> Result<()> {
        let url = validate_app_url(url).map_err(|_| Error::new(
            windows::core::HRESULT(0x80070057u32 as i32), "Invalid web app URL"))?;
        let state = self.state.borrow();
        let app = state.apps.get(app_id).ok_or_else(|| Error::new(
            windows::core::HRESULT(0x80070002u32 as i32), "The web app is not open"))?;
        let target = wide(url.as_str());
        unsafe { app.webview.Navigate(PCWSTR::from_raw(target.as_ptr())) }
    }

    pub fn go_back(&self, app_id: &str) -> Result<()> {
        let state = self.state.borrow();
        let app = state.apps.get(app_id).ok_or_else(|| Error::new(
            windows::core::HRESULT(0x80070002u32 as i32), "The web app is not open"))?;
        unsafe { app.webview.GoBack() }
    }

    pub fn stop_app(&self, app_id: &str) -> Result<()> {
        let state = self.state.borrow();
        let app = state.apps.get(app_id).ok_or_else(|| Error::new(
            windows::core::HRESULT(0x80070002u32 as i32), "The web app is not open"))?;
        unsafe { app.webview.Stop() }
    }

    pub fn current_url(&self, app_id: &str) -> Option<String> {
        let state = self.state.borrow();
        let app = state.apps.get(app_id)?;
        let mut source = PWSTR::null();
        unsafe { app.webview.Source(&mut source).ok()?; }
        let value = CoTaskMemPWSTR::from(source).to_string();
        (!value.is_empty()).then_some(value)
    }

    pub fn remove_app(&self, app_id: &str) {
        let retired = {
            let mut state = self.state.borrow_mut();
            state.creation.remove(app_id);
            if state.current_app.as_deref() == Some(app_id) { state.current_app = None; }
            state.apps.remove(app_id)
        };
        super::download::interrupt_owner(super::download::app_owner(app_id));
        if let Some(app) = retired { app.close(); }
    }

    pub fn close(&self) {
        let (retired, owners) = {
            let mut state = self.state.borrow_mut();
            if state.closed { return; }
            state.closed = true;
            let owners = state.creation.keys();
            state.creation.close();
            state.current_app = None;
            (state.apps.drain().map(|(_, app)| app).collect::<Vec<_>>(), owners)
        };
        for id in owners { super::download::interrupt_owner(super::download::app_owner(&id)); }
        for app in retired { app.close(); }
    }

}

/// Block all new native work for this isolated profile before retiring panel generations.
pub(crate) fn begin_clear_profile(path: &Path) -> std::io::Result<()> { super::web_app_profile::begin_clear(path) }
pub(crate) fn shutdown_profiles() { super::web_app_profile::shutdown(); }
pub(crate) fn finish_clear_profile(path: &Path) -> std::io::Result<()> { super::web_app_profile::finish_clear(path) }

impl Drop for WebAppHost {
    fn drop(&mut self) {
        if self.owners.is_last() {
            self.close();
        }
    }
}

impl WebAppView {
    fn set_visible(&mut self, visible: bool) -> Result<()> {
        if visible {
            // Fence off an in-flight suspension before calls that can run its completion.
            self.sleep.set_visible(true, Instant::now());
            if (self.sleep.suspended.replace(false) || self.sleep.pending.get())
                && let Ok(api) = self.webview.cast::<ICoreWebView2_3>()
            {
                let _ = unsafe { api.Resume() };
            }
        }
        unsafe {
            self.controller.SetIsVisible(visible)?;
        }
        if !visible {
            self.sleep.set_visible(false, Instant::now());
        }
        if let Ok(api) = self.webview.cast::<ICoreWebView2_19>() {
            let level = if visible {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
            } else {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
            };
            let _ = unsafe { api.SetMemoryUsageTargetLevel(level) };
        }
        Ok(())
    }

    fn close(mut self) {
        self.lease.invalidate();
        for remove in self.remove_handlers.drain(..) { remove(); }
        close_observed(&self.controller,self.trace.as_ref());
    }
}

fn close_observed(controller: &ICoreWebView2Controller,trace: Option<&crate::performance::WebAppTrace>) {
    if let Some(trace)=trace {trace.record("webapp_controller_close_requested");}
    let result=unsafe {controller.Close()};
    if let Some(trace)=trace {trace.result("webapp_controller_close_result",&result);}
}

#[derive(Default)]
struct HandlerRemovers(Vec<Box<dyn Fn()>>);
impl HandlerRemovers {
    fn push(&mut self, remove: Box<dyn Fn()>) { self.0.push(remove); }
}
impl Drop for HandlerRemovers {
    fn drop(&mut self) { for remove in self.0.drain(..) { remove(); } }
}

struct WebAppConfiguration {
    lease: Lease,
    events: WebAppEvents,
    trace: Option<crate::performance::WebAppTrace>,
}

unsafe fn configure_web_app_controller(
    _environment: &ICoreWebView2Environment,
    controller: ICoreWebView2Controller,
    parent: HWND,
    bounds: RECT,
    app_id: &str,
    origin: Url,
    configuration: WebAppConfiguration,
) -> Result<WebAppView> {
    let WebAppConfiguration{events,trace,lease}=configuration;
    if !lease.is_live() { return Err(Error::from(windows::Win32::Foundation::E_ABORT)); }
    let webview = unsafe { controller.CoreWebView2()? };
    let spoiler_reg: Option<Rc<SpoilerReg>>;
    unsafe {
        controller.SetBounds(bounds)?;
        controller.SetIsVisible(true)?;
        let settings = webview.Settings()?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        settings.SetAreDevToolsEnabled(cfg!(debug_assertions))?;
        let settings4: ICoreWebView2Settings4 = settings.cast()?;
        settings4.SetIsPasswordAutosaveEnabled(false)?;
        let settings6: ICoreWebView2Settings6 = settings.cast()?;
        settings6.SetIsGeneralAutofillEnabled(false)?;
        // Spoiler Firewall also covers pinned web apps (they show arbitrary sites). Registered
        // from the setting in force now and fire-and-forget; a changed setting reaches an app the
        // next time its view is created.
        // The registration exists even while protection is off, so turning it on reaches this view.
        let reg = Rc::new(SpoilerReg { webview: webview.clone(), controller: controller.clone(), id: RefCell::new(None), epoch: Cell::new(0) });
        install_spoiler(&reg);
        SPOILER_REGS.with(|regs| regs.borrow_mut().push(Rc::downgrade(&reg)));
        spoiler_reg = Some(reg);
    }
    let mut removers = HandlerRemovers::default();
    let mut token = 0;
    let app_id_owned = app_id.to_owned();
    let open_in_tab = events.on_open_in_tab.clone();
    let script_tabs = ScriptTabBudget::default();
    let navigation_state_started = events.navigation_state.clone();
    let navigation_origin = origin.clone();
    let sleep = Rc::new(WebAppSleep::default());
    let starting_sleep = sleep.clone();
    unsafe {
        webview.add_NavigationStarting(&NavigationStartingEventHandler::create(Box::new(move |_sender, args| {
            if let Some(args) = args {
                let mut uri = PWSTR::null();
                let target = if args.Uri(&mut uri).is_ok() { Url::parse(&CoTaskMemPWSTR::from(uri).to_string()).ok() } else { None };
                match target.as_ref().map(|target| navigation_policy(&navigation_origin, target)) {
                    Some(NavigationPolicy::Allow) => {
                        let mut id = 0;
                        if args.NavigationId(&mut id).is_ok() {
                            starting_sleep.document.borrow_mut().started(id);
                        } else {
                            starting_sleep.document.borrow_mut().unreadable_event();
                        }
                        starting_sleep.suspended.set(false);
                        if let Some(callback) = navigation_state_started.as_ref() { callback(&app_id_owned, AppNavigationState::Loading); }
                    }
                    Some(NavigationPolicy::OpenInTab) => {
                        let mut user = BOOL::default();
                        let user_initiated = args.IsUserInitiated(&mut user).is_ok() && user.as_bool();
                        if let (Some(callback), Some(url)) = (open_in_tab.as_ref(), target)
                            && script_tabs.allow(user_initiated, Instant::now())
                        {
                            callback(url);
                        }
                        let _ = args.SetCancel(true);
                    }
                    _ => { let _ = args.SetCancel(true); }
                }
            }
            Ok(())
        })), &mut token)?;
        let event_webview = webview.clone();
        removers.push(Box::new(move || { let _ = event_webview.remove_NavigationStarting(token); }));

        let navigation_state = events.navigation_state.clone();
        let navigation_trace=trace.clone();
        let failed = events.failed.clone();
        let completed_id = app_id.to_owned();
        let completed_webview = webview.clone();
        let completed_sleep = sleep.clone();
        token = 0;
        webview.add_NavigationCompleted(&NavigationCompletedEventHandler::create(Box::new(move |_sender, args| {
            if let Some(args) = args {
                let mut success = BOOL::default();
                let result=args.IsSuccess(&mut success);
                let mut id = 0;
                if result.is_ok() && args.NavigationId(&mut id).is_ok() {
                    completed_sleep.document.borrow_mut().completed(id, success.as_bool());
                } else {
                    completed_sleep.document.borrow_mut().unreadable_event();
                }
                if let Some(trace)=&navigation_trace {
                    trace.result("webapp_navigation_status_result",&result);
                    if result.is_ok() {trace.record(if success.as_bool(){"webapp_navigation_success"}else{"webapp_navigation_failed"});}
                }
                if success.as_bool() {
                    if let Some(callback) = navigation_state.as_ref() { callback(&completed_id, AppNavigationState::Ready); }
                } else {
                    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS(0);
                    let _ = args.WebErrorStatus(&mut status);
                    let message = format!("The page failed to load (WebView2 error {}).", status.0);
                    if let Some(callback) = failed.as_ref() { callback(&completed_id, message); }
                    if let Some(callback) = navigation_state.as_ref() { callback(&completed_id, AppNavigationState::Failed); }
                }
                let _ = &completed_webview;
            }
            Ok(())
        })), &mut token)?;
        let event_webview = webview.clone();
        removers.push(Box::new(move || { let _ = event_webview.remove_NavigationCompleted(token); }));

        if let Some(callback) = events.title_changed.clone() {
            let id = app_id.to_owned(); token = 0;
            webview.add_DocumentTitleChanged(&DocumentTitleChangedEventHandler::create(Box::new(move |sender, _| {
                if let Some(sender) = sender {
                    let mut title = PWSTR::null();
                    if sender.DocumentTitle(&mut title).is_ok() { callback(&id, CoTaskMemPWSTR::from(title).to_string()); }
                }
                Ok(())
            })), &mut token)?;
            let event_webview = webview.clone();
            removers.push(Box::new(move || { let _ = event_webview.remove_DocumentTitleChanged(token); }));
        }

        let webview15: Option<ICoreWebView2_15> = webview.cast().ok();
        if let (Some(webview15_ref), Some(callback)) = (webview15.as_ref(), events.favicon_changed.clone()) {
            let id = app_id.to_owned();
            let favicon_webview = webview.clone(); token = 0;
            webview15_ref.add_FaviconChanged(&FaviconChangedEventHandler::create(Box::new(move |sender, _| {
                let mut uri = PWSTR::null();
                let favicon_url = sender.as_ref().and_then(|sender| sender.cast::<ICoreWebView2_15>().ok()).and_then(|sender| sender.FaviconUri(&mut uri).ok()).and_then(|_| Url::parse(&CoTaskMemPWSTR::from(uri).to_string()).ok());
                if let Some(sender) = sender {
                    if let Ok(webview15) = sender.cast::<ICoreWebView2_15>() {
                        let callback = callback.clone(); let id = id.clone(); let url = favicon_url.clone();
                        let done = GetFaviconCompletedHandler::create(Box::new(move |status, stream| {
                            let bytes = if status.is_ok() { stream.and_then(read_icon_stream) } else { None };
                            callback(&id, url, bytes);
                            Ok(())
                        }));
                        let _ = webview15.GetFavicon(COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, &done);
                    }
                }
                Ok(())
            })), &mut token)?;
            removers.push(Box::new(move || { if let Ok(v15) = favicon_webview.cast::<ICoreWebView2_15>() { let _ = v15.remove_FaviconChanged(token); } }));
        }
        webview.add_PermissionRequested(&PermissionRequestedEventHandler::create(Box::new(move |_sender, args| {
            if let Some(args) = args { let _ = args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY); if let Ok(args3) = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>() { let _ = args3.SetSavesInProfile(false); } }
            Ok(())
        })), &mut token)?;
        let event_webview = webview.clone(); let permission_token = token;
        removers.push(Box::new(move || { let _ = event_webview.remove_PermissionRequested(permission_token); }));

        let webview4: ICoreWebView2_4 = webview.cast()?;
        let download_hooks = super::download::DownloadHooks { event: events.download_event.clone(), plan: events.download_plan.clone(), policy: events.policy_event.clone() };
        let download_source = super::download::Source { owner: super::download::app_owner(app_id), parent, private: false };
        webview4.add_DownloadStarting(&DownloadStartingEventHandler::create(Box::new(move |sender, args| {
            if let Some(args) = args { super::download::handle_starting(&args, &download_source, &download_hooks, sender.as_ref()); }
            Ok(())
        })), &mut token)?;
        let download_webview = webview.clone(); let download_token = token;
        removers.push(Box::new(move || { if let Ok(v4) = download_webview.cast::<ICoreWebView2_4>() { let _ = v4.remove_DownloadStarting(download_token); } }));

        let popup_callback = events.on_open_in_tab.clone();
        #[cfg(test)] let window_probe=crate::extension_window_probe::Observer::prepare("standalone-web-app",&webview);
        #[cfg(test)] let request_probe=window_probe.clone();
        webview.add_NewWindowRequested(&NewWindowRequestedEventHandler::create(Box::new(move |_sender, args| {
            if let Some(args) = args {
                    #[cfg(test)] let request_id=request_probe.enter(_sender.as_ref(),&args);
                let mut uri = PWSTR::null();
                let mut user = BOOL::default();
                let user_initiated = args.IsUserInitiated(&mut user).is_ok() && user.as_bool();
                if args.Uri(&mut uri).is_ok() {
                    if let Ok(url) = Url::parse(&CoTaskMemPWSTR::from(uri).to_string()) {
                        if web_app_window_opens(&url, user_initiated) { if let Some(callback) = popup_callback.as_ref() { callback(url); } }
                    }
                }
                let _ = args.SetHandled(true);
                    #[cfg(test)] request_probe.finish(request_id,&args,"existing-policy-unchanged",popup_callback.is_some());
            }
            Ok(())
        })), &mut token)?;
        #[cfg(test)] window_probe.installed();
        let popup_webview = webview.clone(); let popup_token = token;
        removers.push(Box::new(move || { let _ = popup_webview.remove_NewWindowRequested(popup_token); }));

        let process_lease = lease.clone();
        let id = app_id.to_owned(); let failure = events.failed.clone(); let process_navigation_state = events.navigation_state.clone(); let retry = Rc::new(Cell::new(false)); let retry_state = retry.clone(); let failed_webview = webview.clone();
        webview.add_ProcessFailed(&ProcessFailedEventHandler::create(Box::new(move |_sender, _args| {
            if !process_lease.is_live() { return Ok(()); }
            let retrying_again = retry_state.replace(true);
            if !retrying_again {
                failed_webview.Reload()?;
            } else {
                if let Some(callback) = failure.as_ref() {
                    callback(&id, "The web app stopped responding. Close and reopen it to try again.".to_owned());
                }
                if let Some(callback) = process_navigation_state.as_ref() {
                    callback(&id, AppNavigationState::Failed);
                }
            }
            Ok(())
        })), &mut token)?;
        let failed_webview = webview.clone(); let failed_token = token;
        removers.push(Box::new(move || { let _ = failed_webview.remove_ProcessFailed(failed_token); }));

        if !lease.is_live() { return Err(Error::from(windows::Win32::Foundation::E_ABORT)); }
        let initial_url = wide(origin.as_str());
        let result=webview.Navigate(PCWSTR::from_raw(initial_url.as_ptr()));
        if let Some(trace)=&trace {trace.result("webapp_initial_navigate_result",&result);}
        result?;
        Ok(WebAppView { controller, webview, trace, lease, remove_handlers: std::mem::take(&mut removers.0), sleep, _spoiler: spoiler_reg })
    }
}

/// A hidden app is suspended once it has been hidden for `after`, unless it is already suspended
/// or still playing audio. Pure.
pub(crate) fn web_app_suspend_due(
    hidden_for: Option<Duration>,
    suspended: bool,
    playing_audio: bool,
    after: Duration,
) -> bool {
    !suspended && !playing_audio && hidden_for.is_some_and(|hidden| hidden >= after)
}

fn wide(value: &str) -> Vec<u16> { value.encode_utf16().chain(std::iter::once(0)).collect() }

fn read_icon_stream(stream: IStream) -> Option<Vec<u8>> {
    let mut stat = windows::Win32::System::Com::STATSTG::default();
    unsafe { stream.Stat(&mut stat, windows::Win32::System::Com::STATFLAG_NONAME).ok()?; }
    let size = usize::try_from(stat.cbSize).ok()?;
    if size == 0 || size > 4 * 1024 * 1024 { return None; }
    let mut bytes = vec![0; size]; let mut read = 0u32;
    unsafe { stream.Read(bytes.as_mut_ptr().cast(), size as u32, Some(&mut read)).ok().ok()?; }
    bytes.truncate(read as usize);
    Some(bytes)
}

pub const MAX_APP_URL_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NavigationPolicy {
    Allow,
    OpenInTab,
    Block,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AppUrlError {
    TooLong,
    Invalid,
    UnsupportedScheme,
    Credentials,
    MissingHost,
}

pub fn validate_app_url(input: &str) -> std::result::Result<Url, AppUrlError> {
    if input.len() > MAX_APP_URL_BYTES {
        return Err(AppUrlError::TooLong);
    }
    let url = Url::parse(input).map_err(|_| AppUrlError::Invalid)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(AppUrlError::UnsupportedScheme);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(AppUrlError::Credentials);
    }
    if url.host_str().is_none() {
        return Err(AppUrlError::MissingHost);
    }
    Ok(url)
}

const AUTH_REDIRECT_HOSTS: &[&str] = &[
    "accounts.google.com",
    "login.microsoftonline.com",
    "appleid.apple.com",
    "auth.openai.com",
];

pub fn navigation_policy(app_origin_url: &Url, target_url: &Url) -> NavigationPolicy {
    if !matches!(target_url.scheme(), "http" | "https") || target_url.host_str().is_none() {
        return NavigationPolicy::Block;
    }
    let Some(app_host) = app_origin_url.host_str() else {
        return NavigationPolicy::Block;
    };
    let Some(target_host) = target_url.host_str() else {
        return NavigationPolicy::Block;
    };
    if same_registrable_domain(app_host, target_host)
        || AUTH_REDIRECT_HOSTS.iter().any(|allowed| {
            target_host.eq_ignore_ascii_case(allowed)
                || target_host
                    .to_ascii_lowercase()
                    .strip_suffix(allowed)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        })
    {
        NavigationPolicy::Allow
    } else {
        NavigationPolicy::OpenInTab
    }
}

/// Whether a window that a web panel's page, or any iframe in it, asks for opens as a tab: an
/// http(s) target and a user gesture. A panel has no popup permission to grant, so a
/// script-opened window (`setInterval(()=>open(..))`) never opens one, as in a normal tab
/// without a stored Allow.
pub fn web_app_window_opens(url: &Url, user_initiated: bool) -> bool {
    user_initiated && matches!(url.scheme(), "http" | "https")
}

/// Shortest gap between two tabs a web panel's page opens by navigating off its site without a
/// user gesture (script or redirect). A user gesture always opens one.
pub const SCRIPT_TAB_INTERVAL: Duration = Duration::from_secs(5);

/// One web panel's budget for tabs opened by leaving navigations without a user gesture: a page
/// looping `location = elsewhere` gets one tab per [`SCRIPT_TAB_INTERVAL`], not a flood.
#[derive(Default)]
pub struct ScriptTabBudget {
    last: Cell<Option<Instant>>,
}

impl ScriptTabBudget {
    /// Whether this leaving navigation may open a tab now (and, without a gesture, spends it).
    pub fn allow(&self, user_initiated: bool, now: Instant) -> bool {
        if user_initiated {
            return true;
        }
        if self
            .last
            .get()
            .is_some_and(|last| now.saturating_duration_since(last) < SCRIPT_TAB_INTERVAL)
        {
            return false;
        }
        self.last.set(Some(now));
        true
    }
}

fn same_registrable_domain(left: &str, right: &str) -> bool {
    match (psl::domain_str(left), psl::domain_str(right)) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        _ => left.eq_ignore_ascii_case(right),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_app_suspend_records_only_success_for_the_current_live_hidden_document() {
        let sleep = WebAppSleep::default();
        let hidden = Instant::now();
        sleep.set_visible(false, hidden);
        sleep.document.borrow_mut().started(1);
        sleep.document.borrow_mut().completed(1, true);
        let stamp = sleep.stamp().unwrap();

        sleep.pending.set(true);
        assert!(!sleep.complete(stamp, true, false));
        assert!(!sleep.pending.get());
        assert!(!sleep.suspended.get());

        sleep.pending.set(true);
        sleep.set_visible(true, hidden);
        sleep.set_visible(false, hidden);
        assert!(!sleep.complete(stamp, true, true));
        assert!(!sleep.suspended.get());

        let stamp = sleep.stamp().unwrap();
        sleep.pending.set(true);
        sleep.document.borrow_mut().started(2);
        sleep.document.borrow_mut().completed(2, true);
        assert!(!sleep.complete(stamp, true, true));
        assert!(!sleep.suspended.get());

        let stamp = sleep.stamp().unwrap();
        sleep.pending.set(true);
        assert!(!sleep.complete(stamp, false, true));
        assert!(!sleep.suspended.get());
        sleep.pending.set(true);
        assert!(sleep.complete(stamp, true, true));
        assert!(sleep.suspended.get());
        assert!(!sleep.pending.get());
    }

    #[test]
    fn suspend_is_due_only_for_hidden_silent_awake_apps_past_the_delay() {
        let after = Duration::from_secs(30);
        let secs = |n| Some(Duration::from_secs(n));
        assert!(web_app_suspend_due(secs(30), false, false, after));
        assert!(web_app_suspend_due(secs(300), false, false, after));
        assert!(!web_app_suspend_due(secs(29), false, false, after));
        assert!(!web_app_suspend_due(None, false, false, after));
        assert!(!web_app_suspend_due(secs(300), true, false, after));
        assert!(!web_app_suspend_due(secs(300), false, true, after));
    }

    #[test]
    fn validates_only_http_urls_without_credentials() {
        assert_eq!(
            validate_app_url("https://spotify.com/").unwrap().host_str(),
            Some("spotify.com")
        );
        for input in [
            "file:///secret",
            "javascript:alert(1)",
            "data:text/html,x",
            "https://user:pass@example.com",
            "https://",
        ] {
            assert!(validate_app_url(input).is_err(), "accepted {input}");
        }
    }

    #[test]
    fn validates_length_limit() {
        let too_long = format!("https://example.com/{}", "a".repeat(MAX_APP_URL_BYTES));
        assert!(validate_app_url(&too_long).is_err());
    }

    #[test]
    fn same_registrable_site_and_subdomains_are_allowed() {
        let app = Url::parse("https://open.spotify.com").unwrap();
        for target in [
            "https://spotify.com",
            "https://accounts.spotify.com",
            "https://open.spotify.com/intl",
        ] {
            assert_eq!(
                navigation_policy(&app, &Url::parse(target).unwrap()),
                NavigationPolicy::Allow
            );
        }
    }

    #[test]
    fn cross_site_targets_open_in_browser_tab_and_lookalikes_do_not_match() {
        let app = Url::parse("https://spotify.com").unwrap();
        for target in [
            "https://example.com",
            "https://spotify.com.evil.com",
            "https://evilspotify.com",
        ] {
            assert_eq!(
                navigation_policy(&app, &Url::parse(target).unwrap()),
                NavigationPolicy::OpenInTab
            );
        }
    }

    #[test]
    fn known_auth_redirect_hosts_are_allowed() {
        let app = Url::parse("https://notion.so").unwrap();
        for target in [
            "https://accounts.google.com/signin",
            "https://login.microsoftonline.com/",
            "https://appleid.apple.com/auth",
        ] {
            assert_eq!(
                navigation_policy(&app, &Url::parse(target).unwrap()),
                NavigationPolicy::Allow
            );
        }
    }

    #[test]
    fn non_web_schemes_are_blocked() {
        let app = Url::parse("https://chatgpt.com").unwrap();
        for target in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hi",
            "bowser://settings",
        ] {
            assert_eq!(
                navigation_policy(&app, &Url::parse(target).unwrap()),
                NavigationPolicy::Block
            );
        }
    }
    #[test]
    fn retired_request_ui_callbacks_are_inert_but_existing_download_tracking_is_preserved() {
        let mut gate = CreationGate::default();
        let lease = gate.reserve("1").unwrap().unwrap();
        let delivered = Rc::new(Cell::new(0));
        let count = delivered.clone();
        let downloads: Rc<dyn Fn(crate::downloads::DownloadEvent)> = Rc::new(|_| {});
        let policy: Rc<dyn Fn(&'static str)> = Rc::new(|_| {});
        let events = WebAppEvents {
            navigation_state: Some(Rc::new(move |_, _| count.set(count.get() + 1))),
            download_event: Some(downloads.clone()), policy_event: Some(policy.clone()),
            ..Default::default()
        }.with_lease(lease.clone());
        let callback = events.navigation_state.as_ref().unwrap();
        callback("1", AppNavigationState::Loading);
        assert_eq!(delivered.get(), 1);
        gate.remove("1");
        let replacement = gate.reserve("1").unwrap().unwrap();
        callback("1", AppNavigationState::Ready);
        assert_eq!(delivered.get(), 1);
        assert!(replacement.is_live());
        assert!(Rc::ptr_eq(events.download_event.as_ref().unwrap(), &downloads));
        assert!(Rc::ptr_eq(events.policy_event.as_ref().unwrap(), &policy));
    }

    #[test]
    fn lease_does_not_retain_host_or_gate_and_hidden_ready_app_remains_live() {
        let mut gate = CreationGate::default();
        let lease = gate.reserve("A").unwrap().unwrap();
        assert!(gate.commit("A", &lease));
        let b = gate.reserve("B").unwrap().unwrap();
        assert!(gate.commit("B", &b));
        assert!(lease.is_live()); // switching does not retire A or discard its session/form state.
        gate.close();
        assert!(!lease.is_live() && !b.is_live());
    }

    /// The body of the handler installed by `add_<event>` in this file, up to its remover.
    fn handler_source(event: &str) -> &'static str {
        let source = include_str!("web_app.rs");
        let start = source.find(&format!("webview.add_{event}(")).expect("handler installed");
        let end = start + source[start..].find(&format!("remove_{event}(")).expect("handler removed");
        &source[start..end]
    }

    #[test]
    fn a_web_panel_window_opens_only_for_a_gesture_and_a_web_address() {
        let web = Url::parse("https://example.org/?x").unwrap();
        assert!(web_app_window_opens(&web, true));
        assert!(!web_app_window_opens(&web, false), "script-opened windows never open a tab");
        assert!(!web_app_window_opens(&Url::parse("mailto:a@b.example").unwrap(), true));
        let budget = ScriptTabBudget::default();
        let start = Instant::now();
        assert!(budget.allow(false, start), "the first script navigation still opens");
        for step in 1..50 {
            assert!(!budget.allow(false, start + Duration::from_millis(step * 100)), "flood held back");
        }
        assert!(budget.allow(true, start + Duration::from_secs(1)), "a gesture always opens");
        assert!(budget.allow(false, start + SCRIPT_TAB_INTERVAL));
    }

    #[test]
    fn a_web_panel_opens_tabs_only_on_a_user_gesture_or_slowly() {
        // window.open from a timer (no click) must not open a tab: the handler has to ask.
        let popup = handler_source("NewWindowRequested");
        assert!(popup.contains("IsUserInitiated"), "NewWindowRequested never reads IsUserInitiated");
        assert!(popup.contains("web_app_window_opens("), "NewWindowRequested must use the tested decision");
        // A script-driven move off the app's site opens a tab at most once per interval.
        let navigation = handler_source("NavigationStarting");
        assert!(navigation.contains("IsUserInitiated") && navigation.contains("script_tabs.allow("),
            "NavigationStarting opens a tab for every cancelled script navigation");
    }

}

#[cfg(test)]
#[path = "web_app_lifecycle_live.rs"]
mod lifecycle_live;
