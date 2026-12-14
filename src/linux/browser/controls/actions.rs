use super::*;
use host::address_page;
use wire::{CaptionAction, GroupAction, NavAction, OpenTarget, PanelType, SideAction, TabAction};

impl Browser {
    pub(in crate::linux::browser) fn pointer(
        &self,
    ) -> Option<(gdk::Surface, gdk::Device, f64, f64)> {
        let surface = self.window.surface()?;
        let device = surface.display().default_seat()?.pointer()?;
        let (x, y, _) = surface.device_position(&device)?;
        Some((surface, device, x, y))
    }

    pub(in crate::linux::browser) fn popover(&self, pop: &gtk::Popover) {
        pop.set_parent(&self.header);
        if let Some((_, _, x, y)) = self.pointer() {
            pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        }
        pop.connect_closed(|pop| pop.unparent());
        pop.popup();
    }

    pub(super) fn control_action(self: &Rc<Self>, kind: ChromeView, cmd: Command) {
        let Some(c) = self.controls.get() else { return };
        if matches!(
            cmd,
            Command::Open(_) | Command::Focus(true) | Command::Nav(_) | Command::Tab { .. }
        ) {
            self.close_popup();
        }
        let visible = self.model.borrow().visible();
        let tab = |id| host::tab_from_wire(id, &visible);
        match cmd {
            Command::Nav(act) => self.action(match act {
                NavAction::Back => "back",
                NavAction::Forward => "forward",
                NavAction::Reload | NavAction::Stop => "reload",
            }),
            Command::Submit(text) if kind == ChromeView::Toolbar => {
                self.submit_text(&text, Default::default())
            }
            Command::Edit { seq, text } if kind == ChromeView::Toolbar => {
                self.suggest(seq, text, false, false, None)
            }
            Command::SuggestPick { seq, i } => self.pick_suggestion(seq, i),
            Command::SuggestPreview { seq, i } => self.preview_suggestion(seq, i),
            Command::SuggestEnd => self.hide_suggestions(),
            Command::Focus(on) if kind == ChromeView::Toolbar => {
                c.editing.set(on);
                if !on {
                    self.suggestion_blur();
                    self.show_address(false)
                }
            }
            Command::Escape => self.action("escape"),
            Command::Open(OpenTarget::Menu) => self.main_menu(),
            Command::Open(OpenTarget::Site) => self.site_info(),
            Command::Open(action) => self.action(match action {
                OpenTarget::NewTab => "new",
                OpenTarget::ZoomReset => "reset",
                OpenTarget::Split => "split",
                OpenTarget::Reader => "reader",
                OpenTarget::Translate => "translate",
                OpenTarget::Feeds => "feeds",
                _ => return,
            }),
            Command::Panel {
                kind: PanelType::Address,
                f,
            } if kind == ChromeView::Toolbar => {
                if let Some(action) = address_page::toolbar_command(&f) {
                    self.toolbar_address(action)
                }
            }
            Command::Tool { bar, item, index } => {
                let prefs = match (bar, kind) {
                    (wire::ToolBar::Address, ChromeView::Toolbar) => {
                        crate::toolbar_prefs::Bar::Address
                    }
                    (wire::ToolBar::Tabs, ChromeView::Tabs) => crate::toolbar_prefs::Bar::Tabs,
                    _ => return,
                };
                if prefs
                    .list(&self.shared.settings.borrow())
                    .get(index as usize)
                    != Some(&item)
                {
                    return;
                }
                if let Some(id) = crate::toolbar_prefs::command_of(&item) {
                    self.dispatch(id)
                } else {
                    self.action(match item.as_str() {
                        "bookmark" => "bookmark",
                        "home" => "home",
                        "newtab" => "new",
                        "downloads" => "downloads",
                        _ => return,
                    })
                }
            }
            Command::DownloadsToggle { .. } => self.action("downloads"),
            Command::Caption(CaptionAction::ToggleMaximize) => {
                if self.window.is_maximized() {
                    self.window.unmaximize()
                } else {
                    self.window.maximize()
                }
            }
            Command::BeginDrag => {
                if let Some((surface, device, x, y)) = self.pointer()
                    && let Ok(toplevel) = surface.downcast::<gdk::Toplevel>()
                {
                    toplevel.begin_move(&device, 1, x, y, gdk::CURRENT_TIME)
                }
            }
            Command::Tab { action, id } if kind == ChromeView::Tabs => {
                let Some(id) = tab(id) else { return };
                match action {
                    TabAction::Select => self.select(id),
                    TabAction::Close => self.close(id),
                    TabAction::Pin => {
                        self.select(id);
                        self.action("pin")
                    }
                    TabAction::Mute => {
                        if let Some(view) = self.ensure_view(id) {
                            view.set_is_muted(!view.is_muted());
                            self.refresh_controls()
                        }
                    }
                    TabAction::Menu => {
                        self.select(id);
                        self.tab_menu(id)
                    }
                    TabAction::DoubleClick => {
                        if self.shared.settings.borrow().tabs.double_click
                            == crate::tab_options::DoubleClick::Close
                        {
                            self.close(id)
                        }
                    }
                }
            }
            Command::TabSelection { ids } if kind == ChromeView::Tabs => {
                let selected = ids.into_iter().filter_map(tab).collect::<Vec<_>>();
                self.selected.replace(selected);
            }
            Command::TabMove { id, before } => {
                if let Some(moved) = tab(id)
                    && let Some(i) = host::drop_index(&visible, moved, before)
                {
                    let target = self.model.borrow().tabs.index_of(visible[i]);
                    if let Some(target) = target
                        && self.model.borrow_mut().tabs.move_tab(moved, target)
                    {
                        self.sync();
                        self.changed();
                    }
                }
            }
            Command::Group {
                action: GroupAction::Toggle | GroupAction::Menu,
                key,
            } => {
                if let Some(key) = self
                    .strip_rows()
                    .into_iter()
                    .filter_map(|(_, g)| g)
                    .find(|g| host::group_wire_key(g) == key)
                {
                    let mut groups = self.shared.groups.borrow_mut();
                    let collapsed = groups.group_collapsed(&key);
                    if groups.set_group_collapsed(&key, !collapsed).is_ok() {
                        let _ = groups.save(&self.shared.profile.tab_groups_file());
                    }
                    self.refresh_controls();
                }
            }
            Command::Side(SideAction::Workspace) => self.action("workspaces"),
            Command::Side(SideAction::Collapse) => {
                self.change_setting(|s| s.sidebar_collapsed = !s.sidebar_collapsed)
            }
            Command::Side(SideAction::NewTab) => self.action("new"),
            Command::ClosedTabs => self.closed_menu(),
            _ => {}
        }
    }
}
