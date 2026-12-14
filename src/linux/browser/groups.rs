//! Tab-strip commands are resolved against the live workspace. The page
//! supplies wire ids, never a group preference, title, or URL to execute.
use super::*;
use crate::{
    chrome_host::{self as host, protocol::GroupAction},
    stacks,
    tab_groups::{self, DomainKey, GroupMode, TabGroupKey as Key},
    tab_organisation::{self as org, Membership},
};

fn group_name(model: &Model, key: &Key) -> String {
    host::row_group(key, model.preferences()).name
}

impl Browser {
    fn save_groups(self: &Rc<Self>) {
        let m = self.model.borrow();
        let prefs = m.preferences();
        let mut shared = self.shared.groups.borrow_mut();
        let before = shared.clone();
        shared.sync_sites(prefs);
        if before != *shared
            && !self.shared.profile.is_guest()
            && prefs.save(&self.shared.profile.tab_groups_file()).is_err()
        {
            self.message("Could not save tab group preferences.");
        }
        for w in self.shared.windows.borrow().iter() {
            if !Rc::ptr_eq(w, self) {
                w.model
                    .borrow_mut()
                    .groups
                    .current
                    .preferences
                    .sync_sites(prefs);
            }
            w.bookmark_bar.invalidate();
            w.refresh_controls();
        }
        drop(shared);
        drop(m);
        self.sync();
        self.changed();
    }

    pub(super) fn change_groups(self: &Rc<Self>, f: impl FnOnce(&mut Model)) {
        self.model.borrow_mut().organise(f);
        self.save_groups();
    }

    pub(super) fn group_for(&self, id: TabId) -> Option<Key> {
        self.strip_rows().into_iter().find(|p| p.0 == id)?.1
    }

    pub(super) fn key_by_wire(&self, raw: u32) -> Option<Key> {
        self.strip_rows()
            .into_iter()
            .filter_map(|p| p.1)
            .find(|key| host::group_wire_key(key) == raw)
    }

    pub(super) fn members(&self, key: &Key) -> Vec<TabId> {
        self.strip_rows()
            .into_iter()
            .filter_map(|(id, g)| (g.as_ref() == Some(key)).then_some(id))
            .collect()
    }

    pub(super) fn stack_members(&self, id: TabId) -> Vec<TabId> {
        self.group_for(id)
            .map(|g| self.members(&g))
            .unwrap_or_default()
    }

    pub(super) fn group_targets(&self) -> Vec<TabId> {
        let selected = self.selected.borrow();
        let m = self.model.borrow();
        let id = m.tabs.active();
        if !selected.is_empty()
            && (selected.contains(&id) || self.shared.settings.borrow().tabs.selection_active)
        {
            self.strip_rows()
                .into_iter()
                .map(|p| p.0)
                .filter(|t| (*t == id || selected.contains(t)) && m.stackable(*t))
                .collect()
        } else {
            vec![id]
        }
    }

    fn rename_group(self: &Rc<Self>, key: Key) {
        let name = group_name(&self.model.borrow(), &key);
        self.prompt_text("Group name", &name, 64, move |w, name| {
            if !w.members(&key).is_empty() {
                w.change_groups(|m| {
                    let _ = m.groups.current.preferences.set_group_name(&key, name);
                });
            }
        });
    }

    fn set_members(self: &Rc<Self>, ids: &[TabId], what: Membership) {
        self.change_groups(|m| {
            for &id in ids {
                if m.stackable(id) {
                    m.groups.current.memberships.insert(id, what.clone());
                }
            }
        });
    }

    pub(super) fn join_opener(&self, opener: TabId, id: TabId, group: Option<Key>) {
        let options = &self.shared.settings.borrow().tabs;
        let mut model = self.model.borrow_mut();
        if !model.stackable(id) || !model.stackable(opener) {
            return;
        }
        if let Some(key) = group {
            if options.new_tab_in_group {
                model
                    .groups
                    .current
                    .memberships
                    .insert(id, Membership::joining(&key));
            }
        } else if options.new_tab_stack && options.new_tab_related {
            model.new_group(&[opener, id]);
        }
    }

    pub(super) fn stack_drop(self: &Rc<Self>, from: TabId, onto: TabId) {
        if from == onto
            || !self.model.borrow().stackable(from)
            || !self.model.borrow().stackable(onto)
        {
            return;
        }
        if let Some(key) = self.group_for(onto) {
            self.set_members(&[from], Membership::joining(&key));
        } else {
            self.change_groups(|m| {
                m.new_group(&[onto, from]);
            });
        }
    }

