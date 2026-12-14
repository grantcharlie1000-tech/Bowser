//! Native settings use the same validators and profile file as the Windows application.
use super::*;
use crate::{
    internal_page::Section,
    navigation::SearchEngine,
    page_tools::ReaderFont,
    settings::{BlockerLevel, FontSize, HistoryRetention, TabLayout},
    start_page::Startup,
    theme::Appearance,
    theme_custom::{self, Schedule},
};

fn label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .max_width_chars(52)
        .build()
}

fn group(stack: &gtk::Stack, section: Section, name: &str) -> gtk::Box {
    let pane = gtk::Box::new(Vertical, 10);
    pane.set_width_request(420);
    stack.add_titled(&pane, Some(section.key()), name);
    pane
}

fn allow_list(text: &str) -> Result<Vec<String>, String> {
    let sites = settings::parse_blocker_allow(text)?;
    sites
        .into_iter()
        .map(|site| {
            let error = "Use host names only, separated by commas.";
            let host = url::Host::parse(&site).map_err(|_| error.to_owned())?;
            let canonical = host.to_string();
            if canonical.is_empty()
                || !canonical
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
                || canonical.split('.').any(str::is_empty)
            {
                return Err(error.to_owned());
            }
            Ok(canonical)
        })
        .collect()
}

fn hours(text: &str) -> Result<(u16, u16), String> {
    let mut times = text.split_whitespace().map(theme_custom::parse_clock);
    match (times.next(), times.next(), times.next()) {
        (Some(Some(light)), Some(Some(dark)), None) if light != dark => Ok((light, dark)),
        _ => Err("Enter two different times in 24-hour format, for example 07:00 19:00.".into()),
    }
}

pub(super) struct Desktop {
    pub(super) chrome: Cell<Appearance>,
    pub(super) force_solid: bool,
    pub(super) compositor: compositor::Compositor,
    system: Option<gio::Settings>,
    prefer_dark: bool,
}

impl Desktop {
    pub(super) fn new() -> Self {
        let system = gio::SettingsSchemaSource::default()
            .and_then(|s| s.lookup("org.gnome.desktop.interface", true))
            .filter(|s| s.has_key("color-scheme"))
            .map(|schema| gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None));
        Self {
            system,
            chrome: Cell::new(Appearance::Light),
            compositor: compositor::Compositor::default(),
            force_solid: std::env::var_os("BOWSER_FORCE_SOLID").is_some_and(|v| v == "1"),
            prefer_dark: gtk::Settings::default()
                .is_some_and(|s| s.is_gtk_application_prefer_dark_theme()),
        }
    }

    fn look(&self, gtk: &gtk::Settings) -> Appearance {
        let scheme = self.system.as_ref().map(|s| s.string("color-scheme"));
        match scheme.as_deref() {
            Some("prefer-dark") => Appearance::Dark,
            Some("prefer-light") => Appearance::Light,
            _ if self.prefer_dark
                || gtk
                    .gtk_theme_name()
                    .is_some_and(|n| n.to_ascii_lowercase().contains("dark")) =>
            {
                Appearance::Dark
            }
            _ => Appearance::Light,
        }
    }
}

impl Shared {
    fn apply_theme(&self) {
        let Some(gtk) = gtk::Settings::default() else {
            return;
        };
        let now = glib::DateTime::now_local().map_or(0, |t| (60 * t.hour() + t.minute()) as u16);
        let s = self.settings.borrow();
        let chrome = s
            .themes
            .scheduled_look(now)
            .unwrap_or_else(|| self.appearance.look(&gtk));
        let changed = self.appearance.chrome.replace(chrome) != chrome;
        // WebKit takes prefers-color-scheme from GTK. The controls use the
        // browser's own palette so a site preference cannot recolour them.
        let web_dark = match s.website_appearance {
            settings::WebsiteAppearance::Light => false,
            settings::WebsiteAppearance::Dark => true,
            settings::WebsiteAppearance::Auto => chrome == Appearance::Dark,
        };
        if gtk.is_gtk_application_prefer_dark_theme() != web_dark {
            gtk.set_gtk_application_prefer_dark_theme(web_dark);
        }
        if changed {
            for w in self.windows.borrow().iter() {
                w.panel_layout();
                w.refresh_controls();
                w.refresh_page_theme();
            }
        }
    }

