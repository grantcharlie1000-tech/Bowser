use super::{engine, model::Model};
use crate::{
    history_retention, internal_page,
    performance::LaunchOptions,
    productivity,
    profile::{self, GuestSession, Profile},
    reader,
    session::{self, SessionStore, SessionWriter},
    settings::{self, Settings},
    site_prefs::SitePrefsStore,
    site_prefs::{self, ZoomStep},
    spoiler, start_page,
    tabs::TabId,
    theme,
    workspaces::WorkspaceSet,
};
use glib::Propagation;
use gtk::{
    Orientation::{Horizontal, Vertical},
    gdk,
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
    path::Path,
    rc::Rc,
    time::Duration,
};
use url::Url;
use webkit6::{LoadEvent, NetworkSession, WebView, gio, glib, gtk, prelude::*};

mod autofill;
mod commands;
mod controls;
mod dialogs;
mod dock;
mod downloads;
mod ocr;
mod organizers;
mod pages;
mod panels;
mod popup;
mod preferences;
mod privacy;
mod update_ui;

struct Shared {
    ui: Option<super::ui::Context>,
    engines: RefCell<crate::search_engines::EngineStore>,
    bookmarks: RefCell<crate::bookmarks::BookmarkStore>,
    groups: RefCell<crate::tab_groups::GroupPreferences>,
    profile: Profile,
    settings: RefCell<Settings>,
    sites: RefCell<SitePrefsStore>,
    network: NetworkSession,
    app_sessions: RefCell<HashMap<u32, NetworkSession>>,
    downloads: gtk::StringList,
    download_log: RefCell<crate::downloads::DownloadManager>,
    history_generation: Cell<u64>,
    recent: RefCell<crate::omnibox::History>,
    scanning: Cell<bool>,
    channel: Option<super::updates::Channel>,
    checking: Cell<bool>,
    check_result: Cell<&'static str>,
    restart: Cell<bool>,
    active_downloads: RefCell<HashMap<u64, webkit6::Download>>,
    filters: RefCell<crate::blocker::webkit::Filters>,
    blocker: RefCell<crate::blocker::BlockerState>,
    permissions: RefCell<crate::permissions::PermissionStore>,
    denied: RefCell<crate::permissions::DeniedLog>,
    stats: RefCell<crate::privacy_stats::PrivacyStats>,
    blocked: Cell<u64>,
    protection_result: RefCell<Option<crate::chrome_host::panels::protection::CommandResult>>,
    source_busy: Cell<bool>,
    windows: RefCell<Vec<Rc<Browser>>>,
    _lock: std::fs::File,
}

