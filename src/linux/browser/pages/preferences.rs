use super::*;
use crate::{
    chrome_host::{
        address_page as address, commands_page as keys, page_tools_page as tools,
        settings::{self as wire, Ack, Action},
    },
    commands,
    linux::updates::REVISION,
    workspace_rules,
};

mod files;
mod migration;
pub(super) mod passwords;
mod profile_manager;

impl Browser {
    fn settings_snapshot(&self, view: &WebView, ack: Ack, message: &str) {
        let p = &self.shared.profile;
        let s = self.shared.settings.borrow();
        let guest = p.is_guest();
        let channel = self.shared.channel.as_ref();
        let staged = channel.and_then(|c| c.ready_version());
        let check_result = self.shared.check_result.get();
        let version = format!("{}-{}", env!("CARGO_PKG_VERSION"), REVISION.trim());
        let default_browser =
            match gio::AppInfo::default_for_uri_scheme("http").and_then(|a| a.id()) {
                Some(id) if id == "bowser.desktop" => "yes",
                Some(_) => "no",
                None => "unknown",
            };
        let snapshot = wire::snapshot_json(&wire::Snapshot {
            settings: &s,
            readable: settings::read_strict(&p.settings_file()).is_ok(),
            custom_search: !crate::navigation::SearchProvider::from_config(
                None,
                &p.search_provider_file(),
            )
            .is_default(),
            efficiency_active: self.efficiency_active(s.efficiency_mode),
            auto_update: channel.is_some_and(|c| c.enabled()),
            history_enabled: p.history_enabled(),
            guest,
            profile: &p.display_name(),
            avatar: &profile::ProfileMetadata::load(p).avatar_glyph(&p.display_name()),
            version: &version,
            update: if channel.is_none() {
                "unavailable"
            } else if staged.is_some() {
                "ready"
            } else if self.shared.checking.get() {
                "checking"
            } else {
                "idle"
            },
            update_version: staged.as_deref().unwrap_or_default(),
            last_check: match check_result {
                "staged" => "other",
                other => other,
            },
            check_result,
            ack,
            error: message,
            default_browser,
            download_dir: &self
                .shared
                .download_dir()
                .unwrap_or_default()
                .to_string_lossy(),
            download_ask: s.ask_download_location,
            workspace_rules: workspace_rules::load(p.root())
                .into_iter()
                .map(|r| (r.site, r.workspace))
                .collect(),
            workspace_names: self
                .model
                .borrow()
                .spaces
                .all()
                .iter()
                .map(|w| w.name().to_string())
                .collect(),
            profiles: wire::profile_rows(Some(p)),
        });
        ui::send(view, &[snapshot]);
    }

    fn address_settings(&self, view: &WebView, result: Option<Result<(), String>>) {
        let message = address::snapshot_json(&address::Snapshot {
            settings: &self.shared.settings.borrow().address,
            engines: &self.shared.engines.borrow(),
            folders: &address::folders_of(&self.shared.bookmarks.borrow()),
            guest: self.shared.profile.is_guest(),
            ack: match result {
                None => address::Ack::None,
                Some(Ok(())) => address::Ack::Saved,
                _ => address::Ack::Failed,
            },
            error: result
                .as_ref()
                .and_then(|r| r.as_ref().err())
                .map_or("", String::as_str),
        });
        ui::send(view, &[message]);
    }

    fn change_address(self: &Rc<Self>, action: address::Action) -> Result<(), String> {
        use address::EngineOp;
        match action {
            address::Action::Set { key, value } => {
                self.save_settings(|s| s.address.set(&key, &value))
            }
            address::Action::Engine(op) => {
                let mut store = self.shared.engines.borrow().clone();
                match op {
                    EngineOp::Add(engine) => store.add(engine).map(|_| ()),
                    EngineOp::Update(id, engine) => store.update(&id, engine),
                    EngineOp::Remove(id) => store.remove(&id),
                    EngineOp::Move(id, index) => store.move_to(&id, index),
                    EngineOp::Default(id) => store.set_default(&id),
                    EngineOp::Private(id) => store.set_private(&id),
                    EngineOp::Image(id) => store.set_image(&id),
                    EngineOp::Restore => {
                        store.restore_defaults();
                        Ok(())
                    }
                }
                .map_err(|e| e.to_string())?;
                store
                    .save(self.shared.profile.root())
                    .map_err(|e| e.to_string())?;
                let legacy = crate::search_engines::legacy_of_id(store.default_id());
                self.shared.engines.replace(store);
                for w in self.shared.windows.borrow().iter() {
                    w.refresh_controls();
                }
                if legacy.is_some() {
                    self.save_settings(|s| {
                        s.search_engine = legacy;
                        true
                    })?
                }
                Ok(())
            }
        }
    }

