//! Pinned apps use their own website data. Browser pages and app pages never
//! share a content manager or a scripting bridge.
use super::*;
use crate::{
    panel_prefs::{self, PanelPrefs, PanelPrefsFile},
    sidebar::{SidebarKind, WebApp},
};
use std::time::Instant;

#[derive(Clone)]
pub(super) struct PanelApp {
    info: WebApp,
    pub(super) header: gtk::Box,
    pub(super) close: gtk::Button,
    caption: gtk::Label,
    pub(super) prefs: Rc<Cell<PanelPrefs>>,
    loaded: Rc<Cell<Instant>>,
}

impl PanelApp {
    fn apply(&self, view: &WebView, prefs: PanelPrefs) {
        if self.prefs.replace(prefs).reload_minutes != prefs.reload_minutes {
            self.loaded.set(Instant::now());
        }
        view.set_zoom_level(site_prefs::factor_of_percent(prefs.zoom));
        view.set_is_muted(prefs.muted);
        self.title(view);
    }

    fn title(&self, view: &WebView) {
        let prefs = self.prefs.get();
        let title = view.title().unwrap_or_default();
        let count = panel_prefs::title_notifications(&title);
        let mut text = self.info.name.clone();
        if prefs.notify && count > 0 {
            text.push_str(&format!(" ({count})"));
        }
        if prefs.muted {
            text.push_str(" · Muted");
        }
        self.caption.set_text(&text);
        self.caption.set_tooltip_text(view.uri().as_deref());
    }
}

impl Browser {
    pub(in crate::linux::browser) fn panel_app_id(&self) -> Option<u32> {
        self.dock
            .current
            .borrow()
            .as_ref()?
            .app
            .as_ref()
            .map(|a| a.info.id)
    }

    pub(super) fn check_panel_app(&self, config: &SidebarConfig) {
        let stale =
            self.dock
                .current
                .borrow()
                .as_ref()
                .and_then(|p| p.app.as_ref())
                .is_some_and(|a| {
                    !config.is_visible(SidebarKind::Apps)
                        || !config.apps.iter().any(|b| {
                            b.id == a.info.id && b.url == a.info.url && b.name == a.info.name
                        })
                });
        if stale {
            self.close_dock();
        }
    }

    pub(in crate::linux::browser) fn set_app_options(
        &self,
        id: u32,
        edit: impl FnOnce(&mut PanelPrefs),
    ) {
        if self.panel_app_id() != Some(id) {
            return;
        }
        let root = self.shared.profile.root();
        let mut file = PanelPrefsFile::load(root);
        let mut prefs = file.get(id);
        edit(&mut prefs);
        file.set(id, prefs);
        if let Err(e) = file.save(root) {
            return self.message(&format!("Cannot save panel preferences: {e}"));
        }
        for w in self.shared.windows.borrow().iter() {
            if let Some(panel) = w.dock.current.borrow().clone()
                && let Some(app) = panel.app
                && app.info.id == id
            {
                app.apply(&panel.view, prefs);
                w.panel_layout();
            }
        }
    }

    pub(in crate::linux::browser) fn app_menu(&self) -> menu::Item {
        use menu::{item, submenu};
        if self.private(self.active()) || self.shared.profile.is_guest() {
            return item("", "Web apps", "app-tile").enabled(false);
        }
        let pinned = self.pinned_apps();
        let has_more = pinned.len() > 24;
        let mut rows: Vec<_> = pinned
            .into_iter()
            .take(24)
            .map(|a| {
                item(format!("web-panel-{}", a.id), &a.name, "app-tile")
                    .checked(self.panel_app_id() == Some(a.id))
            })
            .collect();
        if has_more {
            rows.push(item("workspaces", "See all web apps…", "more"));
        }
        if !rows.is_empty() {
            rows.push(menu::separator());
        }
        rows.push(item("app-add", "Add web app…", "plus"));
        let removed = PanelPrefsFile::load(self.shared.profile.root()).removed;
        if !removed.is_empty() {
            rows.push(submenu(
                "Restore removed app",
                "tab-restore",
                removed
                    .iter()
                    .enumerate()
                    .map(|(i, a)| item(format!("restore-panel-{i}"), &a.name, "app-tile"))
                    .collect(),
            ));
        }
        rows.push(item("customize", "Customise panels…", "customize"));
        submenu("Web apps", "app-tile", rows)
    }

    pub(in crate::linux::browser) fn restore_app(&self, index: usize) {
        if self.private(self.active()) || self.shared.profile.is_guest() {
            return;
        }
        let root = self.shared.profile.root();
        let mut file = PanelPrefsFile::load(root);
        let Some(app) = file.take_removed(index) else {
            return;
        };
        if let Err(e) = self.update_sidebar(|s| {
            s.add_app(&app.name, &app.url)?;
            s.set_visible(SidebarKind::Apps, true)
        }) {
            return self.message(&e);
        }
        if let Err(e) = file.save(root) {
            self.message(&format!("Cannot update removed apps: {e}"));
        }
    }