    pub(super) fn watch_theme(self: &Rc<Self>) {
        self.apply_theme();
        if let Some(display) = gdk::Display::default() {
            self.watch_compositor(display);
        }
        if let Some(system) = &self.appearance.system {
            system.connect_changed(
                Some("color-scheme"),
                glib::clone!(
                    #[weak(rename_to=shared)]
                    self,
                    move |_, _| shared.apply_theme()
                ),
            );
        }
        if let Some(gtk) = gtk::Settings::default() {
            gtk.connect_gtk_theme_name_notify(glib::clone!(
                #[weak(rename_to=shared)]
                self,
                move |_| {
                    shared.apply_theme();
                    for w in shared.windows.borrow().iter() {
                        w.refresh_controls();
                        w.refresh_page_theme();
                    }
                }
            ));
        }
        glib::timeout_add_seconds_local(
            60,
            glib::clone!(
                #[weak(rename_to=shared)]
                self,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move || {
                    if shared.settings.borrow().themes.schedule == Schedule::Time {
                        shared.apply_theme();
                    }
                    glib::ControlFlow::Continue
                }
            ),
        );
    }
}

impl Browser {
    pub(super) fn refresh_page_theme(&self) {
        if let Some(view) = self.stack.visible_child().and_downcast::<WebView>()
            && view
                .uri()
                .as_deref()
                .is_some_and(|uri| uri.starts_with("bowser-ui://app/"))
        {
            crate::linux::ui::send(&view, &[self.view_state().theme_only().to_json()]);
        }
    }

    pub(super) fn apply_page_preferences(&self, id: TabId, view: &WebView) {
        let s = self.shared.settings.borrow();
        if let Some(settings) = WebViewExt::settings(view) {
            let percent = s.font_size.scale_percent();
            settings.set_default_font_size((16 * percent + 50) / 100);
            settings.set_default_monospace_font_size((13 * percent + 50) / 100);
        }
        self.apply_zoom(id, view);
    }

    pub(super) fn apply_zoom(&self, id: TabId, view: &WebView) {
        let s = self.shared.settings.borrow();
        let scope = s.page_tools.zoom_scope;
        let zoom = if self.private(id) {
            s.default_zoom
        } else {
            view.uri().map_or(s.default_zoom, |url| {
                self.shared
                    .sites
                    .borrow()
                    .zoom_for_uri(&url, s.default_zoom)
            })
        };
        let current = site_prefs::percent_of_factor(view.zoom_level());
        let override_zoom = self.tab_zoom.borrow().get(&id).copied();
        if let Some(percent) = override_zoom
            .filter(|_| !crate::page_tools::zoom_is_stored(scope))
            .or_else(|| {
                crate::page_tools::zoom_on_commit(
                    scope,
                    override_zoom.is_some(),
                    current,
                    zoom,
                    s.default_zoom,
                )
            })
        {
            view.set_zoom_level(site_prefs::factor_of_percent(percent));
        }
    }