    fn keys_settings(
        &self,
        view: &WebView,
        ack: keys::Ack,
        error: &str,
        conflict: Option<(&str, &str, &str)>,
    ) {
        let status = keys::Status {
            ack,
            error,
            conflict,
        };
        ui::send(
            view,
            &[keys::snapshot_json(status, &commands::live().store)],
        );
    }

    fn change_keys(self: &Rc<Self>, view: &WebView, action: keys::Action) {
        use keys::Outcome;
        let mut store = commands::live().store.clone();
        let result = match keys::apply(&mut store, &action) {
            Outcome::Saved => commands::save_and_install(store).map(|_| ()),
            Outcome::Capture(on) => return commands::set_capturing(on),
            Outcome::Conflict {
                chord,
                owner,
                label,
            } => {
                return self.keys_settings(
                    view,
                    keys::Ack::Conflict,
                    "",
                    Some((&chord, &owner, &label)),
                );
            }
            Outcome::Failed(error) => Err(error),
            Outcome::CheatSheet => return self.shortcut_sheet(),
            Outcome::Test(chain) => self.run_chain(&chain),
        };
        match result {
            Ok(()) => {
                self.refresh_controls();
                self.keys_settings(view, keys::Ack::Saved, "", None)
            }
            Err(error) => self.keys_settings(view, keys::Ack::Failed, &error, None),
        }
    }

    pub(in crate::linux::browser) fn refresh_settings(&self) {
        if let Some(view) = self.stack.visible_child().and_downcast::<WebView>()
            && view.uri().as_deref() == Some(assets::SETTINGS_START_URL)
        {
            self.settings_snapshot(&view, Ack::None, "");
        }
    }

    fn answer(&self, view: &WebView, result: Result<(), String>) {
        if self.showing(view) {
            match result {
                Ok(()) => self.settings_snapshot(view, Ack::Saved, ""),
                Err(message) => self.settings_snapshot(view, Ack::Failed, &message),
            }
        }
    }

    pub(super) fn settings_command(
        self: &Rc<Self>,
        view: &WebView,
        cmd: Command,
        section: Option<Section>,
        vault: &Rc<passwords::Page>,
    ) {
        let f = match cmd {
            Command::Ready => {
                self.settings_snapshot(view, Ack::None, "");
                self.ocr_settings(view, None);
                if section == Some(Section::Passwords) {
                    vault.refresh(self, view)
                }
                self.send_extensions(view, host::extensions_page::Ack::None, "");
                self.send_privacy(view);
                self.address_settings(view, None);
                self.keys_settings(view, keys::Ack::None, "", None);
                ui::send(
                    view,
                    &[
                        tools::snapshot_json(
                            &self.shared.settings.borrow().page_tools,
                            self.shared.profile.is_guest(),
                            tools::Ack::None,
                            "",
                        ),
                        wire::go_json(section),
                    ],
                );
                return;
            }
            Command::Panel {
                kind: PanelType::Privacy,
                f,
            } => return self.privacy_command(view, f),
            Command::Panel {
                kind: PanelType::Settings,
                f,
            } => f,
            _ => return,
        };
        if let Some(action) = wire::map_command(&f) {
            match action {
                Action::Section(section) => {
                    if section == Some(Section::Passwords) {
                        vault.refresh(self, view)
                    }
                    let id = self.active();
                    let page = InternalPage::Settings(section);
                    self.model
                        .borrow_mut()
                        .tabs
                        .set_url(id, Some(page.url().as_str()));
                    self.update(id, true);
                    self.changed();
                    ui::send(view, &[wire::go_json(section)]);
                }
                Action::Import => self.start_import(view, vault, None),
                Action::ImportFrom(browser) => self.start_import(view, vault, Some(browser)),
                Action::OpenFeeds => self.show_feeds(),
                Action::Privacy => self.privacy_dialog(),
                Action::OpenToolbar => self.dock_panel("toolbar"),
                Action::Refresh => {
                    self.settings_snapshot(view, Ack::None, "");
                    self.send_extensions(view, host::extensions_page::Ack::None, "");
                }
                Action::ThemeExport
                | Action::ThemeImport
                | Action::DownloadFolder
                | Action::BackupExport(_)
                | Action::BackupImport(_) => self.settings_file(view, action),
                Action::Profile(profile) => self.profile_command(view, profile),
                other => self.answer(view, self.settings_action(other)),
            }
        } else if let Some(url) = extensions::store_url(&f) {
            self.open_link(url, true);
        } else if let Some(action) = host::extensions_page::map_command(&f) {
            self.extension_command(view, action);
        } else if let Some(action) = host::passwords_page::map_command(&f) {
            vault.command(self, view, action);
        } else if let Some(action) = address::map_command(&f) {
            self.address_settings(view, Some(self.change_address(action)));
        } else if f.a == "ocrlang"
            && f.text.is_some()
            && f.id.is_none()
            && f.on.is_none()
            && f.url.is_none()
            && f.n.is_none()
            && f.before.is_none()
            && f.parent.is_none()
        {
            self.ocr_settings(view, f.text);
        } else if let Some(change) = tools::map_command(&f) {
            let result = self.save_settings(|s| s.page_tools.set(&change.key, &change.value));
            ui::send(
                view,
                &[tools::snapshot_json(
                    &self.shared.settings.borrow().page_tools,
                    self.shared.profile.is_guest(),
                    if result.is_ok() {
                        tools::Ack::Saved
                    } else {
                        tools::Ack::Failed
                    },
                    &result.err().unwrap_or_default(),
                )],
            );
        } else if let Some(action) = keys::map_command(&f) {
            self.change_keys(view, action)
        }
    }

