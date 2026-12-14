use super::*;
use crate::{history_model, productivity::HistoryEntry};
use host::history_page::{self as wire, Ack, Action, State};

impl Browser {
    fn history_state(&self) -> State {
        if self.shared.profile.is_guest() {
            State::Guest
        } else if self.shared.profile.history_enabled() {
            State::On
        } else {
            State::Off
        }
    }

    fn history_entry(&self, id: u32) -> Option<HistoryEntry> {
        if self.history_state() != State::On {
            return None;
        }
        let entries = productivity::search_history(
            &self.shared.profile.history_file(),
            &self.pages.history_query.borrow(),
            history_model::LIMIT,
        );
        let line = history_model::build_lines(&entries, now().offset_secs);
        wire::resolve(&line, id).map(|l| (l.timestamp, l.url.clone(), l.title.clone()))
    }

    fn history_snapshot(self: &Rc<Self>, view: &WebView, ack: Ack) {
        let query = self.pages.history_query.borrow().clone();
        let serial = self.pages.history_serial.get() + 1;
        self.pages.history_serial.set(serial);
        let generation = self.shared.history_generation.get();
        let state = self.history_state();
        let undo = state == State::On
            && self
                .pages
                .removed
                .borrow()
                .as_ref()
                .is_some_and(|(n, _)| *n == generation);
        let path = self.shared.profile.history_file();
        let time = now();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            view,
            async move {
                let snapshot = gio::spawn_blocking(move || {
                    let mut state = state;
                    let entries = if state == State::On {
                        productivity::search_history_strict(&path, &query, history_model::LIMIT)
                            .unwrap_or_else(|_| {
                                state = State::Error;
                                vec![]
                            })
                    } else {
                        vec![]
                    };
                    wire::snapshot_json(&wire::Snapshot {
                        state,
                        query: &query,
                        entries: &entries,
                        now: time.now,
                        offset_secs: time.offset_secs,
                        undo,
                        ack,
                    })
                })
                .await;
                if w.showing(&view) && w.pages.history_serial.get() == serial {
                    if generation != w.shared.history_generation.get() || state != w.history_state()
                    {
                        w.history_snapshot(&view, Ack::None)
                    } else if let Ok(message) = snapshot {
                        ui::send(&view, &[message])
                    }
                }
            }
        ));
    }

    pub(super) fn history_command(self: &Rc<Self>, view: &WebView, cmd: Command) {
        let action = match cmd {
            Command::Ready => Action::Refresh,
            Command::Panel {
                kind: PanelType::HistoryPage,
                f,
            } => match wire::map_command(&f) {
                Some(a) => a,
                None => return,
            },
            _ => return,
        };
        let mut ack = Ack::None;
        let path = self.shared.profile.history_file();
        let generation = self.shared.history_generation.get();
        match action {
            Action::Search(text) => {
                self.pages.history_query.replace(text);
            }
            Action::Open { id, new_tab } => {
                if let Some(url) = self.history_entry(id).and_then(|e| engine::web_url(&e.1)) {
                    return self.open_link(url, new_tab);
                }
            }
            Action::Remove(id) => {
                if let Some(entry) = self.history_entry(id) {
                    if matches!(
                        productivity::delete_history_entry(&path, &entry.1),
                        Ok(true)
                    ) {
                        self.pages.removed.replace(Some((generation, entry)));
                        ack = Ack::Removed
                    } else {
                        ack = Ack::Failed
                    }
                }
            }
            Action::Undo => {
                if let Some((n, (stamp, url, title))) = self.pages.removed.take()
                    && n == generation
                    && self.history_state() == State::On
                {
                    let result = productivity::read_history_strict(&path).and_then(|entries| {
                        if entries.iter().any(|e| e.1 == url) {
                            Ok(())
                        } else {
                            productivity::add_history_entry_at(&path, stamp, &url, &title)
                        }
                    });
                    ack = if result.is_ok() {
                        Ack::Restored
                    } else {
                        Ack::Failed
                    }
                }
            }
            Action::Privacy => return self.privacy_dialog(),
            Action::Settings => {
                return self.open_link(InternalPage::Settings(Some(Section::Privacy)).url(), true);
            }
            Action::Refresh => {}
        }
        self.history_snapshot(view, ack);
    }
}
