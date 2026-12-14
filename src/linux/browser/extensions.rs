//! WebKit user scripts run in a separate world per extension. Private tabs,
//! guest profiles, web panels, the agent and browser controls never install them.
use super::*;
use crate::{
    chrome_host::extensions_page as wire,
    extensions::{self, Catalog, Package, Script, Timing},
};
use std::sync::Arc;
use webkit6::{
    UserContentInjectedFrames as Frames, UserContentManager, UserScript,
    UserScriptInjectionTime as When, UserStyleLevel, UserStyleSheet,
};
mod install;
mod page;

pub(super) struct Runtime {
    catalog: Rc<RefCell<Catalog>>,
    windows: RefCell<Vec<(String, glib::WeakRef<gtk::Window>)>>,
}

fn scopes(rule: &Script) -> (Frames, Vec<&str>, Vec<&str>) {
    (
        if rule.frames {
            Frames::AllFrames
        } else {
            Frames::TopFrame
        },
        rule.allow.iter().map(String::as_str).collect(),
        rule.block.iter().map(String::as_str).collect(),
    )
}

fn bootstrap(package: &Package) -> String {
    let source = serde_json::to_string(&package.config).unwrap();
    format!(
        "{}('{}',{source},{});",
        include_str!("extensions/runtime.js"),
        package.id,
        package.storage
    )
}

impl Runtime {
    pub(super) fn new(profile: &Profile) -> Self {
        Self {
            catalog: Rc::new(RefCell::new(Catalog::open(
                profile.root(),
                profile.is_guest(),
            ))),
            windows: RefCell::default(),
        }
    }

    fn bind(&self, manager: &UserContentManager, p: &Package, world: Option<&str>) {
        if !p.storage || !manager.register_script_message_handler_with_reply(&p.id, world) {
            return;
        }
        let id = p.id.clone();
        let weak = Rc::downgrade(&self.catalog);
        manager.connect_script_message_with_reply_received(Some(&p.id), move |_, value, reply| {
            let (Some(state), Some(context)) = (weak.upgrade(), value.context()) else {
                reply.return_error_message("Extension is unavailable.");
                return true;
            };
            if !value.is_string() {
                reply.return_error_message("Invalid storage request.");
                return true;
            }
            match state.borrow().storage_request(&id, &value.to_str()) {
                Ok(result) => reply.return_value(&webkit6::javascriptcore::Value::new_string(
                    &context,
                    Some(&result.to_string()),
                )),
                Err(error) => reply.return_error_message(&error),
            }
            true
        });
    }

    pub(super) fn scripts(&self, manager: &UserContentManager) {
        for p in self.catalog.borrow().active() {
            let world = format!("org.bowser.extension.{}", p.id);
            self.bind(manager, p, Some(&world));
            for rule in &p.scripts {
                if rule.js.is_empty() {
                    continue;
                }
                let (frames, allow, block) = scopes(rule);
                let add = |source: &str, when| {
                    manager.add_script(&UserScript::for_world(
                        source, frames, when, &world, &allow, &block,
                    ))
                };
                add(&bootstrap(p), When::Start);
                let when = match rule.when {
                    Timing::Start => When::Start,
                    Timing::End | Timing::Idle => When::End,
                };
                for path in &rule.js {
                    add(p.code(path), when);
                }
            }
        }
    }

    pub(super) fn styles(&self, manager: &UserContentManager) {
        for p in self.catalog.borrow().active() {
            let world = format!("org.bowser.extension.{}", p.id);
            for rule in &p.scripts {
                let (frames, allow, block) = scopes(rule);
                for path in &rule.css {
                    manager.add_style_sheet(&UserStyleSheet::for_world(
                        p.code(path),
                        frames,
                        UserStyleLevel::Author,
                        &world,
                        &allow,
                        &block,
                    ));
                }
            }
        }
    }

    pub(super) fn button(&self, private: bool, url: &str) -> String {
        let catalog = self.catalog.borrow();
        if !private && catalog.error.is_none() && crate::crx_fetch::parse_listing_url(url).is_ok() {
            return wire::listing_button_json();
        }
        let names = catalog
            .active()
            .filter(|p| !private && p.popup.is_some())
            .map(|p| p.manifest.name.as_str())
            .collect::<Vec<_>>();
        wire::button_json(&names)
    }

    fn close_pages(&self, id: &str) {
        self.windows.borrow_mut().retain(|(owner, weak)| {
            let Some(page) = weak.upgrade() else {
                return false;
            };
            if owner != id {
                return true;
            }
            page.destroy();
            false
        });
    }
}

