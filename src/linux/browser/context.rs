//! Keep WebKit's editing, media, accessibility and spelling commands. Add Bowser
//! actions bound to the original page, not whatever is active after a tab switch.
use super::*;
use crate::search_engines::SearchRequest;
use webkit6::{ContextMenu, ContextMenuItem as Item, HitTestResult};

const FIELD: &str = "org.bowser.insert";

pub(super) fn track_fields(content: &webkit6::UserContentManager) {
    content.add_script(&webkit6::UserScript::for_world(
        include_str!("context/field.js"),
        webkit6::UserContentInjectedFrames::TopFrame,
        webkit6::UserScriptInjectionTime::Start,
        FIELD,
        &["http://*/*", "https://*/*"],
        &[],
    ));
}

fn selection_label(engine: &str, text: &str) -> String {
    let mut chars = text.chars();
    let mut label: String = chars.by_ref().take(28).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    format!("Search {engine} for “{label}”")
}

impl Browser {
    fn page_item(
        self: &Rc<Self>,
        id: TabId,
        view: &WebView,
        name: &str,
        label: &str,
        pick: impl Fn(&Rc<Self>, &WebView) + 'static,
    ) -> Item {
        let action = gio::SimpleAction::new(name, None);
        let uri = view.uri();
        action.connect_activate(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            view,
            move |_, _| {
                if w.active() == id && w.view().as_ref() == Some(&view) && view.uri() == uri {
                    pick(&w, &view);
                }
            }
        ));
        Item::from_gaction(&action, label, None)
    }

    pub(super) fn website_menu(self: &Rc<Self>, id: TabId, view: &WebView) {
        view.connect_context_menu(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            false,
            move |v, menu, hit| {
                if w.views.borrow().get(&id) != Some(v) || hit.context_is_scrollbar() {
                    return false;
                }
                w.context_items(id, v, menu, hit)
            }
        ));
    }

    fn context_items(
        self: &Rc<Self>,
        id: TabId,
        view: &WebView,
        menu: &ContextMenu,
        hit: &HitTestResult,
    ) -> bool {
        let private = self.private(id);
        let personal = !private && !self.shared.profile.is_guest();
        let (editable, selection) = menu
            .user_data()
            .and_then(|data| data.get::<(bool, String)>())
            .unwrap_or_default();
        if hit.context_is_editable() && editable && personal {
            self.note_items(id, view, menu)
        }
        if let Some(url) = hit.link_uri().as_deref().and_then(engine::web_url) {
            self.link_items(id, view, menu, url, personal)
        }
        let engines = self.shared.engines.borrow();
        if let Some(image) = hit.image_uri().as_deref().and_then(engine::web_url)
            && let Some(engine) = engines.image_engine()
            && let Some(request) = engine.image_request(image.as_str())
        {
            let label = format!("Search for this image with {}", engine.name);
            menu.insert(
                &self.page_item(id, view, "bowser-image", &label, move |w, _| {
                    w.open_search(request.clone(), false)
                }),
                1,
            );
        }
        if !hit.context_is_selection() || selection.trim().is_empty() {
            return false;
        }
        let text = selection.split_whitespace().collect::<Vec<_>>().join(" ");
        let query: String = text.chars().take(256).collect();
        let engine = engines.effective(private);
        let label = selection_label(&engine.name, &query);
        let request = engine.request(&query);
        drop(engines);
        if personal
            && self.shared.ui.is_some()
            && !hit.context_is_editable()
            && !hit.context_is_image()
            && !hit.context_is_link()
            && let Some(price) = crate::currency::parse(&text)
        {
            let rows = vec![
                menu::item("copy", "Copy", "copy").hint("Ctrl+C"),
                menu::item("search", &label, "search").enabled(request.is_some()),
                menu::item("note", "Add selection to a new note", "note-add"),
                menu::item("select", "Select all", "").hint("Ctrl+A"),
            ];
            let uri = view.uri();
            self.menu_with_price("currency-selection", rows, Some(price), move |w, action| {
                let Some(view) = w.view().filter(|v| w.active() == id && v.uri() == uri) else {
                    return;
                };
                match action {
                    "copy" => w.window.clipboard().set_text(&selection),
                    "search" => {
                        if let Some(request) = &request {
                            w.open_search(request.clone(), true)
                        }
                    }
                    "note" => w.selection_note(false),
                    "select" => view.execute_editing_command("SelectAll"),
                    _ => {}
                }
            });
            return true;
        }
        if let Some(request) = request {
            menu.insert(
                &self.page_item(id, view, "bowser-search", &label, move |w, _| {
                    w.open_search(request.clone(), true)
                }),
                1,
            );
        }
        if personal && !hit.context_is_editable() {
            menu.insert(
                &self.page_item(
                    id,
                    view,
                    "bowser-note",
                    "Add selection to a new note",
                    |w, _| w.selection_note(false),
                ),
                2,
            );
        }
        false
    }

    fn open_search(self: &Rc<Self>, request: SearchRequest, selection: bool) {
        let before = self.active();
        let background = selection && self.shared.settings.borrow().address.selection_background;
        self.new_tab(self.private(before));
        self.search_request(request);
        if background {
            self.select(before);
        }
    }

    fn link_items(
        self: &Rc<Self>,
        id: TabId,
        view: &WebView,
        menu: &ContextMenu,
        url: Url,
        personal: bool,
    ) {
        let link = url.clone();
        menu.insert(
            &self.page_item(
                id,
                view,
                "bowser-tab",
                "Open link in new tab",
                move |w, _| {
                    let background = w.shared.settings.borrow().tabs.link_background;
                    w.follow(id, link.clone(), background, false)
                },
            ),
            0,
        );
        if personal {
            let link = url.clone();
            menu.insert(
                &self.page_item(
                    id,
                    view,
                    "bowser-private",
                    "Open link in private tab",
                    move |w, _| {
                        w.new_tab(true);
                        w.navigate(link.clone())
                    },
                ),
                1,
            );
            if let Some(root) = profile::app_data_dir() {
                let children = ContextMenu::new();
                for (i, name) in profile::list(&root).into_iter().enumerate() {
                    let Ok(p) = Profile::for_listed_name(&root, &name) else {
                        continue;
                    };
                    if p.root() == self.shared.profile.root() {
                        continue;
                    }
                    let link = url.clone();
                    children.append(&self.page_item(
                        id,
                        view,
                        &format!("profile-{i}"),
                        &p.display_name(),
                        move |w, _| {
                            if !profile::open_url_in(&p, &link) {
                                w.message("Could not open this profile.")
                            }
                        },
                    ));
                }
                if !children.items().is_empty() {
                    menu.insert(&Item::with_submenu("Open link in profile", &children), 2);
                }
            }
        }
        if self.tileable(id) {
            menu.insert(
                &self.page_item(
                    id,
                    view,
                    "bowser-split",
                    "Open link in split view",
                    move |w, _| {
                        if !w.tileable(id) {
                            return;
                        }
                        let private = w.private(id);
                        let other = {
                            let mut m = w.model.borrow_mut();
                            let tab = m.add(private, true);
                            m.tabs.set_url(tab, Some(url.as_str()));
                            tab
                        };
                        if let Some(layout) = crate::split_view::SplitView::new(
                            id,
                            other,
                            crate::split_view::Pane::Right,
                        ) {
                            w.display_layout(layout);
                        }
                    },
                ),
                1,
            );
        }
    }

    fn note_items(self: &Rc<Self>, id: TabId, view: &WebView, menu: &ContextMenu) {
        let Ok(book) = self.book() else { return };
        let children = ContextMenu::new();
        for note in book
            .ordered(book.sort)
            .into_iter()
            .filter(|n| !n.body.is_empty())
            .take(24)
        {
            let key = note.id;
            let title = note.title.chars().take(60).collect::<String>();
            children.append(&self.page_item(
                id,
                view,
                &format!("note-{key}"),
                &title,
                move |w, v| {
                    let Some(note) = w
                        .book()
                        .ok()
                        .and_then(|b| b.notes.into_iter().find(|n| n.id == key))
                    else {
                        return;
                    };
                    let Some(url) = v.uri() else { return };
                    let script = format!(
                        "{}({},{})",
                        include_str!("context/insert.js"),
                        serde_json::json!(url.as_str()),
                        serde_json::json!(note.body)
                    );
                    v.evaluate_javascript(
                        &script,
                        Some(FIELD),
                        None,
                        gio::Cancellable::NONE,
                        glib::clone!(
                            #[weak]
                            w,
                            move |result| if !result.is_ok_and(|v| v.to_boolean()) {
                                w.message("Choose a writable text field first.")
                            }
                        ),
                    );
                },
            ));
        }
        if !children.items().is_empty() {
            menu.insert(&Item::with_submenu("Insert note", &children), 1);
        }
    }
}
