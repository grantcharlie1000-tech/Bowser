//! The group preferences file only stores site rules. Manual groups are
//! per-window and travel with the regular tabs in that window's session.
use super::*;
use crate::{
    tab_groups::{self, DomainKey, GroupPreferences, TabGroupInput, TabGroupKey},
    tab_organisation::{self as org, Membership, Snapshot, UndoStack},
};

pub(super) struct Before {
    groups: Snapshot,
    order: Vec<TabId>,
}

#[derive(Default)]
pub struct Groups {
    pub current: Snapshot,
    history: UndoStack<Before>,
}

impl Groups {
    pub(super) fn restore(saved: &Session, ids: &[TabId]) -> Self {
        let mut groups = Self::default();
        let prefs = &mut groups.current.preferences;
        for saved_group in &saved.groups {
            let Some(id) = prefs.create_manual_group() else {
                break;
            };
            let key = TabGroupKey::Manual(id);
            let _ = prefs.set_group_name(&key, saved_group.name.as_deref().unwrap_or_default());
            let _ = prefs.set_group_colour(&key, saved_group.colour);
            let _ = prefs.set_group_collapsed(&key, saved_group.collapsed);
            for (&tab, entry) in ids.iter().zip(&saved.tabs) {
                if entry.group == Some(saved_group.id) && !entry.pinned {
                    groups
                        .current
                        .memberships
                        .insert(tab, Membership::Manual(id));
                }
            }
        }
        groups.prune();
        groups
    }

    pub(super) fn save(&self, saved: &mut Session, ids: &[TabId]) {
        for (id, tab) in ids.iter().zip(&mut saved.tabs) {
            if !tab.pinned
                && let Some(Membership::Manual(group)) = self.current.memberships.get(id)
            {
                tab.group = Some(group.0);
            }
        }
        for (id, group) in self.current.preferences.manual_groups() {
            if saved.tabs.iter().any(|tab| tab.group == Some(id.0)) {
                saved.groups.push(session::SessionGroup {
                    id: id.0,
                    name: group.name.clone(),
                    colour: group.colour,
                    collapsed: group.collapsed,
                });
            }
        }
    }

    fn prune(&mut self) {
        self.current
            .preferences
            .retain_manual_groups(|id| org::manual_group_in_use(&self.current.memberships, id));
    }

    pub fn forget(&mut self, id: TabId) {
        self.current.memberships.remove(&id);
        self.prune();
    }

    pub fn can_undo(&self) -> bool {
        !self.history.is_empty()
    }
}

impl Model {
    pub fn preferences(&self) -> &GroupPreferences {
        &self.groups.current.preferences
    }
    pub fn strip(&self, auto: bool) -> Vec<(TabId, Option<TabGroupKey>)> {
        let mut tabs = self
            .visible()
            .into_iter()
            .filter_map(|id| {
                let t = self.tabs.get(id)?;
                let domain = t
                    .url
                    .as_deref()
                    .and_then(|u| Url::parse(u).ok())
                    .filter(|url| {
                        !self.private.contains(&id) && !tab_groups::is_search_results(url)
                    })
                    .as_ref()
                    .and_then(DomainKey::from_url);
                Some(TabGroupInput {
                    id,
                    domain,
                    pinned: t.pinned,
                    manual: false,
                    group: None,
                })
            })
            .collect::<Vec<_>>();
        org::apply_membership(
            &mut tabs,
            &self.groups.current.memberships,
            self.preferences(),
            auto,
        );
        let keys = tab_groups::group_keys(&tabs, self.preferences());
        tab_groups::strip_order(&tabs, &keys)
    }

    pub fn stackable(&self, id: TabId) -> bool {
        self.tabs.get(id).is_some_and(|t| !t.pinned)
            && !self.private.contains(&id)
            && self.spaces.workspace_for(id) == Some(self.spaces.active_id())
    }

    pub fn new_group(&mut self, ids: &[TabId]) -> Option<TabGroupKey> {
        if ids.is_empty() || ids.iter().any(|&id| !self.stackable(id)) {
            return None;
        }
        let manual = self.groups.current.preferences.create_manual_group()?;
        for &id in ids {
            self.groups
                .current
                .memberships
                .insert(id, Membership::Manual(manual));
        }
        Some(TabGroupKey::Manual(manual))
    }