pub fn run(root: &Path, options: LaunchOptions) -> Result<(), String> {
    let _ = profile::sweep_stale_guests(root);
    let profile = if options.guest {
        Profile::guest_in(root)
    } else {
        profile::startup_profile(root, options.profile.as_deref(), true)
    }
    .map_err(|e| e.to_string())?;
    let _guest = if options.guest {
        Some(GuestSession::start(&profile).map_err(|e| e.to_string())?)
    } else {
        None
    };
    if profile.name().is_some() && !profile.is_guest() {
        super::storage_dir(&profile::profiles_dir(root))?;
        super::storage_dir(profile.root())?;
    }
    let canonical = profile.root().canonicalize().map_err(|e| e.to_string())?;
    let digest = glib::compute_checksum_for_data(
        glib::ChecksumType::Sha256,
        canonical.as_os_str().as_encoded_bytes(),
    )
    .ok_or("Invalid profile")?;
    let app = gtk::Application::builder()
        .application_id(format!("io.github.grantcharlie1000_tech.Bowser.p{digest}"))
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    let channel = super::updates::Channel::installed(&options);
    let mut args = vec![
        "bowser".to_owned(),
        if options.new_window { "new" } else { "open" }.to_owned(),
    ];
    args.extend(
        options
            .open_url
            .into_iter()
            .chain(options.more_urls)
            .map(String::from),
    );
    let state = Rc::new(OnceCell::new());
    let data = state.clone();
    app.connect_command_line(move |app, cmd| {
        let mut args = cmd.arguments().into_iter().skip(1);
        let new = args.next().is_some_and(|s| s == "new");
        let urls = args
            .filter_map(|s| Url::parse(s.to_str()?).ok())
            .filter(|url| {
                engine::web_url(url.as_str()).is_some()
                    || (url.scheme() == "file" && url.to_file_path().is_ok())
            })
            .take(crate::performance::MAX_OPEN_URLS)
            .collect::<Vec<_>>();
        let result = (|| -> Result<(), String> {
            if data.get().is_none() {
                let shared = Shared::new(profile.clone(), channel.clone())?;
                let _ = data.set(shared);
            }
            let shared = data.get().unwrap();
            let current = shared
                .windows
                .borrow()
                .iter()
                .find(|w| w.window.is_active())
                .cloned()
                .or_else(|| shared.windows.borrow().first().cloned());
            if !new && let Some(current) = current {
                current.launch(urls);
                current.window.present();
            } else {
                let initial = shared.windows.borrow().is_empty();
                shared.window(app, urls, None)?;
                if initial && !shared.profile.is_guest() {
                    for slot in session::stale_slots(&shared.profile.session_dir())
                        .into_iter()
                        .take(session::MAX_WINDOW_SLOTS)
                    {
                        if let Err(error) = shared.window(app, vec![], Some(slot)) {
                            eprintln!("Bowser: could not restore a window: {error}");
                        }
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            eprintln!("Bowser: {e}");
            glib::ExitCode::FAILURE
        } else {
            glib::ExitCode::SUCCESS
        }
    });
    let code = app.run_with_args(&args);
    let mut restart = false;
    if let Some(shared) = state.get() {
        restart = shared.restart.get();
        for window in shared.windows.take() {
            window.finish();
        }
        shared
            .download_log
            .borrow_mut()
            .shutdown(glib::real_time() as u64 / 1000);
        productivity::flush_pending_history();
        crate::background_write::flush();
        history_retention::finish_at_exit();
    }
    if restart {
        use std::os::unix::process::CommandExt;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut command = std::process::Command::new(exe);
        if let Some(name) = state.get().and_then(|s| s.profile.name()) {
            command.arg("--profile").arg(name);
        }
        return Err(format!("Cannot restart Bowser: {}", command.exec()));
    }
    if code == glib::ExitCode::SUCCESS {
        Ok(())
    } else {
        Err("The browser could not start".into())
    }
}

impl Shared {
    fn new(profile: Profile, channel: Option<super::updates::Channel>) -> Result<Rc<Self>, String> {
        let lock = std::fs::File::open(profile.root()).map_err(|e| e.to_string())?;
        fs2::FileExt::try_lock_exclusive(&lock)
            .map_err(|_| "This profile is open in another session")?;
        profile::set_active(profile.clone());
        if !profile.is_guest() {
            let _ = profile::remember_last_profile(
                &profile::app_data_dir().unwrap(),
                profile.listed_name(),
            );
        }
        if !profile.is_guest() {
            crate::backup::apply_pending_restore(profile.root(), crate::backup::store::now_secs())
                .map_err(|e| format!("Cannot restore the backup: {e}"))?;
        }
        let settings = Settings::load(&profile.settings_file());
        history_retention::set_current(settings.history_retention);
        history_retention::start_session();
        if !profile.is_guest() {
            history_retention::after_visit(&profile.history_file())
        }
        crate::spoiler_feed::start(
            profile.root(),
            settings.spoiler.enabled && settings.spoiler.feed,
            channel.is_some(),
        );
        let network = engine::session((!profile.is_guest()).then_some(profile.root()))?;
        engine::tracking(&network, settings.tracking_prevention);
        let mut blocker =
            crate::blocker::BlockerState::load(profile.root(), &settings.blocker_allow);
        blocker.apply_settings(&settings);
        let filters = crate::blocker::webkit::Filters::compile(profile.root(), &blocker)?;
        let log = if profile.is_guest() {
            crate::downloads::DownloadManager::in_memory(true)
        } else {
            crate::downloads::DownloadManager::open(&profile.downloads_file())
        };
        let shared = Rc::new(Self {
            ui: crate::chrome_host::ui_mode(std::env::var("BOWSER_UI").ok().as_deref(), true)
                .then(super::ui::Context::new),
            engines: RefCell::new(crate::search_engines::EngineStore::load(
                profile.root(),
                settings.search_engine,
                std::fs::read_to_string(profile.search_provider_file())
                    .ok()
                    .as_deref()
                    .map(str::trim),
            )),
            bookmarks: RefCell::new(
                crate::bookmarks::BookmarkStore::load(profile.root()).unwrap_or_default(),
            ),
            groups: RefCell::new(crate::tab_groups::GroupPreferences::load(
                &profile.tab_groups_file(),
            )),
            download_log: RefCell::new(log),
            filters: RefCell::new(filters),
            blocker: RefCell::new(blocker),
            permissions: RefCell::new(crate::permissions::PermissionStore::load(
                &profile.permissions_file(),
            )),
            denied: RefCell::default(),
            stats: RefCell::new(crate::privacy_stats::PrivacyStats::load(
                &profile.privacy_stats_file(),
            )),
            blocked: Cell::default(),
            source_busy: Cell::default(),
            protection_result: RefCell::default(),
            active_downloads: RefCell::default(),
            sites: RefCell::new(SitePrefsStore::load(&profile.site_prefs_file())),
            profile,
            settings: RefCell::new(settings),
            network,
            app_sessions: RefCell::default(),
            downloads: gtk::StringList::new(&[]),
            recent: RefCell::default(),
            history_generation: Cell::new(0),
            scanning: Cell::new(false),
            channel,
            checking: Cell::new(false),
            check_result: Cell::new("none"),
            restart: Cell::new(false),
            windows: RefCell::new(vec![]),
            _lock: lock,
        });
        shared.connect_downloads();
        shared.schedule_updates();
        shared.watch_theme();
        let css = gtk::CssProvider::new();
        css.load_from_data(include_str!("style.css"));
        gtk::style_context_add_provider_for_display(
            &gdk::Display::default().unwrap(),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        Ok(shared)
    }

    fn window(
        self: &Rc<Self>,
        app: &gtk::Application,
        urls: Vec<Url>,
        slot: Option<String>,
    ) -> Result<(), String> {
        let primary = self.windows.borrow().is_empty();
        let dir = self.profile.session_dir();
        let dir = if primary {
            dir
        } else {
            session::slot_dir(&dir, &slot.unwrap_or_else(session::new_slot_id))
        };
        let (store, offer) = if self.profile.is_guest() {
            (None, None)
        } else {
            let (mut store, offer) =
                SessionStore::open(&dir).ok_or("Could not lock the profile session")?;
            store.begin_run(offer.as_ref());
            (Some(store), offer)
        };
        let writer = store
            .map(SessionWriter::new)
            .transpose()
            .map_err(|e| e.to_string())?;
        let safe = offer.as_ref().is_some_and(|o| o.safe);
        let saved = offer
            .map(|o| o.session)
            .unwrap_or_else(session::Session::empty);
        let workspaces = if primary {
            WorkspaceSet::load(&self.profile.workspaces_file()).map_err(|e| e.to_string())?
        } else {
            None
        };
        let model = Model::restore(&saved, workspaces);
        let browser = Browser::new(app, self.clone(), model, writer, primary);
        self.windows.borrow_mut().push(browser.clone());
        browser.sync();
        browser.window.present();
        if !urls.is_empty() {
            browser.launch(urls)
        } else if safe {
            browser.message("Repeated crash. Press Enter in the address bar to reload this tab.");
            browser.focus_address();
        } else {
            if primary {
                match start_page::startup_plan(&self.settings.borrow().start, false) {
                    start_page::StartupPlan::Homepage(url) => browser.startup(vec![url]),
                    start_page::StartupPlan::Pages(urls) => browser.startup(urls),
                    _ => {}
                }
            }
            browser.show_active();
        }
        Ok(())
    }
}

struct Browser {
    controls: OnceCell<controls::Controls>,
    overlay: gtk::Overlay,
    popup: RefCell<Option<gtk::Overlay>>,
    pages: pages::Pages,
    dock: dock::Dock,
    page_area: gtk::Box,
    viewport: gtk::Box,
    icons: RefCell<HashMap<TabId, Vec<u8>>>,
    blocks: RefCell<HashMap<TabId, u64>>,
    header: gtk::Box,
    address_host: gtk::Overlay,
    tab_host: gtk::Overlay,
    shared: Rc<Shared>,
    window: gtk::ApplicationWindow,
    toolbar: gtk::Box,
    tabs: gtk::Box,
    strip: gtk::ScrolledWindow,
    body: gtk::Box,
    stack: gtk::Stack,
    split: gtk::Paned,
    address: gtk::Entry,
    back: gtk::Button,
    forward: gtk::Button,
    reload: gtk::Button,
    home: gtk::Button,
    find: gtk::SearchEntry,
    status: gtk::Label,
    model: RefCell<Model>,
    views: RefCell<HashMap<TabId, WebView>>,
    labels: RefCell<HashMap<TabId, gtk::Label>>,
    writer: RefCell<Option<SessionWriter>>,
    primary: Cell<bool>,
    dirty: Cell<bool>,
    prompt_open: Cell<bool>,
    selected: RefCell<Vec<TabId>>,
    pending_post: RefCell<Option<String>>,
}

fn button(icon: &str, tip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tip)
        .css_classes(["flat"])
        .build()
}

fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child)
    }
}

impl Browser {
    fn new(
        app: &gtk::Application,
        shared: Rc<Shared>,
        model: Model,
        writer: Option<SessionWriter>,
        primary: bool,
    ) -> Rc<Self> {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .default_width(1160)
            .default_height(780)
            .icon_name("bowser")
            .title("Bowser")
            .build();
        let toolbar = gtk::Box::new(Horizontal, 4);
        toolbar.add_css_class("toolbar");
        let back = button("go-previous-symbolic", "Back (Alt+Left)");
        let forward = button("go-next-symbolic", "Forward (Alt+Right)");
        let reload = button("view-refresh-symbolic", "Reload or stop (Ctrl+R)");
        let address = gtk::Entry::builder()
            .hexpand(true)
            .placeholder_text("Search or enter address")
            .build();
        address.add_css_class("address");
        let tabs = gtk::Box::new(Horizontal, 4);
        tabs.add_css_class("tabs");
        let strip = gtk::ScrolledWindow::builder().child(&tabs).build();
        let stack = gtk::Stack::builder()
            .hexpand(true)
            .vexpand(true)
            .hhomogeneous(false)
            .build();
        let split = gtk::Paned::builder()
            .start_child(&stack)
            .hexpand(true)
            .vexpand(true)
            .build();
        let body = gtk::Box::new(Vertical, 0);
        let page_area = gtk::Box::new(Vertical, 0);
        let viewport = gtk::Box::new(Horizontal, 0);
        viewport.append(&split);
        page_area.append(&viewport);
        body.append(&page_area);
        let status = gtk::Label::builder().visible(false).wrap(true).build();
        status.add_css_class("message");
        let find = gtk::SearchEntry::builder()
            .visible(false)
            .placeholder_text("Find in page")
            .build();
        let root = gtk::Box::new(Vertical, 0);
        let address_host = gtk::Overlay::builder()
            .child(&toolbar)
            .hexpand(true)
            .build();
        let tab_host = gtk::Overlay::builder().child(&strip).build();
        let header = gtk::Box::new(Horizontal, 0);
        header.append(&address_host);
        if shared.ui.is_some() {
            let controls = gtk::WindowControls::new(gtk::PackType::End);
            controls.set_decoration_layout(Some(":minimize,maximize,close"));
            header.append(&controls);
            header.add_css_class("bowser-header");
            window.set_titlebar(Some(&header));
        } else {
            root.append(&header);
        }
        root.append(&find);
        root.append(&status);
        root.append(&body);
        let overlay = gtk::Overlay::builder().child(&root).build();
        window.set_child(Some(&overlay));
        let this = Rc::new(Self {
            shared,
            window,
            controls: OnceCell::new(),
            overlay,
            popup: RefCell::default(),
            pages: pages::Pages::default(),
            dock: Default::default(),
            page_area,
            viewport,
            blocks: RefCell::default(),
            icons: RefCell::default(),
            header,
            address_host,
            tab_host,
            toolbar,
            tabs,
            strip,
            body,
            stack,
            split,
            address,
            back,
            forward,
            reload,
            home: button("go-home-symbolic", "Home (Alt+Home)"),
            find,
            status,
            model: RefCell::new(model),
            views: RefCell::default(),
            labels: RefCell::default(),
            writer: RefCell::new(writer),
            primary: Cell::new(primary),
            dirty: Cell::new(false),
            prompt_open: Cell::default(),
            selected: RefCell::default(),
            pending_post: RefCell::default(),
        });
        this.connect();
        this.connect_controls();
        this.layout();
        this
    }

    fn callback(self: &Rc<Self>, f: impl Fn(&Rc<Self>) + 'static) -> impl Fn() + 'static {
        let weak = Rc::downgrade(self);
        move || {
            if let Some(w) = weak.upgrade() {
                f(&w)
            }
        }
    }

    fn connect(self: &Rc<Self>) {
        self.toolbar.append(&self.back);
        self.toolbar.append(&self.forward);
        self.toolbar.append(&self.reload);
        self.toolbar.append(&self.home);
        self.toolbar.append(&self.address);
        for (control, key) in [
            (&self.back, "back"),
            (&self.forward, "forward"),
            (&self.reload, "reload"),
            (&self.home, "home"),
        ] {
            let cb = self.callback(move |w| w.action(key));
            control.connect_clicked(move |_| cb());
        }
        for (icon, tip, key) in [
            (
                "starred-symbolic",
                "Bookmark this page (Ctrl+D)",
                "bookmark",
            ),
            ("list-add-symbolic", "New tab (Ctrl+T)", "new"),
            (
                "folder-download-symbolic",
                "Downloads (Ctrl+J)",
                "downloads",
            ),
        ] {
            let control = button(icon, tip);
            let cb = self.callback(move |w| w.action(key));
            control.connect_clicked(move |_| cb());
            self.toolbar.append(&control);
        }
        self.toolbar.append(&self.menu());
        self.connect_completion();
        let go = self.callback(|w| w.submit());
        self.address.connect_activate(move |_| go());
        self.find.connect_search_changed(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |entry| {
                if let Some(find) = w.view().and_then(|v| v.find_controller()) {
                    let query = entry.text();
                    if query.is_empty() {
                        find.search_finish()
                    } else {
                        find.search(
                            &query,
                            (webkit6::FindOptions::CASE_INSENSITIVE
                                | webkit6::FindOptions::WRAP_AROUND)
                                .bits(),
                            10000,
                        );
                    }
                }
            }
        ));
        self.find.connect_activate(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |_| {
                if let Some(find) = w.view().and_then(|v| v.find_controller()) {
                    find.search_next()
                }
            }
        ));
        let stop = self.callback(|w| w.end_find());
        self.find.connect_stop_search(move |_| stop());
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, key, _, state| w.key(key, state)
        ));
        self.window.add_controller(keys);
        self.window.connect_close_request(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_| {
                w.shared
                    .windows
                    .borrow_mut()
                    .retain(|other| !Rc::ptr_eq(other, &w));
                // Keep the main session lock and save the last window that stays open.
                if w.primary.get()
                    && let Some(next) = w.shared.windows.borrow().first()
                {
                    next.writer.swap(&w.writer);
                    next.primary.set(true);
                    w.primary.set(false);
                    next.changed();
                }
                w.finish();
                Propagation::Proceed
            }
        ));
    }

    fn layout(&self) {
        let settings = self.shared.settings.borrow();
        self.home.set_visible(settings.show_home_button);
        let vertical = matches!(
            settings.tab_layout,
            settings::TabLayout::Vertical | settings::TabLayout::VerticalRight
        );
        let orientation = if vertical { Vertical } else { Horizontal };
        self.tabs.set_orientation(orientation);
        self.layout_controls();
        self.tabs.set_halign(if vertical {
            gtk::Align::Fill
        } else {
            gtk::Align::Start
        });
        self.body
            .set_orientation(if vertical { Horizontal } else { Vertical });
        // A tab button expands inside its row, but the strip must not share the page's space.
        self.tab_host.set_hexpand(!vertical);
        self.tab_host.set_vexpand(vertical);
        self.strip.set_policy(
            if vertical {
                gtk::PolicyType::Never
            } else {
                gtk::PolicyType::Automatic
            },
            if vertical {
                gtk::PolicyType::Automatic
            } else {
                gtk::PolicyType::Never
            },
        );
        self.tab_host.set_size_request(
            if vertical {
                i32::from(settings.sidebar_width)
            } else {
                -1
            },
            if vertical { -1 } else { 40 },
        );
        self.strip.set_min_content_width(if vertical {
            i32::from(settings.sidebar_width)
        } else {
            -1
        });
        self.strip
            .set_min_content_height(if vertical { -1 } else { 46 });
        if self.tab_host.parent().is_none() {
            self.body.prepend(&self.tab_host)
        }
        if matches!(
            settings.tab_layout,
            settings::TabLayout::VerticalRight | settings::TabLayout::TabsBottom
        ) {
            self.body
                .reorder_child_after(&self.tab_host, Some(&self.page_area));
        } else {
            self.body
                .reorder_child_after(&self.tab_host, None::<&gtk::Widget>);
        }
    }

    fn active(&self) -> TabId {
        self.model.borrow().tabs.active()
    }
    fn view(&self) -> Option<WebView> {
        self.views.borrow().get(&self.active()).cloned()
    }
    fn private(&self, id: TabId) -> bool {
        self.model.borrow().private.contains(&id)
    }
    fn url(&self) -> String {
        self.model
            .borrow()
            .tabs
            .get(self.active())
            .and_then(|t| t.url.clone())
            .unwrap_or_default()
    }

    fn finish(&self) {
        if let Some(writer) = self.writer.take() {
            if self.primary.get() {
                writer.finish(Some(self.snapshot()))
            } else {
                writer.discard()
            }
        }
    }

    fn snapshot(&self) -> session::Session {
        let (session, spaces) = self.model.borrow().snapshot();
        if self.primary.get()
            && let Err(e) = spaces.save(&self.shared.profile.workspaces_file())
        {
            self.message(&format!("Cannot save workspaces: {e}"));
        }
        session
    }

    fn changed(self: &Rc<Self>) {
        self.refresh_controls();
        if self.writer.borrow().is_none() || self.dirty.replace(true) {
            return;
        }
        glib::timeout_add_local_once(
            Duration::from_millis(700),
            self.callback(|w| {
                w.dirty.set(false);
                if let Some(writer) = w.writer.borrow().as_ref() {
                    writer.save(w.snapshot())
                }
            }),
        );
    }

    fn message(&self, text: &str) {
        self.status.set_label(text);
        self.status.set_visible(!text.is_empty())
    }

    fn focus_address(&self) {
        if self.focus_controls() {
            return;
        }
        self.address.grab_focus();
        self.address.select_region(0, -1);
    }

    fn launch(self: &Rc<Self>, urls: Vec<Url>) {
        for url in urls {
            if !self.url().is_empty() || self.private(self.active()) {
                self.new_tab(false)
            }
            self.navigate(url);
        }
    }

    fn startup(self: &Rc<Self>, urls: Vec<Url>) {
        use start_page::StartupOpen;
        let open = self
            .model
            .borrow()
            .tabs
            .iter()
            .map(|t| t.url.clone())
            .collect::<Vec<_>>();
        let plan = start_page::startup_opens(&urls, &open, open.len() == 1 && open[0].is_none());
        let mut model = self.model.borrow_mut();
        let mut ids = model.tabs.iter().map(|t| t.id).collect::<Vec<_>>();
        let mut first = None;
        for (url, target) in urls.iter().zip(plan) {
            let id = match target {
                StartupOpen::Existing(index) => ids[index],
                StartupOpen::FirstTab => ids[0],
                StartupOpen::NewTab => {
                    let id = model.add(false, false);
                    ids.push(id);
                    id
                }
            };
            model.tabs.set_url(id, Some(url.as_str()));
            first.get_or_insert(id);
        }
        if let Some(id) = first {
            model.select(id)
        }
        drop(model);
        self.sync();
        self.changed();
    }

    fn new_tab(self: &Rc<Self>, private: bool) {
        self.model
            .borrow_mut()
            .add(private, self.shared.settings.borrow().new_tab_beside_active);
        self.switch();
    }

    fn select(self: &Rc<Self>, id: TabId) {
        self.model.borrow_mut().select(id);
        self.switch();
    }

    fn close(self: &Rc<Self>, id: TabId) {
        self.unsplit();
        self.remove_view(id);
        self.model.borrow_mut().close(id);
        self.switch();
    }

    fn switch(self: &Rc<Self>) {
        self.selected.borrow_mut().clear();
        self.message("");
        if self.private(self.active()) {
            self.address.set_completion(None::<&gtk::EntryCompletion>)
        }
        self.end_find();
        self.sync();
        self.show_active();
        self.changed();
    }

    fn sync(self: &Rc<Self>) {
        clear(&self.tabs);
        self.labels.borrow_mut().clear();
        let model = self.model.borrow();
        let vertical = self.tabs.orientation() == Vertical;
        for id in model.visible() {
            let item = gtk::Box::new(Horizontal, 0);
            item.add_css_class("tab");
            if model.private.contains(&id) {
                item.add_css_class("private")
            }
            if model.tabs.active() == id {
                item.add_css_class("selected")
            }
            let label = gtk::Label::builder()
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .width_chars(if vertical { 16 } else { 13 })
                .max_width_chars(20)
                .xalign(0.0)
                .build();
            self.labels.borrow_mut().insert(id, label.clone());
            let tab = gtk::Button::builder()
                .child(&label)
                .hexpand(true)
                .css_classes(["flat"])
                .build();
            let select = self.callback(move |w| w.select(id));
            tab.connect_clicked(move |_| select());
            let close = button("window-close-symbolic", "Close tab");
            let cb = self.callback(move |w| w.close(id));
            close.connect_clicked(move |_| cb());
            item.append(&tab);
            item.append(&close);
            let middle = gtk::GestureClick::builder().button(2).build();
            let cb = self.callback(move |w| w.close(id));
            middle.connect_released(move |_, _, _, _| cb());
            item.add_controller(middle);
            let drag = gtk::DragSource::builder()
                .actions(gdk::DragAction::MOVE)
                .build();
            drag.set_content(Some(&gdk::ContentProvider::for_value(&id.0.to_value())));
            item.add_controller(drag);
            let target = gtk::DropTarget::new(u32::static_type(), gdk::DragAction::MOVE);
            target.connect_drop(glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[upgrade_or]
                false,
                move |_, value, _, _| {
                    let Ok(from) = value.get::<u32>() else {
                        return false;
                    };
                    let mut m = w.model.borrow_mut();
                    let Some(to) = m.tabs.index_of(id) else {
                        return false;
                    };
                    if !m.visible().contains(&TabId(from)) || !m.tabs.move_tab(TabId(from), to) {
                        return false;
                    }
                    drop(m);
                    w.sync();
                    w.changed();
                    true
                }
            ));
            item.add_controller(target);
            self.tabs.append(&item);
            self.update(id, true);
        }
    }

    fn update(&self, id: TabId, force: bool) {
        self.refresh_controls();
        let model = self.model.borrow();
        let Some(tab) = model.tabs.get(id) else {
            return;
        };
        let url = tab.url.as_deref().unwrap_or_default();
        let title = if !tab.title.is_empty() {
            &tab.title
        } else if !url.is_empty() {
            url
        } else {
            "New tab"
        };
        let prefix = if model.private.contains(&id) {
            "Private · "
        } else if tab.pinned {
            "Pinned · "
        } else {
            ""
        };
        if let Some(label) = self.labels.borrow().get(&id) {
            label.set_label(&format!("{prefix}{title}"));
            label.set_tooltip_text(Some(title));
        }
        if model.tabs.active() != id {
            return;
        }
        self.window.set_title(Some(&format!(
            "{prefix}{title} — Bowser{}{}",
            self.shared.profile.title_suffix(),
            profile::dev_title_suffix()
        )));
        let view = self.view();
        self.address
            .set_progress_fraction(if self.shared.settings.borrow().show_load_progress {
                view.as_ref()
                    .filter(|v| v.is_loading())
                    .map(|v| v.estimated_load_progress())
                    .unwrap_or_default()
            } else {
                0.0
            });
        self.back
            .set_sensitive(view.as_ref().is_some_and(|v| v.can_go_back()));
        self.forward
            .set_sensitive(view.as_ref().is_some_and(|v| v.can_go_forward()));
        self.reload
            .set_icon_name(if view.as_ref().is_some_and(|v| v.is_loading()) {
                "process-stop-symbolic"
            } else {
                "view-refresh-symbolic"
            });
        let editing = gtk::prelude::GtkWindowExt::focus(&self.window)
            .is_some_and(|f| f.is_ancestor(&self.address));
        if force || !editing {
            self.address.set_text(url)
        }
        let icon = if model.private.contains(&id) {
            "view-conceal-symbolic"
        } else if url.starts_with("https://")
            && view.as_ref().is_some_and(|v| {
                v.uri().as_deref() == Some(url)
                    && !v.is_loading()
                    && v.tls_info().is_some_and(|(_, errors)| errors.is_empty())
            })
        {
            "changes-prevent-symbolic"
        } else {
            "dialog-information-symbolic"
        };
        self.address
            .set_icon_from_icon_name(gtk::EntryIconPosition::Primary, Some(icon));
    }

    fn submit(self: &Rc<Self>) {
        self.submit_text(&self.address.text(), Default::default())
    }

    fn navigate(self: &Rc<Self>, url: Url) {
        self.hide_suggestions();
        self.message("");
        if internal_page::is_internal(&url) && self.private(self.active()) {
            self.new_tab(false)
        }
        let id = self.active();
        self.model.borrow_mut().tabs.set_url(id, Some(url.as_str()));
        if internal_page::is_internal(&url) {
            self.remove_view(id);
            self.show_active();
        } else if let Some(view) = self.view() {
            view.grab_focus();
            if let Some(manager) = view.user_content_manager() {
                self.shared
                    .configure_site(&manager, self.private(id), url.as_str());
            }
            if let Some(form) = self.pending_post.take() {
                view.load_html(&form, None)
            } else {
                view.load_uri(url.as_str());
            }
        } else {
            self.show_active()
        }
        self.update(id, true);
        self.changed();
    }

    fn remove_view(&self, id: TabId) {
        self.icons.borrow_mut().remove(&id);
        self.blocks.borrow_mut().remove(&id);
        let view = self.views.borrow_mut().remove(&id);
        if let Some(view) = view {
            if self.split.end_child().as_ref() == Some(view.upcast_ref()) {
                self.split.set_end_child(None::<&gtk::Widget>);
            } else {
                self.stack.remove(&view)
            }
            view.stop_loading();
        }
    }

    fn unsplit(&self) {
        if let Some(child) = self.split.end_child() {
            self.split.set_end_child(None::<&gtk::Widget>);
            self.stack.add_child(&child);
        }
        self.model.borrow_mut().split = None;
    }

    fn show_active(self: &Rc<Self>) {
        let id = self.active();
        let pair = self.model.borrow().split;
        if let Some((a, b)) = pair
            && let Some(left) = self.ensure_view(a)
            && let Some(right) = self.ensure_view(b)
        {
            if self.split.end_child().is_none() {
                self.stack.remove(&right);
                self.split.set_end_child(Some(&right));
                self.split.set_position(self.window.width().max(800) / 2);
            }
            self.stack.set_visible_child(&left);
            if id == a {
                left.grab_focus();
            } else {
                right.grab_focus();
            }
        } else {
            self.unsplit();
            if let Some(view) = self.ensure_view(id) {
                self.stack.set_visible_child(&view);
                view.grab_focus();
            } else {
                if let Some(old) = self.stack.child_by_name("internal") {
                    self.stack.remove(&old)
                }
                let url = self.url();
                let page = internal_page::parse_input(&url);
                self.model
                    .borrow_mut()
                    .tabs
                    .set_title(id, page.map(|p| p.title()).unwrap_or_default());
                let panel = self.internal_page(page);
                self.stack.add_named(&panel, Some("internal"));
                self.stack.set_visible_child(&panel);
                if page.is_none() {
                    self.focus_address();
                } else if panel.is::<WebView>() {
                    panel.grab_focus();
                }
            }
        }
        self.update(id, true);
    }

    fn ensure_view(self: &Rc<Self>, id: TabId) -> Option<WebView> {
        if let Some(view) = self.views.borrow().get(&id) {
            return Some(view.clone());
        }
        let url = self.model.borrow().tabs.get(id)?.url.clone()?;
        if internal_page::parse_input(&url).is_some() {
            return None;
        }
        let private = self.private(id);
        let network = if private {
            let existing = self
                .views
                .borrow()
                .iter()
                .find(|(id, _)| self.private(**id))
                .and_then(|(_, v)| v.network_session());
            existing.unwrap_or_else(|| {
                let session = engine::session(None).expect("ephemeral session");
                engine::tracking(&session, settings::TrackingLevel::Strict);
                session.connect_download_started(|_, d| d.cancel());
                session
            })
        } else {
            self.shared.network.clone()
        };
        let content = webkit6::UserContentManager::new();
        self.shared.configure_content(&content, private);
        self.shared.configure_site(&content, private, &url);
        let view = WebView::builder()
            .network_session(&network)
            .user_content_manager(&content)
            .hexpand(true)
            .vexpand(true)
            .build();
        self.apply_page_preferences(id, &view);
        if let Some(settings) = WebViewExt::settings(&view) {
            settings.set_enable_developer_extras(true);
            settings.set_enable_fullscreen(true);
            settings.set_enable_media_stream(true);
            settings.set_enable_webrtc(true);
            settings.set_javascript_can_open_windows_automatically(
                !private && !self.shared.profile.is_guest(),
            );
            settings.set_allow_file_access_from_file_urls(false);
            settings.set_allow_universal_access_from_file_urls(false);
        }
        let weak = Rc::downgrade(self);
        self.permissions(id, &view);
        self.observe_blocks(id, &view);
        if !private && !self.shared.profile.is_guest() {
            self.connect_forms(id, &content, &view)
        }
        view.connect_favicon_notify(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |v| {
                let icon = v
                    .favicon()
                    .and_then(|texture| gdk::pixbuf_get_from_texture(&texture))
                    .and_then(|image| {
                        image.scale_simple(32, 32, gtk::gdk_pixbuf::InterpType::Bilinear)
                    })
                    .and_then(|image| image.save_to_bufferv("png", &[]).ok());
                if let Some(bytes) = icon {
                    if !private
                        && !w.shared.profile.is_guest()
                        && let Some(url) = v.uri().as_deref().and_then(engine::web_url)
                        && let Some(host) = url.host_str()
                    {
                        crate::favicon::remember_in_background(host, bytes.clone());
                    }
                    w.icons.borrow_mut().insert(id, bytes);
                } else {
                    w.icons.borrow_mut().remove(&id);
                }
                w.refresh_controls();
            }
        ));
        engine::restrict(
            &view,
            url.starts_with("file:").then(|| url.clone()),
            move |v, url, gesture| {
                if let Some(w) = weak.upgrade() {
                    if !gesture && !w.popup_allowed(id, v) {
                        return;
                    }
                    w.new_tab(private);
                    w.navigate(url)
                }
            },
        );
        let failed = Rc::new(Cell::new(false));
        view.connect_load_changed(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[strong]
            failed,
            move |view, event| {
                if w.views.borrow().get(&id) != Some(view) {
                    return;
                }
                if event == LoadEvent::Started {
                    w.blocks.borrow_mut().remove(&id);
                    failed.set(false)
                }
                if event == LoadEvent::Committed || event == LoadEvent::Finished {
                    w.page_changed(id, view);
                    if let Some(uri) = view.uri() {
                        let default = w.shared.settings.borrow().default_zoom;
                        let zoom = if private {
                            default
                        } else {
                            w.shared.sites.borrow().zoom_for_uri(&uri, default)
                        };
                        if event == LoadEvent::Committed {
                            view.set_zoom_level(site_prefs::factor_of_percent(zoom))
                        }
                        if event == LoadEvent::Finished
                            && !failed.get()
                            && !private
                            && !w.shared.profile.is_guest()
                            && w.shared.profile.history_enabled()
                            && let Some(url) =
                                engine::web_url(&uri).and_then(|u| session::persistable_url(&u))
                        {
                            // WebKit can notify the title after the load finishes.
                            let generation = w.shared.history_generation.get();
                            glib::timeout_add_local_once(
                                Duration::from_millis(100),
                                w.callback(move |w| {
                                    if generation != w.shared.history_generation.get()
                                        || !w.shared.profile.history_enabled()
                                    {
                                        return;
                                    }
                                    let title = w
                                        .model
                                        .borrow()
                                        .tabs
                                        .get(id)
                                        .filter(|t| t.url.as_deref() == Some(&uri))
                                        .map(|t| t.title.clone())
                                        .unwrap_or_default();
                                    w.shared.recent.borrow_mut().record(url.as_str(), &title);
                                    history_retention::after_visit(
                                        &w.shared.profile.history_file(),
                                    );
                                    if let Err(e) = productivity::add_history_entry(
                                        &w.shared.profile.history_file(),
                                        &url,
                                        &title,
                                    ) {
                                        w.message(&format!("Cannot save history: {e}"));
                                    }
                                }),
                            );
                        }
                    }
                }
                w.update(id, false);
            }
        ));
        view.connect_title_notify(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |v| w.page_changed(id, v)
        ));
        view.connect_uri_notify(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |v| {
                if let Some(manager) = v.user_content_manager() {
                    w.shared
                        .configure_site(&manager, private, &v.uri().unwrap_or_default())
                }
                if !v.is_loading() {
                    w.page_changed(id, v)
                }
            }
        ));
        view.connect_estimated_load_progress_notify(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |view| {
                if w.active() == id
                    && w.shared.settings.borrow().show_load_progress
                    && view.is_loading()
                {
                    w.address
                        .set_progress_fraction(view.estimated_load_progress());
                }
            }
        ));
        view.connect_is_loading_notify(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |_| w.update(id, false)
        ));
        view.connect_load_failed(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            false,
            move |v, _, _, error| {
                if w.views.borrow().get(&id) != Some(v) {
                    return true;
                }
                failed.set(true);
                if id == w.active() && !error.matches(webkit6::NetworkError::Cancelled) {
                    w.message(&error.to_string())
                }
                false
            }
        ));
        view.connect_web_process_terminated(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |_, _| {
                if id == w.active() {
                    w.message("Page stopped. Press Ctrl+R to reload.")
                }
            }
        ));
        view.connect_has_focus_notify(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |v| {
                if v.has_focus() && w.active() != id && w.model.borrow().split.is_some() {
                    w.model.borrow_mut().select(id);
                    w.sync();
                    w.changed();
                }
            }
        ));
        view.connect_enter_fullscreen(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            true,
            move |_| {
                if id != w.active() {
                    return true;
                }
                w.fullscreen(true);
                false
            }
        ));
        view.connect_leave_fullscreen(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            false,
            move |_| {
                w.fullscreen(false);
                false
            }
        ));
        self.views.borrow_mut().insert(id, view.clone());
        self.stack.add_child(&view);
        if let Some(form) = self.pending_post.take() {
            view.load_html(&form, None)
        } else {
            view.load_uri(&url);
        }
        Some(view)
    }

    fn page_changed(self: &Rc<Self>, id: TabId, view: &WebView) {
        if self.views.borrow().get(&id) != Some(view) {
            return;
        }
        let Some(uri) = view.uri() else { return };
        let title = spoiler::protected_title(
            self.shared.settings.borrow().spoiler.enabled,
            view.title().as_deref().unwrap_or_default(),
            Some(&uri),
        );
        {
            let mut model = self.model.borrow_mut();
            model.tabs.set_url(id, Some(&uri));
            model.tabs.set_title(id, &title);
        }
        self.update(id, false);
        self.changed();
    }

    fn fullscreen(&self, on: bool) {
        self.header.set_visible(!on);
        self.tab_host.set_visible(!on);
        if on {
            self.window.fullscreen()
        } else {
            self.window.unfullscreen()
        }
    }

    fn end_find(&self) {
        if !self.find.is_visible() {
            return;
        }
        for view in self.views.borrow().values() {
            if let Some(find) = view.find_controller() {
                find.search_finish()
            }
        }
        self.find.set_text("");
        self.find.set_visible(false);
    }

    fn zoom(&self, step: ZoomStep) {
        if let Some(view) = self.view() {
            let default = self.shared.settings.borrow().default_zoom;
            let percent =
                step.apply_with_default(site_prefs::percent_of_factor(view.zoom_level()), default);
            view.set_zoom_level(site_prefs::factor_of_percent(percent));
            if !self.private(self.active())
                && let Some(origin) = site_prefs::origin_of(&self.url())
            {
                let _ = self.shared.sites.borrow_mut().set_zoom_deferred(
                    &origin,
                    Some(percent),
                    default,
                );
            }
        }
    }

    fn action(self: &Rc<Self>, key: &str) {
        self.refresh_controls();
        let id = self.active();
        let view = self.view();
        match key {
            "new" | "private" => self.new_tab(key == "private"),
            "window" => {
                if let Some(app) = self.window.application() {
                    if let Err(e) = self.shared.window(&app, vec![], None) {
                        self.message(&e)
                    }
                }
            }
            "close" => self.close(id),
            "undo" => {
                let url = self.model.borrow_mut().reopen();
                if let Some(url) = url.and_then(|s| Url::parse(&s).ok()) {
                    self.new_tab(false);
                    self.navigate(url)
                }
            }
            "pin" => {
                let pinned = self.model.borrow().tabs.get(id).unwrap().pinned;
                self.model.borrow_mut().tabs.set_pinned(id, !pinned);
                self.sync();
                self.changed();
            }
            "split" => {
                let visible = self.model.borrow().visible();
                if self.model.borrow().split.is_some() {
                    self.unsplit();
                    self.show_active()
                } else if view.is_some()
                    && let Some(other) = visible
                        .into_iter()
                        .find(|&t| t != id && self.ensure_view(t).is_some())
                {
                    self.model.borrow_mut().split = Some((id, other));
                    self.show_active();
                } else {
                    self.message("Open two pages in this workspace to split the view.")
                }
                self.changed();
            }
            "layout" => {
                self.change_setting(|s| {
                    s.tab_layout = if s.tab_layout == settings::TabLayout::Vertical {
                        settings::TabLayout::ToolbarTop
                    } else {
                        settings::TabLayout::Vertical
                    }
                });
            }
            "fullscreen" => self.fullscreen(!self.window.is_fullscreen()),
            "settings" | "history" | "downloads" => {
                let url = Url::parse(&format!("bowser://{key}")).unwrap();
                let existing = self
                    .model
                    .borrow()
                    .tabs
                    .iter()
                    .find(|t| t.url.as_deref() == Some(url.as_str()))
                    .map(|t| t.id);
                if let Some(id) = existing {
                    self.select(id)
                } else {
                    if !self.url().is_empty() {
                        self.new_tab(false)
                    }
                    self.navigate(url);
                }
            }
            "bookmark" if self.shared.ui.is_some() => self.address_dialog(false),
            "bookmark" => {
                if let Some(url) = engine::web_url(&self.url()) {
                    let title = self.model.borrow().tabs.get(id).unwrap().title.clone();
                    match productivity::add_bookmark(
                        &self.shared.profile.bookmarks_file(),
                        url.as_str(),
                        &title,
                    ) {
                        Ok(()) => {
                            if let Ok(store) =
                                crate::bookmarks::BookmarkStore::load(self.shared.profile.root())
                            {
                                self.shared.bookmarks.replace(store);
                            }
                            self.message("Bookmark saved")
                        }
                        Err(e) => self.message(&e.to_string()),
                    }
                } else {
                    self.message("Only websites can be bookmarked.")
                }
            }
            "bookmarks" | "side-history" | "customize" if self.shared.ui.is_some() => {
                self.dock_panel(key)
            }
            "notes" | "sessions" if self.shared.ui.is_some() => self.organizer(key == "notes"),
            "bookmarks" | "notes" | "workspaces" | "sessions" => self.library(key),
            "address" => self.focus_address(),
            "home" => {
                let url = self.shared.settings.borrow().start.home_target();
                if let Some(url) = url {
                    self.navigate(url);
                } else {
                    self.new_tab(self.private(id));
                }
            }
            "commands" => self.commands(),
            "ocr" => self.extract_text(),
            "open" | "save" => self.file_dialog(key == "save"),
            "copy" => self.window.clipboard().set_text(&self.url()),
            "in" => self.zoom(ZoomStep::In),
            "out" => self.zoom(ZoomStep::Out),
            "reset" => self.zoom(ZoomStep::Reset),
            "find" => {
                self.find.set_visible(true);
                self.find.grab_focus();
            }
            "escape" => {
                self.message("");
                self.end_find();
                if self.window.is_fullscreen() {
                    self.fullscreen(false)
                }
                self.update(id, true);
                if let Some(view) = view {
                    view.stop_loading();
                    view.grab_focus();
                }
            }
            _ => {
                if let Some(view) = view {
                    match key {
                        "back" => view.go_back(),
                        "forward" => view.go_forward(),
                        "reload" if view.is_loading() => view.stop_loading(),
                        "reload" => {
                            self.message("");
                            view.reload()
                        }
                        "refresh" => view.reload_bypass_cache(),
                        "mute" => view.set_is_muted(!view.is_muted()),
                        "print" => {
                            webkit6::PrintOperation::new(&view).run_dialog(Some(&self.window));
                        }
                        "inspect" => {
                            if let Some(inspector) = view.inspector() {
                                inspector.show()
                            }
                        }
                        "reader" if engine::web_url(&self.url()).is_some() => {
                            let prefs = &self.shared.settings.borrow().page_tools;
                            let dark = gtk::Settings::default()
                                .is_some_and(|s| s.is_gtk_application_prefer_dark_theme());
                            let palette = theme::palette(
                                if dark {
                                    theme::Appearance::Dark
                                } else {
                                    theme::Appearance::Light
                                },
                                true,
                            );
                            let script = reader::invocation_with(
                                reader::Action::Toggle(reader::Mode::Reader),
                                prefs.reader_prefs(),
                                prefs.reader(),
                                dark,
                                &reader::Colours::from_palette(palette),
                            );
                            view.evaluate_javascript(
                                &script,
                                None,
                                None,
                                None::<&gio::Cancellable>,
                                |_| {},
                            );
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn key(self: &Rc<Self>, key: gdk::Key, mods: gdk::ModifierType) -> Propagation {
        use gdk::Key as K;
        let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let alt = mods.contains(gdk::ModifierType::ALT_MASK);
        let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
        let key = key.to_lower();
        if key == K::Escape && self.popup.borrow().is_none() && self.close_focused_panel() {
            return Propagation::Stop;
        }
        if key == K::Escape && self.popup.borrow().is_some() {
            self.close_popup();
            return Propagation::Stop;
        }
        let command = match key {
            K::F11 => "fullscreen",
            K::F12 => "inspect",
            K::F5 if ctrl => "refresh",
            K::F5 => "reload",
            K::Escape => "escape",
            K::Home if alt => "home",
            K::Left if alt => "back",
            K::Right if alt => "forward",
            K::F4 if alt => {
                self.window.close();
                return Propagation::Stop;
            }
            K::r if ctrl && alt => "reader",
            _ if !ctrl || alt => return Propagation::Proceed,
            K::l => "address",
            K::t if shift => "undo",
            K::t => "new",
            K::n if shift => "notes",
            K::n => "window",
            K::w if shift => {
                self.window.close();
                return Propagation::Stop;
            }
            K::w | K::F4 => "close",
            K::p if shift => "private",
            K::p => "print",
            K::o if shift => "ocr",
            K::o => "open",
            K::s => "save",
            K::r if shift => "refresh",
            K::r => "reload",
            K::f => "find",
            K::d => "bookmark",
            K::b => "bookmarks",
            K::j => "downloads",
            K::h => "history",
            K::comma => "settings",
            K::k if shift => "commands",
            K::k => "address",
            K::backslash | K::bar if shift => "split",
            K::c if shift && self.shared.settings.borrow().ctrl_shift_c_copy_link => "copy",
            K::equal | K::plus | K::KP_Add => "in",
            K::minus | K::KP_Subtract => "out",
            K::_0 => "reset",
            K::Tab | K::ISO_Left_Tab | K::Page_Up | K::Page_Down => {
                let ids = self.model.borrow().visible();
                let index = ids
                    .iter()
                    .position(|&id| id == self.active())
                    .unwrap_or_default();
                let prev = shift || key == K::Page_Up;
                self.select(ids[(index + if prev { ids.len() - 1 } else { 1 }) % ids.len()]);
                return Propagation::Stop;
            }
            _ => {
                if let Some(n @ 1..=9) = key.to_unicode().and_then(|c| c.to_digit(10)) {
                    let ids = self.model.borrow().visible();
                    if let Some(&id) = if n == 9 {
                        ids.last()
                    } else {
                        ids.get(n as usize - 1)
                    } {
                        self.select(id)
                    }
                    return Propagation::Stop;
                }
                return Propagation::Proceed;
            }
        };
        self.action(command);
        Propagation::Stop
    }
}

impl Shared {
    fn configure_content(&self, content: &webkit6::UserContentManager, private: bool) {
        content.remove_all_scripts();
        if !private
            && !self.profile.is_guest()
            && crate::passwords::PasswordStore::login_events_available()
        {
            autofill::inject(content);
        }
        if let Some(script) = spoiler::script_for(&self.settings.borrow().spoiler, private, None) {
            content.add_script(&webkit6::UserScript::new(
                &script,
                webkit6::UserContentInjectedFrames::AllFrames,
                webkit6::UserScriptInjectionTime::Start,
                &["http://*/*", "https://*/*"],
                &[],
            ));
        }
    }
}