    fn app_options(self: &Rc<Self>, id: u32) {
        use menu::{item, separator, submenu};
        let prefs = PanelPrefsFile::load(self.shared.profile.root()).get(id);
        let reload = panel_prefs::RELOAD_CHOICES
            .into_iter()
            .map(|n| {
                item(format!("every-{n}"), &panel_prefs::reload_label(n), "")
                    .checked(n == prefs.reload_minutes)
            })
            .collect();
        let rows = vec![
            item("open-tab", "Open in new tab", "external"),
            item("mute", "Mute app", "mute").checked(prefs.muted),
            item("notify", "Show notification count", "bell").checked(prefs.notify),
            submenu("Automatic reload", "timer", reload),
            separator(),
            item("larger", "Zoom in", "zoom-in"),
            item("smaller", "Zoom out", "zoom-out"),
            item("normal", &panel_prefs::zoom_label(prefs.zoom), "zoom-reset"),
            item("width", "Use shared panel width", "sidebar").checked(prefs.width.is_none()),
            separator(),
            item("edit", "Edit web app…", "edit"),
            item("close-panel", "Close panel", "close"),
        ];
        self.menu_list("web-app", rows, move |w, key| {
            if w.panel_app_id() != Some(id) {
                return;
            }
            match key {
                "open-tab" => {
                    if let Some(uri) = w.dock_view("app").and_then(|v| v.uri()) {
                        w.open_from_panel(&uri, true);
                    }
                }
                "edit" => w.compose(protocol::ComposerMode::AppEdit, Some(id)),
                "close-panel" => w.close_dock(),
                _ => w.set_app_options(id, |p| match key {
                    "mute" => p.muted = !p.muted,
                    "notify" => p.notify = !p.notify,
                    "width" => p.width = None,
                    "larger" => p.zoom = site_prefs::zoom_in(p.zoom),
                    "smaller" => p.zoom = site_prefs::zoom_out(p.zoom),
                    "normal" => p.zoom = 100,
                    _ => {
                        if let Some(minutes) =
                            key.strip_prefix("every-").and_then(|n| n.parse().ok())
                        {
                            p.reload_minutes = minutes
                        }
                    }
                }),
            }
        })
    }

    fn protect_app(&self, content: &webkit6::UserContentManager, url: &str) {
        content.remove_all_scripts();
        self.shared.site_protection(content, false, url);
        crate::blocker::webkit::scripts::install(
            content,
            &self.shared.blocker.borrow(),
            false,
            self.shared.settings.borrow().block_youtube_video_ads,
        );
    }

    pub(in crate::linux::browser) fn refresh_app_protection(&self) {
        if let Some(view) = self.dock_view("app")
            && let Some(content) = view.user_content_manager()
        {
            self.protect_app(&content, &view.uri().unwrap_or_default());
            self.shared.page_appearance(&content, Some(&view));
        }
    }

    pub(in crate::linux::browser) fn open_app(self: &Rc<Self>, id: u32) {
        if self.panel_app_id() == Some(id) {
            return self.close_dock();
        }
        let Some(info) = self.pinned_apps().into_iter().find(|a| a.id == id) else {
            return;
        };
        let network = match self.app_session(id) {
            Ok(s) => s,
            Err(e) => return self.message(&e),
        };
        let content = webkit6::UserContentManager::new();
        self.protect_app(&content, &info.url);
        self.shared.page_appearance(&content, None);
        let v = WebView::builder()
            .user_content_manager(&content)
            .network_session(&network)
            .build();
        v.connect_permission_request(|_, request| {
            request.deny();
            true
        });
        engine::restrict(
            &v,
            None,
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |_, url, gesture| if gesture {
                    w.open_link(url, true)
                }
            ),
        );
        v.connect_uri_notify(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |v| if let Some(m) = v.user_content_manager() {
                w.shared
                    .site_protection(&m, false, &v.uri().unwrap_or_default());
            }
        ));
        let header = gtk::Box::new(Horizontal, 2);
        header.add_css_class("bowser-panel-header");
        let caption = gtk::Label::builder()
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .hexpand(true)
            .xalign(0.)
            .build();
        let close = button("window-close-symbolic", "Close web app");
        let home = button("go-home-symbolic", "App home");
        let back = button("go-previous-symbolic", "Back in app");
        let reload = button("view-refresh-symbolic", "Reload app");
        let more = button("view-more-symbolic", "Web app options");
        header.append(&back);
        header.append(&home);
        header.append(&reload);
        header.append(&caption);
        header.append(&more);
        header.append(&close);
        let url = info.url.clone();
        home.connect_clicked(glib::clone!(
            #[weak]
            v,
            move |_| v.load_uri(&url)
        ));
        back.connect_clicked(glib::clone!(
            #[weak]
            v,
            move |_| v.go_back()
        ));
        reload.connect_clicked(glib::clone!(
            #[weak]
            v,
            move |_| v.reload()
        ));
        more.connect_clicked(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |_| w.app_options(id)
        ));
        close.connect_clicked(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |_| w.close_dock()
        ));
        let app = PanelApp {
            info,
            header,
            close,
            caption,
            prefs: Default::default(),
            loaded: Rc::new(Cell::new(Instant::now())),
        };
        app.apply(&v, PanelPrefsFile::load(self.shared.profile.root()).get(id));
        v.connect_title_notify(glib::clone!(
            #[strong]
            app,
            move |v| app.title(v)
        ));
        v.connect_load_changed(glib::clone!(
            #[strong]
            app,
            move |v, event| if event == LoadEvent::Finished {
                app.loaded.set(Instant::now());
                app.title(v);
            }
        ));
        glib::timeout_add_seconds_local(
            5,
            glib::clone!(
                #[weak]
                v,
                #[strong]
                app,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move || {
                    if !v.is_loading()
                        && panel_prefs::reload_due(
                            app.prefs.get().reload_minutes,
                            app.loaded.get().elapsed(),
                        )
                    {
                        app.loaded.set(Instant::now());
                        v.reload();
                    }
                    glib::ControlFlow::Continue
                }
            ),
        );
        let home = app.info.url.clone();
        self.close_dock();
        self.mount_panel("app", v.clone(), Some(app));
        v.load_uri(&home);
    }
}
