use super::*;
use marks::Action;

impl Browser {
    pub(in crate::linux::browser) fn redraw_bookmarks(&self, error: &str) {
        let Some(view) = self.dock_view("bookmarks") else {
            return;
        };
        let undo = self.dock.undo.borrow();
        let state = marks::View {
            query: &self.dock.marks_query.borrow(),
            single_click: self.shared.settings.borrow().address.panel_single_click,
            expanded: Some(&self.dock.expanded.borrow()),
            error,
            undo: undo
                .as_ref()
                .and_then(Removed::root)
                .map_or("", |b| &b.title),
            can_add_current: engine::web_url(&self.url()).is_some(),
        };
        let data = marks::snapshot_view(&self.shared.bookmarks.borrow(), &state, |host| {
            self.bookmark_icon(host)
        });
        ui::send(&view, &[data]);
    }

    pub(in crate::linux::browser) fn open_bookmarks(self: &Rc<Self>, links: Vec<String>) {
        let threshold = self.shared.settings.borrow().address.confirm_open;
        let confirm = threshold > 0 && links.len() >= threshold as usize;
        let prompt = format!("Open {} bookmarks in new tabs?", links.len());
        let run = move |w: &Rc<Self>| {
            let private = w.private(w.active());
            let mut model = w.model.borrow_mut();
            let mut first = None;
            for url in links.iter().filter_map(|s| engine::web_url(s)) {
                let id = model.add(private, false);
                model.tabs.set_url(id, Some(url.as_str()));
                first.get_or_insert(id);
            }
            drop(model);
            if let Some(id) = first {
                w.select(id)
            }
        };
        if confirm {
            self.confirm(&prompt, "Open", run)
        } else {
            run(self)
        }
    }

    pub(super) fn dock_bookmarks(self: &Rc<Self>, f: PanelFields) {
        let Some(action) = marks::map_command(&self.shared.bookmarks.borrow(), f) else {
            return;
        };
        if action.mutates() {
            match self.mutate_bookmark(action) {
                Ok(()) => self.bookmarks_changed(),
                Err(e) => self.redraw_bookmarks(&e),
            }
            return;
        }
        match action {
            Action::Search(q) => {
                self.dock.marks_query.replace(q);
            }
            Action::Expand { id, open } => {
                let mut expanded = self.dock.expanded.borrow_mut();
                if open {
                    expanded.insert(id);
                } else {
                    expanded.remove(&id);
                }
            }
            Action::Copy(url) => self.window.clipboard().set_text(&url),
            Action::Open { url, new_tab } => {
                let new = new_tab || self.shared.settings.borrow().address.bookmark_new_tab;
                return self.open_from_panel(&url, new);
            }
            Action::OpenAll(links) => return self.open_bookmarks(links),
            _ => return,
        }
        self.redraw_bookmarks("")
    }
    pub(in crate::linux::browser) fn mutate_bookmark(&self, action: Action) -> Result<(), String> {
        let root = self.shared.profile.root();
        let mut store = BookmarkStore::load(root).map_err(|e| e.to_string())?;
        let removed = match action {
            Action::Undo => {
                let undo = self
                    .dock
                    .undo
                    .borrow()
                    .clone()
                    .ok_or("Nothing to restore.")?;
                store.restore(undo).map_err(|e| e.to_string())?;
                None
            }
            Action::AddCurrent { parent } => {
                let url = engine::web_url(&self.url()).ok_or("Open a website first.")?;
                let title = self
                    .model
                    .borrow()
                    .tabs
                    .get(self.active())
                    .map(|t| t.title.clone())
                    .unwrap_or_default();
                marks::mutate(
                    &mut store,
                    Action::AddLink {
                        parent,
                        title,
                        url: url.into(),
                    },
                )?
            }
            other => marks::mutate(&mut store, other)?,
        };
        store.save(root).map_err(|e| e.to_string())?;
        self.dock.undo.replace(removed);
        Ok(())
    }
}