    pub(super) fn move_strip_tab(self: &Rc<Self>, id: TabId, before: Option<TabId>) {
        if before == Some(id) {
            return;
        }
        let mut rows = self.strip_rows();
        let Some(from) = rows.iter().position(|(tab, _)| *tab == id) else {
            return;
        };
        let current = rows.remove(from).1;
        let (left, right) = org::strip_neighbours(&rows, before);
        let membership = org::drop_membership(current.as_ref(), left, right);
        self.change_groups(|m| {
            if let Some(next) = membership
                && m.stackable(id)
            {
                m.groups.current.memberships.insert(id, next);
            }
            m.place_block(&[id], before);
        });
    }

    pub(super) fn wire_group(self: &Rc<Self>, raw: u32, action: GroupAction) {
        let Some(key) = self.key_by_wire(raw) else {
            return;
        };
        match action {
            GroupAction::Toggle => self.change_groups(|m| {
                let collapsed = m.preferences().group_collapsed(&key);
                let _ = m
                    .groups
                    .current
                    .preferences
                    .set_group_collapsed(&key, !collapsed);
            }),
            GroupAction::Move { before } => {
                let target = host::tab_from_wire(before, &self.model.borrow().visible());
                if target.is_none() && before != 0 {
                    return;
                }
                let ids = self.members(&key);
                self.change_groups(|m| m.place_block(&ids, target));
            }
            GroupAction::Menu => self.group_menu(key),
        }
    }

    fn group_menu(self: &Rc<Self>, key: Key) {
        use menu::{item, submenu};
        let m = self.model.borrow();
        let prefs = m.preferences();
        let collapsed = prefs.group_collapsed(&key);
        let colour = prefs.group_colour(&key);
        let mut colours = vec![item("default-colour", "Automatic", "").checked(colour.is_none())];
        for (n, label) in [
            "Red", "Orange", "Gold", "Green", "Teal", "Blue", "Purple", "Pink",
        ]
        .iter()
        .enumerate()
        {
            colours.push(item(format!("colour-{n}"), label, "").checked(colour == Some(n as u8)));
        }
        let rows = vec![
            item(
                "collapse",
                if collapsed {
                    "Expand group"
                } else {
                    "Collapse group"
                },
                "tab-group",
            ),
            item("rename", "Rename group…", "pencil"),
            submenu("Colour", "palette", colours),
            item("add", "New tab in group", "plus"),
            item("ungroup", "Ungroup tabs", "unstack"),
            item("close", "Close group", "close"),
        ];
        drop(m);
        self.menu_list("tab", rows, move |w, action| {
            let ids = w.members(&key);
            if ids.is_empty() {
                return;
            }
            match action {
                "collapse" => w.wire_group(host::group_wire_key(&key), GroupAction::Toggle),
                "rename" => w.rename_group(key.clone()),
                "add" => {
                    w.new_tab(false);
                    w.set_members(&[w.active()], Membership::joining(&key));
                }
                "ungroup" => w.set_members(&ids, Membership::Ungrouped),
                "close" => w.close_tabs(ids),
                _ => w.change_groups(|m| {
                    let colour = action.strip_prefix("colour-").and_then(|v| v.parse().ok());
                    let _ = m.groups.current.preferences.set_group_colour(&key, colour);
                }),
            }
        });
    }

    pub(super) fn close_tabs(self: &Rc<Self>, ids: Vec<TabId>) {
        let threshold = self.shared.settings.borrow().tabs.confirm_close.0;
        let count = ids.len();
        let run = move |w: &Rc<Self>| {
            w.unsplit();
            for &id in &ids {
                if w.model.borrow().tabs.get(id).is_some_and(|t| !t.pinned) {
                    w.remove_view(id);
                    w.tab_zoom.borrow_mut().remove(&id);
                    w.model.borrow_mut().close(id);
                }
            }
            w.switch();
        };
        if crate::tab_options::should_confirm_close(count, threshold) {
            self.confirm("Close these tabs?", "Close tabs", run);
        } else {
            run(self);
        }
    }

