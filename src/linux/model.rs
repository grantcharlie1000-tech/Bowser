use crate::{
    session::{self, Session, SessionSplit},
    split_view::{Remains, SplitView},
    tab_state::{self, TabExtra},
    tabs::{Placement, TabId, TabList},
    workspaces::{WorkspaceId, WorkspaceSet},
};
use std::collections::{HashMap, HashSet};
use url::Url;

mod groups;
pub struct Model {
    pub groups: groups::Groups,
    pub tabs: TabList,
    pub spaces: WorkspaceSet,
    pub private: HashSet<TabId>,
    pub split: Option<SplitView>,
    pub parked: Option<SplitView>,
    pub closed: Vec<String>,
    pub extra: HashMap<TabId, TabExtra>,
    pub recent: Vec<TabId>,
}

impl Model {
    pub fn restore(saved: &Session, spaces: Option<WorkspaceSet>) -> Self {
        let mut tabs = TabList::new();
        let mut ids = vec![];
        for (i, page) in saved.tabs.iter().enumerate() {
            let id = if i == 0 {
                tabs.active()
            } else {
                tabs.add(false)
            };
            tabs.set_url(id, Some(&page.url));
            tabs.set_title(id, &page.title);
            tabs.set_pinned(id, page.pinned);
            ids.push(id);
        }
        let active = ids.get(saved.active).copied().unwrap_or(tabs.active());
        tabs.select(active);
        let mut spaces = spaces.unwrap_or_else(|| WorkspaceSet::new("Default", active));
        let restored = ids.iter().map(|&t| Some(t)).collect::<Vec<_>>();
        let live = tabs.iter().map(|t| t.id).collect::<Vec<_>>();
        spaces.rebind(&restored, &live, active, || tabs.add(false));
        let split = saved
            .split
            .and_then(|s| s.restore(&restored))
            .filter(|view| {
                view.contains(active)
                    && view
                        .tabs()
                        .all(|id| spaces.workspace_for(id) == spaces.workspace_for(active))
            });
        let mut extra = ids
            .iter()
            .copied()
            .zip(&saved.tabs)
            .map(|(id, tab)| {
                (
                    id,
                    TabExtra {
                        last_used: tab.used,
                        keep_awake: tab.awake,
                        ..Default::default()
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        let mut recent = ids.clone();
        recent.retain(|&id| id != active);
        recent.sort_by_key(|id| extra[id].last_used);
        recent.push(active);
        extra.entry(active).or_default().last_used = tab_state::unix_now();
        Self {
            groups: groups::Groups::restore(saved, &ids),
            extra,
            recent,
            tabs,
            spaces,
            private: HashSet::new(),
            split,
            parked: None,
            closed: Vec::new(),
        }
    }

    pub fn snapshot(&self) -> (Session, WorkspaceSet) {
        let mut saved = Session::empty();
        let mut ids = vec![];
        for tab in self.tabs.iter().filter(|t| !self.private.contains(&t.id)) {
            let Some(url) = tab
                .url
                .as_deref()
                .and_then(|s| Url::parse(s).ok())
                .and_then(|url| session::persistable_url(&url))
            else {
                continue;
            };
            if tab.id == self.tabs.active() {
                saved.active = ids.len()
            }
            ids.push(tab.id);
            saved.tabs.push(session::SessionTab {
                url,
                title: tab.title.chars().take(session::MAX_TITLE_CHARS).collect(),
                pinned: tab.pinned,
                used: self.extra.get(&tab.id).map_or(0, |e| e.last_used),
                group: None,
                awake: self.extra.get(&tab.id).is_some_and(|e| e.keep_awake),
            });
            if ids.len() == session::MAX_TABS {
                break;
            }
        }
        if let Some(view) = self.split {
            let indexes = ids.iter().enumerate().map(|(n, &id)| (id, n)).collect();
            saved.split = SessionSplit::from_view(view, &indexes);
            if let Some(split) = saved.split {
                let i = usize::from(!split.focused_left);
                saved.active = if split.focused_trail {
                    split.trail[i].unwrap()
                } else {
                    [split.left, split.right][i]
                };
            }
        }
        self.groups.save(&mut saved, &ids);
        let mut spaces = self.spaces.without_tabs(&self.private);
        spaces.set_session_order(&ids);
        (saved, spaces)
    }

    pub fn select(&mut self, id: TabId) {
        let Some(space) = self.spaces.workspace_for(id) else {
            return;
        };
        let _ = self.spaces.switch_to(space);
        let _ = self.spaces.select_tab(id);
        self.tabs.select(id);
        self.recent.retain(|&old| old != id);
        self.recent.push(id);
        let e = self.extra.entry(id).or_default();
        e.last_used = tab_state::unix_now();
        e.seen();
        // One joined strip entry survives a visit to an unrelated tab.
        if let Some(mut view) = self.split.take().or(self.parked.take())
            && view
                .tabs()
                .all(|t| self.spaces.workspace_for(t) == self.spaces.workspace_for(view.left))
        {
            if let Some(pane) = view.pane_for(id) {
                view.focus(pane);
                self.split = Some(view);
            } else {
                self.parked = Some(view);
            }
        }
    }

    pub fn new_space(&mut self, name: &str) -> Option<TabId> {
        self.spaces.check_new(name).ok()?;
        let id = self.tabs.add(false);
        self.spaces.create(name, id).ok()?;
        self.select(id);
        Some(id)
    }

    pub fn switch(&mut self, space: WorkspaceId) {
        if let Ok(t) = self.spaces.switch_to(space) {
            self.select(t.selected);
        }
    }

    pub fn add(&mut self, private: bool, adjacent: bool) -> TabId {
        self.add_placed(
            private,
            if adjacent {
                Placement::AfterActive
            } else {
                Placement::Last
            },
            None,
        )
    }

    pub fn add_placed(
        &mut self,
        private: bool,
        placement: Placement,
        opener: Option<TabId>,
    ) -> TabId {
        let id = self.tabs.add_placed(placement, opener);
        self.spaces.add_tab(id).expect("new id");
        if private {
            self.private.insert(id);
        }
        self.select(id);
        id
    }

    pub fn close(&mut self, id: TabId) {
        let Some(space) = self.spaces.workspace_for(id) else {
            return;
        };
        if !self.private.remove(&id)
            && let Some(url) = self.tabs.get(id).and_then(|t| t.url.clone())
        {
            self.closed.push(url);
            if self.closed.len() > 32 {
                self.closed.remove(0);
            }
        }
        let active = self.tabs.active();
        let visible = self.visible();
        let next = visible.iter().position(|&t| t == id).and_then(|i| {
            visible
                .get(i + 1)
                .or_else(|| i.checked_sub(1).and_then(|i| visible.get(i)))
                .copied()
        });
        self.tabs.close(id);
        self.recent.retain(|&old| old != id);
        self.extra.remove(&id);
        self.groups.forget(id);
        if self.spaces.remove_tab(id).is_err() {
            let replacement = if self.tabs.len() == 1 && self.spaces.workspace_count() == 1 {
                self.tabs.active()
            } else {
                self.tabs.add(false)
            };
            let _ = self.spaces.replace_tab(id, replacement);
        }
        if let Some(remains) = self.parked.and_then(|s| s.without(id)) {
            self.parked = match remains {
                Remains::Layout(view) => Some(view),
                Remains::Single(_) => None,
            };
        }
        if let Some(remains) = self.split.and_then(|s| s.without(id)) {
            let focus = match remains {
                Remains::Single(tab) => {
                    self.split = None;
                    tab
                }
                Remains::Layout(view) => {
                    self.split = Some(view);
                    view.focused_tab()
                }
            };
            self.select(focus);
            return;
        }
        let next = if active == id {
            next.unwrap_or_else(|| self.spaces.get(space).unwrap().active_tab())
        } else {
            active
        };
        self.select(next);
    }

    pub fn reopen(&mut self) -> Option<String> {
        self.closed.pop()
    }

    pub fn cycle(&self, back: bool, mru: bool) -> Option<TabId> {
        let tabs = self.visible();
        let active = self.tabs.active();
        if mru
            && let Some(other) = self
                .recent
                .iter()
                .rev()
                .copied()
                .find(|t| *t != active && tabs.contains(t))
        {
            return Some(other);
        }
        let i = tabs.iter().position(|&t| t == active)?;
        let next = if back { i + tabs.len() - 1 } else { i + 1 };
        Some(tabs[next % tabs.len()])
    }

    pub fn visible(&self) -> Vec<TabId> {
        self.tabs
            .iter()
            .filter(|t| self.spaces.active().tabs().contains(&t.id))
            .map(|t| t.id)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_preserves_both_dividers_focus_and_remaining_tiles_on_close() {
        use crate::stacks::{TileMode, tile_layout};
        let mut m = Model::restore(&Session::empty(), None);
        let mut tabs = vec![m.tabs.active()];
        for _ in 1..4 {
            tabs.push(m.add(false, false));
        }
        for (i, &tab) in tabs.iter().enumerate() {
            m.tabs
                .set_url(tab, Some(&format!("https://example.com/{i}")));
        }
        let mut view = tile_layout(&tabs, TileMode::Grid, tabs[3]).unwrap();
        view.set_ratio(62);
        view.set_cross_ratio(45);
        m.split = Some(view);
        let (saved, spaces) = m.snapshot();
        let mut m = Model::restore(&saved, Some(spaces));
        let restored = m.split.unwrap();
        assert_eq!(restored, view);
        assert_eq!(m.tabs.active(), view.focused_tab());
        for count in (1..4).rev() {
            m.close(m.tabs.active());
            assert_eq!(m.split.map_or(1, |s| s.pane_count()), count);
        }
    }

    #[test]
    fn parked_layout_returns_with_the_chosen_tab_and_prunes_closed_pages() {
        use crate::stacks::{TileMode, tile_layout};
        let mut m = Model::restore(&Session::empty(), None);
        let a = m.tabs.active();
        let b = m.add(false, true);
        let c = m.add(false, true);
        m.split = tile_layout(&[a, b, c], TileMode::Grid, c);
        let outside = m.add(false, true);
        assert!(m.split.is_none());
        assert!(m.parked.unwrap().contains(c));
        m.close(c);
        assert_eq!(m.tabs.active(), outside);
        assert_eq!(m.parked.unwrap().pane_count(), 2);
        m.select(a);
        assert_eq!(m.split.unwrap().focused_tab(), a);
        assert!(m.parked.is_none());
        m.select(outside);
        m.close(a);
        assert!(m.parked.is_none() && m.split.is_none());
        assert_eq!(m.tabs.active(), outside);
    }

    #[test]
    fn private_and_transient_data_never_reach_restore_or_undo() {
        let mut m = Model::restore(&Session::empty(), None);
        let a = m.tabs.active();
        m.tabs.set_url(a, Some("https://one.example/#secret"));
        let b = m.add(true, true);
        m.tabs.set_url(b, Some("https://private.example/"));
        m.tabs.set_title(b, "private title");
        m.split = SplitView::new(a, b, crate::split_view::Pane::Right);
        let (s, w) = m.snapshot();
        assert_eq!(s.tabs.len(), 1);
        assert_eq!(s.tabs[0].url, "https://one.example/");
        assert!(s.split.is_none() && !s.serialize().contains("private"));
        assert!(w.workspace_for(b).is_none());
        m.close(b);
        assert!(m.reopen().is_none());
        assert_eq!(m.tabs.active(), a);
    }

    #[test]
    fn cycle_prefers_the_last_visible_tab_when_requested() {
        let mut m = Model::restore(&Session::empty(), None);
        let first = m.tabs.active();
        let second = m.add(false, false);
        let third = m.add(false, false);
        m.select(first);
        assert_eq!(m.cycle(false, true), Some(third));
        assert_eq!(m.cycle(false, false), Some(second));
        m.select(third);
        assert_eq!(m.cycle(true, true), Some(first));
        assert_eq!(m.cycle(true, false), Some(second));
        let other = m.new_space("More").unwrap();
        assert_eq!(m.cycle(true, true), Some(other));
    }

    #[test]
    fn keep_awake_but_not_reload_timers_and_edits_survive_restart() {
        let mut m = Model::restore(&Session::empty(), None);
        let first = m.tabs.active();
        m.tabs.set_url(first, Some("https://browser.example/"));
        let extra = m.extra.entry(first).or_default();
        extra.keep_awake = true;
        extra.reload = tab_state::PeriodicReload::new(5, std::time::Instant::now());
        extra.custom_title = Some("Temporary title".into());
        let second = m.add(false, true);
        m.tabs.set_url(second, Some("https://second.example/"));
        m.select(first);
        assert_eq!(m.recent, vec![second, first]);
        let (saved, workspaces) = m.snapshot();
        let mut restored = Model::restore(&saved, Some(workspaces));
        let active = restored.tabs.active();
        let e = &restored.extra[&active];
        assert!(e.keep_awake && e.reload.is_none() && e.custom_title.is_none());
        assert_eq!(restored.recent.last(), Some(&active));
        restored.close(active);
        assert!(!restored.extra.contains_key(&active));
        assert_eq!(restored.recent, vec![restored.tabs.active()]);
    }

    #[test]
    fn workspaces_and_pins_follow_the_saved_tabs() {
        let mut m = Model::restore(&Session::empty(), None);
        let first = m.tabs.active();
        m.tabs.set_url(first, Some("https://one.example"));
        let second = m.new_space("Other").unwrap();
        m.tabs.set_url(second, Some("https://two.example"));
        m.tabs.set_pinned(second, true);
        let (s, w) = m.snapshot();
        let mut restored = Model::restore(&s, Some(w));
        assert_eq!(restored.spaces.active().name(), "Other");
        assert!(restored.tabs.get(restored.tabs.active()).unwrap().pinned);
        restored.close(restored.tabs.active());
        assert_eq!(restored.visible().len(), 1);
        assert_ne!(restored.tabs.active(), first);
        assert!(
            restored
                .tabs
                .get(restored.tabs.active())
                .unwrap()
                .url
                .is_none()
        );
    }
}
