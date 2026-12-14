use super::*;
use history_model::Action;

impl Browser {
    pub(in crate::linux::browser) fn dock_history(self: &Rc<Self>) {
        let Some(view) = self.dock_view("history") else {
            return;
        };
        let path = self.shared.profile.history_file();
        let query = self.dock.history.borrow().query.clone();
        let rev = self.dock.revision.get().wrapping_add(1);
        self.dock.revision.set(rev);
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            view,
            async move {
                let t = pages::now();
                let result = gio::spawn_blocking(move || {
                    let entries =
                        productivity::search_history_strict(&path, &query, history_model::LIMIT)?;
                    let message =
                        history::snapshot(&entries, &query, t.now, t.offset_secs);
                    Ok::<_, std::io::Error>((entries, message))
                })
                .await;
                if !w.panel_is(&view) || w.dock.revision.get() != rev {
                    return;
                }
                match result {
                    Ok(Ok((entries, message))) => {
                        w.dock
                            .history
                            .borrow_mut()
                            .rebuild(&entries, t.now, t.offset_secs);
                        ui::send(&view, &[message]);
                    }
                    _ => w.message("The history file could not be read."),
                }
            }
        ));
    }

    fn history_edit(self: &Rc<Self>, edit: impl FnOnce(&Path) -> std::io::Result<()>) {
        self.shared
            .history_generation
            .set(self.shared.history_generation.get() + 1);
        if let Err(e) = edit(&self.shared.profile.history_file()) {
            self.message(&e.to_string());
            return;
        }
        self.shared.recent.take();
        for w in self.shared.windows.borrow().iter() {
            w.dock_history();
        }
    }

    pub(super) fn history_panel_action(self: &Rc<Self>, f: PanelFields) {
        let Some(action) = history::map_command(&mut self.dock.history.borrow_mut(), f) else {
            return;
        };
        match action {
            Action::Redraw => self.dock_history(),
            Action::Dismiss => self.close_dock(),
            Action::Open { url, new_tab } => self.open_from_panel(&url, new_tab),
            Action::RemoveEntry { url } => {
                self.history_edit(|path| productivity::delete_history_entry(path, &url).map(|_| ()))
            }
            Action::RemoveSite { host } => self.confirm(
                &format!("Remove all visits to {host}?"),
                "Remove",
                move |w| {
                    w.history_edit(|path| {
                        productivity::delete_history_for_host(path, &host).map(|_| ())
                    })
                },
            ),
            Action::ClearRange(range) => self.confirm(
                &format!(
                    "Clear browsing history for {}?",
                    range.label().to_lowercase()
                ),
                "Clear",
                move |w| {
                    let now = pages::now();
                    w.history_edit(|path| {
                        crate::address_runtime::clear_typed_in(w.shared.profile.root())?;
                        match range.bounds(now.now, now.offset_secs) {
                            Some((start, end)) => {
                                productivity::delete_history_range(path, start, end).map(|_| ())
                            }
                            None => productivity::clear_history(path),
                        }
                    })
                },
            ),
        }
    }
}