    pub(super) fn group_choices(&self, id: TabId) -> Vec<menu::Item> {
        use menu::{item, submenu};
        let current = self.group_for(id);
        let mut targets = vec![];
        let mut keys = vec![];
        let m = self.model.borrow();
        let allowed = m.stackable(id);
        for (_, key) in self.strip_rows() {
            if let Some(key) = key
                && !keys.contains(&key)
            {
                targets.push(
                    item(
                        format!("join-{}", host::group_wire_key(&key)),
                        &group_name(&m, &key),
                        "tab-group",
                    )
                    .checked(current.as_ref() == Some(&key)),
                );
                keys.push(key);
            }
        }
        vec![
            item("make-group", "Add to new group…", "tab-group").enabled(allowed),
            submenu("Add to group", "tab-group", targets).enabled(allowed && !keys.is_empty()),
            item("leave-group", "Remove from group", "unstack").enabled(current.is_some()),
            item("manage-group", "Edit group…", "pencil").enabled(current.is_some()),
            item("stack-site-tabs", "Stack tabs from this site", "tab-group").enabled(allowed),
            item("stack-tabs-by-site", "Stack tabs by site", "tab-group"),
            item("unstack", "Ungroup tabs", "unstack").enabled(current.is_some()),
            item("undo-tab-organisation", "Undo tab organisation", "").enabled(m.groups.can_undo()),
            menu::separator(),
        ]
    }

    pub(super) fn organise_tabs(self: &Rc<Self>, action: &str) {
        let id = self.active();
        match action {
            "make-group" => {
                let ids = self.group_targets();
                let key = self.model.borrow_mut().organise(|m| m.new_group(&ids));
                if let Some(key) = key {
                    self.save_groups();
                    self.rename_group(key);
                } else {
                    self.message("Could not create this group.");
                }
            }
            "manage-group" => {
                if let Some(key) = self.group_for(id) {
                    self.group_menu(key);
                }
            }
            "leave-group" => self.set_members(&self.group_targets(), Membership::Ungrouped),
            "unstack" => self.set_members(&self.stack_members(id), Membership::Ungrouped),
            "undo-tab-organisation" => {
                if self.model.borrow_mut().undo_group_change() {
                    self.save_groups();
                } else {
                    self.message("No tab organisation changes to undo.");
                }
            }
            "stack-site-tabs" | "stack-tabs-by-site" => {
                let inputs = {
                    let m = self.model.borrow();
                    m.visible()
                        .into_iter()
                        .filter_map(|id| {
                            let t = m.tabs.get(id)?;
                            let domain = t
                                .url
                                .as_deref()
                                .and_then(engine::web_url)
                                .filter(|u| !tab_groups::is_search_results(u))
                                .as_ref()
                                .and_then(DomainKey::from_url);
                            Some(stacks::StackInput {
                                id,
                                domain,
                                pinned: t.pinned,
                                private: m.private.contains(&id),
                                manual: matches!(
                                    m.groups.current.memberships.get(&id),
                                    Some(Membership::Manual(_))
                                ),
                            })
                        })
                        .collect::<Vec<_>>()
                };
                let mut plan = stacks::sites_to_stack(&inputs);
                if action == "stack-site-tabs" {
                    plan.retain(|(_, tabs)| tabs.contains(&id));
                }
                if plan.is_empty() {
                    return self.message("Open more than one tab from a site first.");
                }
                self.change_groups(|m| {
                    for (domain, ids) in plan {
                        let _ = m
                            .groups
                            .current
                            .preferences
                            .set_mode(&domain, GroupMode::Always);
                        for id in ids {
                            m.groups
                                .current
                                .memberships
                                .insert(id, Membership::Joined(domain.clone()));
                        }
                    }
                });
            }
            _ if action.starts_with("join-") => {
                if let Some(key) = action[5..]
                    .parse()
                    .ok()
                    .and_then(|raw| self.key_by_wire(raw))
                {
                    self.set_members(&self.group_targets(), Membership::joining(&key));
                }
            }
            _ => {}
        }
    }

    pub(super) fn group_mode(self: &Rc<Self>, domain: DomainKey, mode: GroupMode) {
        self.change_groups(|m| {
            if m.groups
                .current
                .preferences
                .set_mode(&domain, mode)
                .is_err()
            {
                self.message("Could not change tab group preferences.");
            }
            m.groups.current.memberships.retain(
                |_, placement| !matches!(placement,Membership::Joined(site) if *site==domain),
            );
        });
    }
}
