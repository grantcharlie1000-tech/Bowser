use super::*;
use crate::{
    blocker::{
        self,
        sources::{Origin, Registry},
    },
    chrome_host::{
        assets,
        panels::{
            privacy,
            protection::{self, Action, CommandResult},
        },
        protocol::{self, Command, PanelFields, PanelType},
    },
    linux::ui,
    permissions::{self, Decision, Permission},
};
use webkit6::{UserContentInjectedFrames, UserContentManager, UserStyleLevel, UserStyleSheet};

mod cookies;
pub(super) use cookies::CookieDates;
mod data;
mod lists;
mod site;

impl Shared {
    pub(super) fn configure_site(&self, manager: &UserContentManager, private: bool, url: &str) {
        self.site_protection(manager, private, url);
        if !private && !self.profile.is_guest() {
            self.extensions.styles(manager);
        }
    }

    pub(super) fn site_protection(&self, manager: &UserContentManager, private: bool, url: &str) {
        let host = engine::web_url(url)
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default();
        let b = self.blocker.borrow();
        let s = self.settings.borrow();
        let filters = self.filters.borrow();
        manager.remove_all_filters();
        if private || s.tracking_prevention == settings::TrackingLevel::Strict {
            manager.add_filter(&filters.strict_cookies);
        }
        if let Some(filter) = filters.get(b.level_for(&host, private)) {
            manager.add_filter(filter);
        }
        manager.remove_all_style_sheets();
        let add = |css: &str| {
            manager.add_style_sheet(&UserStyleSheet::new(
                css,
                UserContentInjectedFrames::AllFrames,
                UserStyleLevel::User,
                &["https://*/*", "http://*/*"],
                &[],
            ));
        };
        if !host.is_empty()
            && let Some(css) = if private {
                b.cosmetic_css_for_host_private(&host)
            } else {
                b.cosmetic_css_for_host(&host)
            }
        {
            add(&css)
        }
        match s.website_appearance {
            settings::WebsiteAppearance::Light => {
                add(":root { color-scheme: only light !important; }")
            }
            settings::WebsiteAppearance::Dark => add(":root { color-scheme: dark !important; }"),
            settings::WebsiteAppearance::Auto => {}
        }
    }

    pub(super) fn page_appearance(&self, content: &UserContentManager, view: Option<&WebView>) {
        const DARK: &str = include_str!("force_dark.js");
        const RESET: &str = "window[Symbol.for('bowser.forceDark')]?.()";
        let enabled = self.settings.borrow().force_dark_websites;
        if enabled {
            content.add_script(&webkit6::UserScript::for_world(
                DARK,
                UserContentInjectedFrames::TopFrame,
                webkit6::UserScriptInjectionTime::End,
                reading::WORLD,
                &["https://*/*", "http://*/*"],
                &[],
            ));
        }
        if let Some(view) = view
            && view.uri().as_deref().and_then(engine::web_url).is_some()
        {
            view.evaluate_javascript(
                if enabled { DARK } else { RESET },
                Some(reading::WORLD),
                None,
                gio::Cancellable::NONE,
                |_| {},
            );
        }
    }

    fn refresh_protection(&self) {
        for w in self.windows.borrow().iter() {
            w.refresh_app_protection();
            for (&id, v) in w.views.borrow().iter() {
                if let Some(m) = v.user_content_manager() {
                    self.configure_content(&m, v, w.private(id));
                    self.configure_site(&m, w.private(id), &v.uri().unwrap_or_default());
                }
            }
            w.refresh_controls();
        }
    }

    fn record_result(&self, result: Result<String, String>) {
        let seq = self
            .protection_result
            .borrow()
            .as_ref()
            .map_or(1, |r| r.seq + 1);
        self.protection_result.replace(Some(CommandResult {
            seq,
            ok: result.is_ok(),
            text: result.unwrap_or_else(|e| e),
        }));
    }
}