    pub fn organise<T>(&mut self, change: impl FnOnce(&mut Self) -> T) -> T {
        let before = Before {
            groups: self.groups.current.clone(),
            order: self.tabs.iter().map(|t| t.id).collect(),
        };
        let result = change(self);
        self.groups.prune();
        if before.groups.preferences != self.groups.current.preferences
            || before.groups.memberships != self.groups.current.memberships
            || self
                .tabs
                .iter()
                .map(|t| t.id)
                .ne(before.order.iter().copied())
        {
            self.groups.history.push(before);
        }
        result
    }

    pub fn undo_group_change(&mut self) -> bool {
        let Some(before) = self.groups.history.pop() else {
            return false;
        };
        self.groups.current = before.groups;
        self.groups
            .current
            .memberships
            .retain(|id, _| self.tabs.get(*id).is_some_and(|t| !t.pinned));
        self.groups.prune();
        let order = before
            .order
            .into_iter()
            .filter(|&id| self.tabs.get(id).is_some())
            .collect::<Vec<_>>();
        for (index, id) in order.into_iter().enumerate() {
            self.tabs.move_tab(id, index);
        }
        true
    }

    pub fn place_block(&mut self, ids: &[TabId], before: Option<TabId>) {
        if ids.is_empty() || before.is_some_and(|b| ids.contains(&b)) {
            return;
        }
        let mut all = self
            .tabs
            .iter()
            .map(|t| t.id)
            .filter(|id| !ids.contains(id))
            .collect::<Vec<_>>();
        let at = before
            .and_then(|b| all.iter().position(|&id| id == b))
            .unwrap_or(all.len());
        all.splice(at..at, ids.iter().copied());
        for (index, id) in all.into_iter().enumerate() {
            self.tabs.move_tab(id, index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_groups_belong_to_the_saved_tabs_and_keep_their_style() {
        let mut m = Model::restore(&Session::empty(), None);
        let a = m.tabs.active();
        let b = m.add(false, true);
        let private = m.add(true, true);
        for (t, address) in [
            (a, "https://one.example/"),
            (b, "https://two.example/"),
            (private, "https://private.example/"),
        ] {
            m.tabs.set_url(t, Some(address));
        }
        assert!(m.new_group(&[a, private]).is_none());
        let key = m.new_group(&[a, b]).unwrap();
        let prefs = &mut m.groups.current.preferences;
        prefs.set_group_name(&key, "Linux").unwrap();
        prefs.set_group_colour(&key, Some(3)).unwrap();
        prefs.set_group_collapsed(&key, true).unwrap();
        let (saved, spaces) = m.snapshot();
        assert_eq!(saved.groups.len(), 1);
        assert_eq!(saved.tabs.len(), 2);
        assert!(!saved.serialize().contains("private.example"));
        let restored = Model::restore(&saved, Some(spaces));
        let rows = restored.strip(false);
        let group = rows[0].1.as_ref().unwrap();
        assert_eq!(rows[1].1.as_ref(), Some(group));
        assert!(restored.preferences().group_collapsed(group));
        assert_eq!(restored.preferences().group_name(group), Some("Linux"));
        assert_eq!(restored.preferences().group_colour(group), Some(3));
    }

    #[test]
    fn undo_placement_preserves_tabs_that_were_created_or_closed_later() {
        let mut m = Model::restore(&Session::empty(), None);
        let a = m.tabs.active();
        let b = m.add(false, false);
        let c = m.add(false, false);
        m.organise(|m| {
            m.new_group(&[a, b]);
            m.place_block(&[a, b], None);
        });
        assert_eq!(m.visible(), vec![c, a, b]);
        m.close(b);
        let d = m.add(false, false);
        assert!(m.undo_group_change());
        assert_eq!(m.visible(), vec![a, c, d]);
        assert!(!m.groups.can_undo());
        assert!(m.groups.current.memberships.is_empty());
    }
}