    fn settings_action(self: &Rc<Self>, action: Action) -> Result<(), String> {
        let p = &self.shared.profile;
        match action {
            Action::Save(text) => self.save_settings(|s| wire::apply_page_save(s, &text)),
            Action::Reset => self.save_settings(|s| {
                *s = Settings::default();
                true
            }),
            Action::TabOption(text) => {
                self.save_settings(|s| crate::tab_options::apply_assignment(s, &text))
            }
            Action::ThemeOption(text) => {
                self.save_settings(|s| crate::theme_custom::apply_assignment(s, &text))
            }
            Action::BarOption(text) => {
                self.save_settings(|s| crate::toolbar_prefs::apply_assignment(s, &text))
            }
            Action::ThemeReset => self.save_settings(|s| {
                crate::theme_custom::reset(s);
                true
            }),
            Action::OpenFile => {
                if !p.settings_file().exists() {
                    self.save_settings(|_| true)?;
                }
                gio::AppInfo::launch_default_for_uri(
                    &gio::File::for_path(p.settings_file()).uri(),
                    None::<&gio::AppLaunchContext>,
                )
                .map_err(|e| e.to_string())
            }
            Action::SetDefault => {
                let app = gio::DesktopAppInfo::new("bowser.desktop")
                    .ok_or("Install Bowser with its desktop entry first.")?;
                for kind in [
                    "x-scheme-handler/http",
                    "x-scheme-handler/https",
                    "text/html",
                    "application/xhtml+xml",
                ] {
                    app.set_as_default_for_type(kind)
                        .map_err(|e| e.to_string())?;
                }
                Ok(())
            }
            Action::History(on) if !p.is_guest() => {
                p.set_history_enabled(on).map_err(|e| e.to_string())?;
                self.shared
                    .history_generation
                    .set(self.shared.history_generation.get() + 1);
                Ok(())
            }
            Action::AutoUpdate(on) => {
                self.shared
                    .channel
                    .as_ref()
                    .ok_or("Updates need an installed copy of Bowser.")?
                    .enable(on)?;
                if on {
                    self.shared.check_updates(true)
                }
                Ok(())
            }
            Action::CheckUpdates => {
                self.shared.check_updates(false);
                Ok(())
            }
            Action::RestartUpdate => {
                if self
                    .shared
                    .channel
                    .as_ref()
                    .and_then(|c| c.ready_version())
                    .is_some()
                {
                    self.restart(&self.can_restart()?);
                    Ok(())
                } else {
                    Err("No update is ready to install.".into())
                }
            }
            Action::DownloadAsk(on) => self.save_settings(|s| {
                s.ask_download_location = on;
                true
            }),
            Action::TranslateOffer(on) => self.save_settings(|s| {
                s.translate_offer = on;
                true
            }),
            Action::TranslateAuto(on) => self.save_settings(|s| {
                s.translate_auto = on;
                true
            }),
            Action::TranslateTarget(value) => self.save_settings(|s| {
                if let Some(lang) = settings::parse_translate_target(&value) {
                    s.translate_target = lang;
                    true
                } else {
                    false
                }
            }),
            Action::WorkspaceRuleAdd { site, workspace } => {
                let mut rules = workspace_rules::load(p.root());
                workspace_rules::add(&mut rules, &site, &workspace).map_err(|e| e.message())?;
                workspace_rules::save(p.root(), &rules).map_err(|e| e.to_string())?;
                self.shared.rules.replace(rules);
                Ok(())
            }
            Action::WorkspaceRuleRemove(site) => {
                let mut rules = workspace_rules::load(p.root());
                workspace_rules::remove(&mut rules, &site);
                workspace_rules::save(p.root(), &rules).map_err(|e| e.to_string())?;
                self.shared.rules.replace(rules);
                Ok(())
            }
            Action::WelcomeDone
                if internal_page::parse_input(&self.url())
                    == Some(InternalPage::Settings(Some(Section::Welcome))) =>
            {
                let _ = p.remember_import_offer_choice();
                let id = self.active();
                self.model.borrow_mut().tabs.set_url(id, None);
                self.switch();
                Ok(())
            }
            _ => Err("This option is unavailable.".into()),
        }
    }
}