impl Browser {
    fn current_site(&self) -> Option<String> {
        engine::web_url(&self.url()).and_then(|u| u.host_str().map(str::to_owned))
    }

    pub(super) fn send_privacy(&self, view: &WebView) {
        let p = &self.shared.profile;
        let guest = p.is_guest();
        let private = self.private(self.active());
        let s = self.shared.settings.borrow();
        let b = self.shared.blocker.borrow();
        let host = (!private).then(|| self.current_site()).flatten();
        let origin = (!private)
            .then(|| permissions::origin_of(&self.url()))
            .flatten();
        let denied = self
            .shared
            .denied
            .borrow()
            .recent()
            .cloned()
            .collect::<Vec<_>>();
        let more = denied.iter().map(|d| d.origin.as_str()).collect::<Vec<_>>();
        let sites = privacy::site_rows(&self.shared.permissions.borrow(), origin.as_deref(), &more);
        let stats = self.shared.stats.borrow();
        let security = self.view_state().security.as_str();
        let dashboard = protocol::snap_json("privacy", |out| {
            out.string("profile", &p.display_name());
            out.bool("guest", guest);
            out.object("stats", |o| {
                o.uint("allTime", stats.all_time_total());
                o.uint("session", self.shared.blocked.get());
                o.uint(
                    "currentSite",
                    host.as_deref().map_or(0, |h| stats.host_total(h)),
                );
                o.array("topSites", |a| {
                    for (site, n) in stats.top_sites(5) {
                        a.object(|o| {
                            o.string("host", site);
                            o.uint("count", n)
                        })
                    }
                });
                o.array("days", |a| {
                    for (day, n) in stats
                        .days()
                        .rev()
                        .take(7)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                    {
                        a.object(|o| {
                            o.string("day", day);
                            o.uint("count", n)
                        })
                    }
                });
            });
            if let Some(host) = &host {
                out.string("site", host);
                out.bool("blocking", b.is_blocking(host, false));
            } else {
                out.null("site");
                out.null("blocking")
            }
            out.string("security", security);
            out.string("tracking", s.tracking_prevention.key());
            out.string("trackingSetting", s.tracking_prevention.key());
            out.bool(
                "efficiencyActive",
                self.efficiency_active(s.efficiency_mode),
            );
            out.null("smartScreen");
            out.bool("blockerSetting", s.blocker_enabled);
            out.bool("sleeping", s.sleep_enabled);
            out.uint("sleepAfter", s.sleep_after_secs);
            privacy::write_permissions(out, &sites, &denied, permissions::now_secs());
            out.null("status");
        });
        let sources = Registry::load(p.root())
            .sources()
            .iter()
            .map(|src| protection::SourceRow {
                id: src.id.clone(),
                name: src.name.clone(),
                kind: src.kind,
                enabled: src.enabled,
                origin: src.origin.key(),
                url: match &src.origin {
                    Origin::Url(url) => url.clone(),
                    _ => String::new(),
                },
                rules: b.source_rule_count(&src.id),
                removable: src.removable(),
            })
            .collect();
        let data = protection::View {
            level: b.global_level(),
            cookie_notices: s.cookie_notices,
            retention: s.history_retention,
            website_appearance: s.website_appearance,
            force_dark: s.force_dark_websites,
            private_theme: s.private_theme,
            readable: settings::read_strict(&p.settings_file()).is_ok(),
            guest,
            current: host.map(|host| protection::CurrentSite {
                level: b.level_for(&host, false),
                cookies: b.cookie_notices_for(&host, false),
                host,
                private,
            }),
            sites: b.site_rules(),
            allow: s.blocker_allow.clone(),
            sources,
            blocked_page: self.page_blocks().try_into().unwrap_or(u32::MAX),
            blocked_session: self.shared.blocked.get(),
            result: self.shared.protection_result.borrow().clone(),
            busy: self.shared.source_busy.get(),
        };
        let options = protocol::snap_json("protection", |out| protection::write(out, &data));
        ui::send(
            view,
            &dashboard.into_iter().chain(options).collect::<Vec<_>>(),
        );
    }