impl Browser {
    pub(super) fn extensions_button(self: &Rc<Self>) {
        if self.private(self.active()) {
            return;
        }
        if let Some(view) = self.view()
            && let Some(url) = view.uri()
            && let Ok((store, id)) = crate::crx_fetch::parse_listing_url(&url)
        {
            return self.store_install(&view, store, id);
        }
        let popups = self
            .shared
            .extensions
            .catalog
            .borrow()
            .active()
            .filter(|p| p.popup.is_some())
            .cloned()
            .collect::<Vec<_>>();
        let open = |w: &Rc<Self>, id: &str| {
            if let Err(error) = w.extension_page(id, false) {
                w.message(&error)
            }
        };
        match popups.as_slice() {
            [] => (),
            [only] => open(self, &only.id),
            items => {
                let rows = items
                    .iter()
                    .map(|p| menu::item(&p.id, &p.manifest.name, "puzzle"))
                    .collect();
                self.menu_list("tab", rows, open)
            }
        }
    }

    pub(super) fn send_extensions(&self, view: &WebView, ack: wire::Ack, error: &str) {
        let catalog = self.shared.extensions.catalog.borrow();
        let status = wire::Status {
            readable: catalog.error.is_none(),
            busy: "",
            ack,
            error: catalog.error.as_deref().unwrap_or(error),
        };
        super::super::ui::send(view, &[wire::snapshot_json(status, &catalog.entries())]);
    }

    fn changed_extensions(&self, sender: &WebView, ack: wire::Ack) {
        for w in self.shared.windows.borrow().iter() {
            for (&id, view) in w.views.borrow().iter() {
                if !w.private(id)
                    && let Some(m) = view.user_content_manager()
                {
                    self.shared.configure_content(&m, false);
                    self.shared
                        .configure_site(&m, false, &view.uri().unwrap_or_default());
                }
            }
            w.refresh_controls();
            if let Some(view) = w.stack.visible_child().and_downcast::<WebView>()
                && view.uri().as_deref() == Some(crate::chrome_host::assets::SETTINGS_START_URL)
            {
                w.send_extensions(
                    &view,
                    if sender == &view {
                        ack
                    } else {
                        wire::Ack::None
                    },
                    "",
                )
            }
        }
    }

    pub(super) fn extension_command(self: &Rc<Self>, view: &WebView, action: wire::Action) {
        use wire::{Ack, Action};
        if self.shared.profile.is_guest() || self.private(self.active()) {
            return;
        }
        let runtime = &self.shared.extensions;
        let (id, on, ack) =
            match action {
                Action::Install | Action::InstallCrx => {
                    return self.choose_extension(view, action == Action::InstallCrx);
                }
                Action::SetEnabled { id, on } => {
                    (id, Some(on), if on { Ack::Enabled } else { Ack::Disabled })
                }
                Action::Remove(id) => (id, None, Ack::Removed),
                Action::Popup(ref id) | Action::Options(ref id) => {
                    if let Err(e) = self.extension_page(id, matches!(action, Action::Options(_))) {
                        self.send_extensions(view, Ack::Failed, &e)
                    }
                    return;
                }
                Action::CheckUpdate(_) => return self.send_extensions(
                    view,
                    Ack::Failed,
                    "For a local extension, review and install the new package from its author.",
                ),
            };
        let result = runtime.catalog.borrow_mut().set(&id, on);
        if on != Some(true) {
            runtime.close_pages(&id)
        }
        match result {
            Ok(()) => self.changed_extensions(view, ack),
            Err(e) => self.send_extensions(view, Ack::Failed, &e),
        }
    }
}

pub(super) fn store_url(f: &crate::chrome_host::protocol::PanelFields) -> Option<Url> {
    if f.on.is_some()
        || f.id.is_some()
        || f.parent.is_some()
        || f.before.is_some()
        || f.n.is_some()
        || f.url.is_some()
    {
        return None;
    }
    let target = match (f.a.as_str(), f.text.as_deref()) {
        ("storeopen", None) | ("storebrowse", Some("chrome") | None) => {
            crate::crx_fetch::BROWSE_URL
        }
        ("storebrowse", Some("edge")) => crate::crx_fetch::EDGE_BROWSE_URL,
        _ => return None,
    };
    Url::parse(target).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chrome_host::protocol::PanelFields;

    #[test]
    fn store_buttons_only_open_the_two_built_in_locations() {
        let mut f = PanelFields {
            a: "storeopen".into(),
            ..PanelFields::default()
        };
        assert_eq!(
            store_url(&f).unwrap().host_str(),
            Some("chromewebstore.google.com")
        );
        f.a = "storebrowse".into();
        f.text = Some("edge".into());
        assert_eq!(
            store_url(&f).unwrap().host_str(),
            Some("microsoftedge.microsoft.com")
        );
        f.url = Some("https://example.org".into());
        assert!(store_url(&f).is_none());
        f.url = None;
        f.text = Some("https://example.org".into());
        assert!(store_url(&f).is_none());
    }
}
