use crate::{
    session::{self, Session, SessionSplit},
    tabs::{TabId, TabList},
    workspaces::{WorkspaceId, WorkspaceSet},
};
use std::collections::HashSet;
use url::Url;

pub struct Model {
    pub tabs: TabList,
    pub spaces: WorkspaceSet,
    pub private: HashSet<TabId>,
    pub split: Option<(TabId, TabId)>,
    pub closed: Vec<String>,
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
        let split = saved.split.and_then(|s| {
            let (a, b) = (*ids.get(s.left)?, *ids.get(s.right)?);
            (spaces.workspace_for(a) == spaces.workspace_for(b) && (active == a || active == b))
                .then_some((a, b))
        });
        Self {
            tabs,
            spaces,
            private: HashSet::new(),
            split,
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
                used: 0,
                group: None,
                awake: false,
            });
            if ids.len() == session::MAX_TABS {
                break;
            }
        }
        if let Some((a, b)) = self.split
            && let Some(left) = ids.iter().position(|&id| id == a)
            && let Some(right) = ids.iter().position(|&id| id == b)
        {
            saved.split = Some(SessionSplit {
                left,
                right,
                focused_left: saved.active == left,
                ..Default::default()
            });
        }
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
        if self.split.is_some_and(|(a, b)| id != a && id != b) {
            self.split = None;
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
        let id = self.tabs.add(adjacent);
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
        if self.spaces.remove_tab(id).is_err() {
            let replacement = if self.tabs.len() == 1 && self.spaces.workspace_count() == 1 {
                self.tabs.active()
            } else {
                self.tabs.add(false)
            };
            let _ = self.spaces.replace_tab(id, replacement);
        }
        if self.split.is_some_and(|(a, b)| a == id || b == id) {
            self.split = None;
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
    fn private_and_transient_data_never_reach_restore_or_undo() {
        let mut m = Model::restore(&Session::empty(), None);
        let a = m.tabs.active();
        m.tabs.set_url(a, Some("https://one.example/#secret"));
        let b = m.add(true, true);
        m.tabs.set_url(b, Some("https://private.example/"));
        m.tabs.set_title(b, "private title");
        m.split = Some((a, b));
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