    pub(super) fn privacy_command(self: &Rc<Self>, view: &WebView, f: PanelFields) {
        let result = if let Some(action) = privacy::map_command(&f) {
            use privacy::Action::*;
            let mut store = self.shared.permissions.borrow_mut();
            match action {
                Set {
                    origin,
                    kind,
                    decision,
                } => store.set(&origin, kind, decision),
                ResetSite(origin) => store.reset_site(&origin).map(|_| ()),
                ResetAll => store.reset_all().map(|_| ()),
                ClearDenied => {
                    self.shared.denied.borrow_mut().clear();
                    Ok(())
                }
            }
            .map(|_| "Permissions updated.".to_owned())
            .map_err(|e| e.to_string())
        } else if let Some(action) = protection::map_command(&f) {
            match action {
                Action::SiteLevel { site, level } => self.site_level(&site, level),
                Action::SiteCookies { site, hide } => self
                    .shared
                    .blocker
                    .borrow_mut()
                    .set_site_cookies(&site, hide)
                    .map(|_| "Cookie notice setting saved.".to_string())
                    .map_err(|e| e.to_string()),
                Action::SiteRemove(site) => self
                    .shared
                    .blocker
                    .borrow_mut()
                    .remove_site_rule(&site)
                    .map(|_| "Site rule removed.".to_string())
                    .map_err(|e| e.to_string()),
                Action::SourceToggle { .. }
                | Action::SourceAddUrl { .. }
                | Action::SourceAddFile { .. }
                | Action::SourceUpdate(_)
                | Action::SourceRemove(_) => return self.list_action(view, action),
                Action::DeleteData {
                    selection,
                    range,
                    logins_confirmed,
                } => return self.delete_data(view, selection, range, logins_confirmed),
                other => self
                    .save_settings(|s| protection::apply_to_settings(&other, s))
                    .map(|_| "Settings saved.".to_string()),
            }
        } else if f.a == "clear-stats" {
            self.shared.blocked.set(0);
            for w in self.shared.windows.borrow().iter() {
                w.blocks.borrow_mut().clear()
            }
            let mut stats = self.shared.stats.borrow_mut();
            stats.clear();
            stats
                .save(&self.shared.profile.privacy_stats_file())
                .map(|_| "Statistics cleared.".to_string())
                .map_err(|e| e.to_string())
        } else {
            return;
        };
        self.shared.record_result(result);
        self.shared.refresh_protection();
        self.send_privacy(view);
    }

    pub(super) fn site_level(
        &self,
        site: &str,
        level: Option<blocker::Level>,
    ) -> Result<String, String> {
        self.shared
            .blocker
            .borrow_mut()
            .set_site_level(site, level)
            .map(|_| "Site rule saved.".to_string())
            .map_err(|e| e.to_string())
    }

    pub(super) fn privacy_dialog(self: &Rc<Self>) {
        let Some(context) = &self.shared.ui else {
            return self.action("settings");
        };
        let dialog = gtk::Window::builder()
            .title("Privacy")
            .default_width(810)
            .default_height(680)
            .transient_for(&self.window)
            .destroy_with_parent(true)
            .modal(true)
            .build();
        let view = context.view(
            assets::PRIVACY_DIALOG_START_URL,
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[weak]
                dialog,
                move |v, cmd| {
                    match cmd {
                        Command::Ready => {
                            ui::send(v, &[w.view_state().theme_only().to_json()]);
                            w.send_privacy(v)
                        }
                        Command::Panel {
                            kind: PanelType::Privacy,
                            f,
                        } => w.privacy_command(v, f),
                        Command::Panel {
                            kind: PanelType::Panel,
                            f,
                        } if f.a == "dismiss" => dialog.close(),
                        Command::Escape => dialog.close(),
                        _ => {}
                    }
                }
            ),
        );
        self.present_dialog(&dialog, &view);
    }
}
