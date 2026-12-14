//! Apply the same tab placement, pinned-site and workspace rules to clicked
//! links, address-bar navigations and new-window requests.
use super::*;
use crate::{tab_options as opts, tabs::Placement, workspaces::WorkspaceId};

impl Browser {
    pub(super) fn placement(&self) -> Placement {
        use opts::NewTabPosition;
        match opts::position_of(&self.shared.settings.borrow()) {
            NewTabPosition::Last => Placement::Last,
            NewTabPosition::Active => Placement::AfterActive,
            NewTabPosition::Stack | NewTabPosition::Related => Placement::AfterRelated,
        }
    }

    pub(super) fn leaves_pin(&self, id: TabId, url: &Url) -> bool {
        let m = self.model.borrow();
        let Some(tab) = m.tabs.get(id) else {
            return false;
        };
        let current = tab.url.as_deref().and_then(engine::web_url);
        let site = m
            .extra
            .get(&id)
            .and_then(|s| s.pinned_site.as_deref())
            .or_else(|| current.as_ref().and_then(Url::host_str));
        opts::leaves_pinned_site(&self.shared.settings.borrow().tabs, tab.pinned, site, url)
    }

    pub(super) fn follow(
        self: &Rc<Self>,
        opener: TabId,
        url: Url,
        background: bool,
        duplicate: bool,
    ) {
        let active = self.active();
        let private = self.private(opener);
        let group = self.group_for(opener);
        let placement = if duplicate {
            if self.shared.settings.borrow().tabs.duplicate_position
                == opts::DuplicatePosition::Beside
            {
                Placement::AfterActive
            } else {
                Placement::Last
            }
        } else {
            self.placement()
        };
        let id = {
            let mut m = self.model.borrow_mut();
            if m.tabs.get(opener).is_none() {
                return;
            }
            let id = m.add_placed(private, placement, Some(opener));
            m.tabs.set_url(id, Some(url.as_str()));
            if background {
                m.select(active);
            }
            id
        };
        self.join_opener(opener, id, group);
        if background {
            self.ensure_view(id);
            self.sync();
            self.changed();
        } else {
            self.switch();
        }
    }

    pub(super) fn link_policy(self: &Rc<Self>, id: TabId, view: &WebView) {
        view.connect_context_menu(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            false,
            move |v, menu, hit| {
                if !hit.context_is_link() || w.views.borrow().get(&id) != Some(v) {
                    return false;
                }
                let Some(url) = hit.link_uri().as_deref().and_then(engine::web_url) else {
                    return false;
                };
                let action = gio::SimpleAction::new("bowser-link-in-split", None);
                action.connect_activate(glib::clone!(
                    #[weak]
                    w,
                    move |_, _| {
                        if w.active() != id || !w.tileable(id) {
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
                    }
                ));
                menu.insert(
                    &webkit6::ContextMenuItem::from_gaction(
                        &action,
                        "Open link in split view",
                        None,
                    ),
                    1,
                );
                false
            }
        ));
        view.connect_decide_policy(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            false,
            move |v, decision, kind| {
                if kind != webkit6::PolicyDecisionType::NavigationAction
                    || w.views.borrow().get(&id) != Some(v)
                {
                    return false;
                }
                let Some(mut action) = decision
                    .downcast_ref::<webkit6::NavigationPolicyDecision>()
                    .and_then(|nav| nav.navigation_action())
                else {
                    return false;
                };
                if action.navigation_type() != webkit6::NavigationType::LinkClicked
                    || !action.is_user_gesture()
                {
                    return false;
                }
                let Some(url) = action
                    .request()
                    .and_then(|req| req.uri())
                    .as_deref()
                    .and_then(engine::web_url)
                else {
                    return false;
                };
                let modifiers = gdk::ModifierType::from_bits_truncate(action.modifiers());
                let ctrl = modifiers.contains(gdk::ModifierType::CONTROL_MASK);
                let middle = action.mouse_button() == 2;
                if !ctrl && !middle && !w.leaves_pin(id, &url) {
                    return false;
                }
                let background =
                    (ctrl || middle || w.shared.settings.borrow().tabs.link_background)
                        != modifiers.contains(gdk::ModifierType::SHIFT_MASK);
                decision.ignore();
                glib::idle_add_local_once(move || w.follow(id, url, background, false));
                true
            }
        ));
    }

    pub(super) fn move_to_space(self: &Rc<Self>, id: TabId, target: WorkspaceId, follow: bool) {
        {
            let mut m = self.model.borrow_mut();
            if m.spaces.active_id() == target
                || m.spaces.get(target).is_none()
                || m.spaces.workspace_for(id) != Some(m.spaces.active_id())
                || m.tabs.get(id).is_none_or(|t| t.pinned)
            {
                return;
            }
            let active = m.tabs.active();
            if m.visible().len() == 1 {
                m.add(false, false);
            }
            if m.spaces.move_tab_to(id, target).is_err() {
                return;
            }
            m.groups.forget(id);
            let new = if follow {
                id
            } else if active == id {
                m.spaces.active().active_tab()
            } else {
                active
            };
            m.select(new);
        }
        self.switch();
    }

    pub(super) fn apply_workspace_rule(self: &Rc<Self>, id: TabId, url: &str) {
        if !self.shared.settings.borrow().tabs.workspaces
            || self.private(id)
            || self.shared.profile.is_guest()
        {
            return;
        }
        let Some(url) = engine::web_url(url) else {
            return;
        };
        let target = {
            let rules = self.shared.rules.borrow();
            let Some(rule) = crate::workspace_rules::matching(&rules, &url) else {
                return;
            };
            let m = self.model.borrow();
            let Some(target) = m.spaces.find_by_name(&rule.workspace) else {
                return;
            };
            if m.spaces.active_id() == target {
                return;
            }
            target
        };
        // Moving a tab can reparent the view. Leave the load signal first.
        glib::idle_add_local_once(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move || {
                if w.model.borrow().tabs.get(id).and_then(|t| t.url.as_deref())
                    == Some(url.as_str())
                {
                    w.move_to_space(id, target, w.active() == id);
                }
            }
        ));
    }
}