    pub(super) fn wheel_zoom(self: &Rc<Self>, id: TabId, view: &WebView) {
        use gtk::EventControllerScrollFlags as Flags;
        let scroll = gtk::EventControllerScroll::new(Flags::VERTICAL | Flags::DISCRETE);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        scroll.connect_scroll(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |c, _, dy| {
                if dy == 0.
                    || !c
                        .current_event_state()
                        .contains(gdk::ModifierType::CONTROL_MASK)
                    || !w.shared.settings.borrow().page_tools.wheel_zoom
                {
                    return Propagation::Proceed;
                }
                w.zoom_tab(id, if dy < 0. { ZoomStep::In } else { ZoomStep::Out });
                Propagation::Stop
            }
        ));
        view.add_controller(scroll);
    }

    pub(super) fn zoom(&self, step: ZoomStep) {
        if self.panel_focused()
            && let Some(id) = self.panel_app_id()
        {
            return self.set_app_options(id, |p| p.zoom = step.apply(p.zoom));
        }
        self.zoom_tab(self.active(), step)
    }

    fn zoom_tab(&self, id: TabId, step: ZoomStep) {
        let Some(view) = self.views.borrow().get(&id).cloned() else {
            return;
        };
        let (default, scope) = {
            let s = self.shared.settings.borrow();
            (s.default_zoom, s.page_tools.zoom_scope)
        };
        let percent =
            step.apply_with_default(site_prefs::percent_of_factor(view.zoom_level()), default);
        view.set_zoom_level(site_prefs::factor_of_percent(percent));
        if !crate::page_tools::zoom_is_stored(scope) {
            if step == ZoomStep::Reset {
                self.tab_zoom.borrow_mut().remove(&id);
            } else {
                self.tab_zoom.borrow_mut().insert(id, percent);
            }
        } else if !self.private(id)
            && let Some(origin) = view.uri().and_then(|s| site_prefs::origin_of(&s))
        {
            if self
                .shared
                .sites
                .borrow_mut()
                .set_zoom_deferred(&origin, Some(percent), default)
                .is_err()
            {
                self.message("Could not save the site zoom.");
            }
            for w in self.shared.windows.borrow().iter() {
                for (&peer, v) in w.views.borrow().iter() {
                    if v != &view
                        && !w.private(peer)
                        && v.uri().and_then(|s| site_prefs::origin_of(&s)).as_ref() == Some(&origin)
                    {
                        v.set_zoom_level(site_prefs::factor_of_percent(percent));
                    }
                }
                w.refresh_controls();
            }
        }
        self.refresh_controls();
    }

    pub(super) fn change_setting(self: &Rc<Self>, edit: impl FnOnce(&mut Settings)) {
        if let Err(error) = self.save_settings(|s| {
            edit(s);
            true
        }) {
            self.message(&error);
        }
    }

    pub(super) fn save_settings(
        self: &Rc<Self>,
        edit: impl FnOnce(&mut Settings) -> bool,
    ) -> Result<(), String> {
        let old = self.shared.settings.borrow().clone();
        let mut s = settings::read_strict(&self.shared.profile.settings_file())
            .map_err(|e| format!("Cannot read settings: {e}"))?;
        if !edit(&mut s) {
            return Err("That value is not allowed. Nothing was saved.".into());
        }
        let blocker = s.blocker_enabled != old.blocker_enabled
            || s.blocker_level != old.blocker_level
            || s.blocker_allow != old.blocker_allow
            || s.cookie_notices != old.cookie_notices
            || s.force_dark_websites != old.force_dark_websites
            || s.website_appearance != old.website_appearance;
        settings::save(&self.shared.profile.settings_file(), &s)
            .map_err(|e| format!("Cannot save settings: {e}"))?;
        if blocker {
            self.shared.blocker.borrow_mut().apply_settings(&s);
        }
        let protection = blocker
            || old.tracking_prevention != s.tracking_prevention
            || old.block_youtube_video_ads != s.block_youtube_video_ads;
        let content = protection || old.spoiler != s.spoiler;
        let tile_look =
            old.tabs.tile_tight != s.tabs.tile_tight || old.tabs.tile_titles != s.tabs.tile_titles;
        let layout = old.tab_layout != s.tab_layout
            || old.tab_bar_visible != s.tab_bar_visible
            || old.address_bar_position != s.address_bar_position
            || old.address_bar_visible != s.address_bar_visible
            || old.show_title_bar != s.show_title_bar
            || old.frameless != s.frameless
            || old.auto_hide != s.auto_hide
            || old.address.bar_position != s.address.bar_position
            || old.rounded_content_frame != s.rounded_content_frame
            || old.sidebar_width != s.sidebar_width
            || old.sidebar_collapsed != s.sidebar_collapsed
            || old.tabs != s.tabs
            || old.show_home_button != s.show_home_button;
        let spatial = (old.page_tools.spatial_nav != s.page_tools.spatial_nav)
            .then_some(s.page_tools.spatial_nav);
        let scope = old.page_tools.zoom_scope != s.page_tools.zoom_scope;
        let pages = scope || old.default_zoom != s.default_zoom || old.font_size != s.font_size;
        let recolour = !old.themes.accent_from_page && s.themes.accent_from_page;
        let retention_changed = old.history_retention != s.history_retention;
        history_retention::set_current(s.history_retention);
        crate::spoiler_feed::set_enabled(s.spoiler.enabled && s.spoiler.feed);
        let theme_changed = s.themes != old.themes
            || s.theme != old.theme
            || s.theme_accent != old.theme_accent
            || s.website_appearance != old.website_appearance;
        self.shared.settings.replace(s);
        if theme_changed {
            self.shared.apply_theme();
        }
        if retention_changed && !self.shared.profile.is_guest() {
            let path = self.shared.profile.history_file();
            glib::spawn_future_local(async move {
                let _ = gio::spawn_blocking(move || history_retention::prune_now(&path)).await;
            });
        }
        for w in self.shared.windows.borrow().iter() {
            if protection {
                w.refresh_app_protection();
            }
            if scope {
                w.tab_zoom.borrow_mut().clear();
            }
            w.pages.start.take();
            w.hide_hover();
            w.link_hint.set_visible(false);
            if !w.shared.settings.borrow().tab_preview_images {
                w.hover.clear_images();
            }
            w.panel_layout();
            w.refresh_controls();
            w.refresh_page_theme();
            if tile_look && w.model.borrow().split.is_some() {
                w.detach_tiles();
                w.show_active();
            }
            if layout {
                w.audio_policy();
                w.layout();
                w.sync()
            }
            for (&id, view) in w.views.borrow().iter() {
                if recolour {
                    w.sample_page_colour(id);
                }
                if pages {
                    w.apply_page_preferences(id, view)
                }
                if let Some(enabled) = spatial {
                    let script = if enabled {
                        crate::page_tools::SPATIAL_SCRIPT
                    } else {
                        crate::page_tools::SPATIAL_OFF_SCRIPT
                    };
                    view.evaluate_javascript(
                        script,
                        Some(reading::WORLD),
                        None,
                        None::<&gio::Cancellable>,
                        |_| {},
                    );
                }
                if (content || spatial.is_some())
                    && let Some(manager) = view.user_content_manager()
                {
                    self.shared.configure_content(&manager, view, w.private(id));
                    self.shared.configure_site(
                        &manager,
                        w.private(id),
                        &view.uri().unwrap_or_default(),
                    );
                }
            }
        }
        if content {
            self.message("Settings saved. Reload open pages to apply content changes.")
        }
        Ok(())
    }

    fn toggle(
        self: &Rc<Self>,
        pane: &gtk::Box,
        text: &str,
        active: bool,
        edit: fn(&mut Settings, bool),
    ) {
        let button = gtk::CheckButton::builder()
            .label(text)
            .active(active)
            .build();
        button.connect_toggled(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |button| {
                w.change_setting(|s| edit(s, button.is_active()));
            }
        ));
        pane.append(&button);
    }

    fn select_option<T: Copy + PartialEq + 'static>(
        self: &Rc<Self>,
        pane: &gtk::Box,
        text: &str,
        choices: &[(&str, T)],
        selected: T,
        edit: fn(&mut Settings, T),
    ) {
        let options = choices.iter().map(|(_, value)| *value).collect::<Vec<_>>();
        let names = choices.iter().map(|(name, _)| *name).collect::<Vec<_>>();
        let menu = gtk::DropDown::from_strings(&names);
        menu.set_selected(
            options
                .iter()
                .position(|&v| v == selected)
                .unwrap_or_default() as u32,
        );
        menu.connect_selected_notify(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |menu| {
                if let Some(&value) = options.get(menu.selected() as usize) {
                    w.change_setting(|s| edit(s, value));
                }
            }
        ));
        pane.append(&label(text));
        pane.append(&menu);
    }

    fn field<T: 'static>(
        self: &Rc<Self>,
        pane: &gtk::Box,
        text: &str,
        current: &str,
        parse: fn(&str) -> Result<T, String>,
        edit: fn(&mut Settings, T),
    ) {
        let line = gtk::Box::new(Horizontal, 8);
        let entry = gtk::Entry::builder().text(current).hexpand(true).build();
        let save = gtk::Button::with_label("Save");
        entry.connect_activate(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |entry| {
                match parse(entry.text().trim()) {
                    Ok(value) => {
                        entry.remove_css_class("error");
                        w.change_setting(|s| edit(s, value))
                    }
                    Err(error) => {
                        entry.add_css_class("error");
                        w.message(&error)
                    }
                }
            }
        ));
        save.connect_clicked(glib::clone!(
            #[weak]
            entry,
            move |_| entry.emit_activate()
        ));
        pane.append(&label(text));
        line.append(&entry);
        line.append(&save);
        pane.append(&line);
    }

    pub(super) fn settings_panel(self: &Rc<Self>, content: &gtk::Box, section: Option<Section>) {
        content.append(&panels::title("Settings"));
        let stack = gtk::Stack::builder()
            .hexpand(true)
            .vhomogeneous(false)
            .build();
        let sidebar = gtk::StackSidebar::new();
        sidebar.set_stack(&stack);
        let line = gtk::Box::new(Horizontal, 26);
        line.append(&sidebar);
        line.append(&stack);
        content.append(&line);
        let s = self.shared.settings.borrow();
        let start = group(&stack, Section::StartPage, "Startup and search");
        let engines = SearchEngine::ALL.map(|engine| (engine.label(), engine));
        self.select_option(
            &start,
            "Search engine",
            &engines,
            s.search_engine.unwrap_or(engines[0].1),
            |s, v| s.search_engine = Some(v),
        );
        self.select_option(
            &start,
            "When Bowser opens",
            &[
                ("Restore tabs", Startup::LastSession),
                ("Restore tabs and open the home page", Startup::Homepage),
                ("Restore tabs and open these pages", Startup::SpecificPages),
            ],
            s.start.startup,
            |s, v| s.start.startup = v,
        );
        self.field(
            &start,
            "Home page (Alt+Home)",
            &s.start.homepage,
            |text| {
                if text.is_empty() {
                    Ok(String::new())
                } else {
                    start_page::web_address(text)
                        .ok_or_else(|| "Enter an HTTP or HTTPS address without credentials.".into())
                }
            },
            |s, url| s.start.homepage = url,
        );
        self.field(
            &start,
            "Startup pages (up to eight, separated by spaces)",
            &s.start.startup_pages.join(" "),
            |text| {
                start_page::parse_pages(text)
                    .ok_or_else(|| "Enter up to eight HTTP or HTTPS addresses.".into())
            },
            |s, urls| s.start.startup_pages = urls,
        );
        self.toggle(
            &start,
            "Show the Home button",
            s.show_home_button,
            |s, v| s.show_home_button = v,
        );
        self.toggle(
            &start,
            "Show page loading progress",
            s.show_load_progress,
            |s, v| s.show_load_progress = v,
        );

        let address = group(&stack, Section::Address, "Address bar");
        self.toggle(
            &address,
            "Show local bookmark and history suggestions",
            s.address.dropdown_while_typing,
            |s, v| s.address.dropdown_while_typing = v,
        );
        self.toggle(
            &address,
            "Search from the address bar",
            s.address.search_in_address,
            |s, v| s.address.search_in_address = v,
        );
        self.toggle(
            &address,
            "Open searches in a new tab",
            s.address.search_new_tab,
            |s, v| s.address.search_new_tab = v,
        );
        self.toggle(
            &address,
            "Use HTTPS for typed HTTP addresses",
            s.address.always_https,
            |s, v| s.address.always_https = v,
        );

        let appearance = group(&stack, Section::Appearance, "Appearance");
        let look = s.themes.look;
        self.select_option(
            &appearance,
            "GTK theme preference",
            &[
                ("Follow the desktop", (Schedule::System, look)),
                ("Light", (Schedule::None, Appearance::Light)),
                ("Dark", (Schedule::None, Appearance::Dark)),
                ("Switch at set times", (Schedule::Time, look)),
            ],
            (s.themes.schedule, look),
            |s, (schedule, look)| {
                s.themes.schedule = schedule;
                s.themes.look = look;
            },
        );
        self.field(
            &appearance,
            "Light and dark start times (local time)",
            &format!(
                "{} {}",
                theme_custom::clock_text(s.themes.light_from),
                theme_custom::clock_text(s.themes.dark_from)
            ),
            hours,
            |s, (light, dark)| {
                s.themes.light_from = light;
                s.themes.dark_from = dark;
            },
        );
        appearance.append(&label(
            "The desktop theme decides which light and dark colours are available.",
        ));

        let tabs = group(&stack, Section::Tabs, "Tabs and shortcuts");
        self.select_option(
            &tabs,
            "Tab position",
            &[
                ("Below the toolbar", TabLayout::ToolbarTop),
                ("Bottom", TabLayout::TabsBottom),
                ("Left", TabLayout::Vertical),
                ("Right", TabLayout::VerticalRight),
            ],
            s.tab_layout,
            |s, v| s.tab_layout = v,
        );
        self.field(
            &tabs,
            "Vertical tab width (180–360 pixels)",
            &s.sidebar_width.to_string(),
            |text| {
                text.parse::<u16>()
                    .ok()
                    .filter(|n| {
                        (settings::MIN_SIDEBAR_WIDTH..=settings::MAX_SIDEBAR_WIDTH).contains(n)
                    })
                    .ok_or_else(|| "Enter a width from 180 to 360.".into())
            },
            |s, width| s.sidebar_width = width,
        );
        self.toggle(
            &tabs,
            "Open new tabs next to the active tab",
            s.new_tab_beside_active,
            |s, v| s.new_tab_beside_active = v,
        );
        self.toggle(
            &tabs,
            "Copy the page address with Ctrl+Shift+C",
            s.ctrl_shift_c_copy_link,
            |s, v| s.ctrl_shift_c_copy_link = v,
        );

        let pages = group(&stack, Section::PageTools, "Pages and reader");
        self.field(
            &pages,
            "Default page zoom (%)",
            &s.default_zoom.to_string(),
            settings::parse_default_zoom,
            |s, v| s.default_zoom = v,
        );
        self.select_option(
            &pages,
            "Default website font size",
            &[
                ("Small", FontSize::Small),
                ("Medium", FontSize::Medium),
                ("Large", FontSize::Large),
            ],
            s.font_size,
            |s, v| s.font_size = v,
        );
        self.select_option(
            &pages,
            "Reader typeface",
            &[
                ("Serif", ReaderFont::Serif),
                ("Sans serif", ReaderFont::Sans),
                ("Monospace", ReaderFont::Mono),
            ],
            s.page_tools.reader_font,
            |s, v| s.page_tools.reader_font = v,
        );
        self.select_option(
            &pages,
            "Reader colours",
            &[
                ("Automatic", reader::Theme::Auto),
                ("Light", reader::Theme::Light),
                ("Sepia", reader::Theme::Sepia),
                ("Dark", reader::Theme::Dark),
            ],
            s.page_tools.reader_theme,
            |s, v| s.page_tools.reader_theme = v,
        );
        self.field(
            &pages,
            "Reader text size (14–30)",
            &s.page_tools.reader_size.to_string(),
            |t| {
                t.parse::<u8>()
                    .ok()
                    .filter(|n| (reader::MIN_SIZE..=reader::MAX_SIZE).contains(n))
                    .ok_or_else(|| "Enter a reader size from 14 to 30.".into())
            },
            |s, n| s.page_tools.reader_size = n,
        );
        self.toggle(
            &pages,
            "Show reading time",
            s.page_tools.reader_time,
            |s, v| s.page_tools.reader_time = v,
        );
        self.ocr_options(&pages);

        let privacy = group(&stack, Section::Privacy, "Privacy and history");
        self.toggle(
            &privacy,
            "Block ads and trackers",
            s.blocker_enabled,
            |s, v| s.blocker_enabled = v,
        );
        self.select_option(
            &privacy,
            "Blocking level",
            &[
                ("Trackers", BlockerLevel::Trackers),
                ("Ads and trackers", BlockerLevel::Ads),
            ],
            s.blocker_level,
            |s, v| s.blocker_level = v,
        );
        self.field(
            &privacy,
            "Exceptions for regular tabs (comma-separated sites)",
            &s.blocker_allow.join(", "),
            allow_list,
            |s, v| s.blocker_allow = v,
        );
        self.toggle(&privacy, "Spoiler protection", s.spoiler.enabled, |s, v| {
            s.spoiler.enabled = v
        });
        self.select_option(
            &privacy,
            "Spoiler protection level",
            &[
                ("Balanced", spoiler::Mode::Balanced),
                ("Strict", spoiler::Mode::Strict),
                ("Lockdown", spoiler::Mode::Lockdown),
            ],
            s.spoiler.mode,
            |s, v| s.spoiler.mode = v,
        );
        self.toggle(
            &privacy,
            "Reduce spoiler protection effects",
            s.spoiler.reduced_effects,
            |s, v| s.spoiler.reduced_effects = v,
        );
        if self.shared.channel.is_some() {
            self.toggle(
                &privacy,
                "Download signed spoiler term updates",
                s.spoiler.feed,
                |s, v| s.spoiler.feed = v,
            );
        }
        let periods = [
            "This session",
            "One day",
            "One week",
            "One month",
            "Three months",
            "Six months",
            "One year",
            "Forever",
        ];
        let choices = periods
            .into_iter()
            .zip(HistoryRetention::ALL)
            .collect::<Vec<_>>();
        self.select_option(
            &privacy,
            "Keep history for",
            &choices,
            s.history_retention,
            |s, v| s.history_retention = v,
        );
        self.history_options(&privacy);

        let downloads = group(&stack, Section::Downloads, "Downloads");
        self.field(
            &downloads,
            "Save to folder (leave blank for the desktop default)",
            &s.download_dir,
            |text| {
                settings::parse_download_dir(text)
                    .ok_or_else(|| "Enter an absolute folder path.".into())
            },
            |s, path| s.download_dir = path,
        );
        self.toggle(
            &downloads,
            "Ask where to save downloads",
            s.ask_download_location,
            |s, v| s.ask_download_location = v,
        );
        if !self.shared.profile.is_guest() {
            let profiles = group(&stack, Section::Profile, "Profiles");
            self.profile_options(&profiles);
        }
        let updates = group(&stack, Section::Updates, "Updates");
        self.update_options(&updates);
        let selected = match section {
            Some(Section::Updates | Section::About) => Section::Updates,
            Some(Section::Tabs | Section::Keyboard) => Section::Tabs,
            Some(Section::Profile) if !self.shared.profile.is_guest() => Section::Profile,
            Some(
                section @ (Section::Appearance
                | Section::Address
                | Section::Privacy
                | Section::PageTools
                | Section::Downloads),
            ) => section,
            _ => Section::StartPage,
        };
        stack.set_visible_child_name(selected.key());
        if section.is_some() {
            stack.connect_map(|stack| {
                stack.child_focus(gtk::DirectionType::TabForward);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn theme_times_must_be_distinct_and_valid() {
        assert_eq!(hours("07:00 19:30"), Ok((420, 1170)));
        for bad in ["07:00", "07:00 07:00", "07:00 24:00", "12:00 00:00 12:00"] {
            assert!(hours(bad).is_err());
        }
    }

    #[test]
    fn only_plain_hosts_can_be_blocking_exceptions() {
        assert_eq!(
            allow_list("Example.org, test.example").unwrap(),
            ["example.org", "test.example"]
        );
        assert!(allow_list("").unwrap().is_empty());
        for bad in [
            "*.test",
            "host/other",
            "test:9000",
            "a@b.test",
            ".com",
            "foo..bar",
            "https://example.org",
        ] {
            assert!(allow_list(bad).is_err(), "{bad}");
        }
    }
}
