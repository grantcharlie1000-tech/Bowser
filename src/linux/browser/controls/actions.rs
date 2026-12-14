use super::*;
use host::address_page;
use wire::{CaptionAction, NavAction, OpenTarget, PanelType, SideAction, TabAction};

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

    pub(super) fn title_clicks(self: &Rc<Self>) {
        for target in [
            self.header.upcast_ref::<gtk::Widget>(),
            self.tab_host.upcast_ref(),
        ] {
            let click = gtk::GestureClick::builder()
                .button(3)
                .propagation_phase(gtk::PropagationPhase::Capture)
                .build();
            click.connect_pressed(glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |gesture, _, _, _| {
                    if !w.shared.settings.borrow().shift_right_click_context
                        || !gesture
                            .current_event_state()
                            .contains(gdk::ModifierType::SHIFT_MASK)
                    {
                        return;
                    }
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    if let Some(event) = gesture.current_event()
                        && let Some(surface) = w.window.surface().and_downcast::<gdk::Toplevel>()
                        && surface.show_window_menu(event)
                    {
                        return;
                    }
                    w.window_menu();
                }
            ));
            target.add_controller(click);
        }
    }

    fn window_menu(self: &Rc<Self>) {
        let zoom = if self.window.is_maximized() {
            menu::item("restore", "Restore", "caption-restore")
        } else {
            menu::item("maximize", "Maximise", "caption-maximize")
        };
        let items = vec![
            menu::item("minimize", "Minimise", "caption-minimize"),
            zoom,
            menu::separator(),
            menu::item("close-window", "Close window", "caption-close").hint("Alt+F4"),
        ];
        self.menu_list("window", items, |w, id| match id {
            "restore" => w.window.unmaximize(),
            "maximize" => w.window.maximize(),
            "minimize" => w.window.minimize(),
            "close-window" => w.window.close(),
            _ => {}
        })
    }

    pub(super) fn control_action(self: &Rc<Self>, kind: ChromeView, cmd: Command) {
        let Some(c) = self.controls.get() else { return };
        // The blank tab's WebKit focus message can arrive after navigation
        // has moved focus to the page. It must not freeze the old address.
        if matches!(cmd, Command::Focus(true)) && !c.toolbar.view.is_focus() {
            return;
        }
        if matches!(
            cmd,
            Command::Tip { .. } | Command::TipOff | Command::Hover(_)
        ) {
            if let Some(s) = c.surface(kind) {
                self.hover_command(&s.view, cmd);
            }
            return;
        }
        if matches!(
            cmd,
            Command::TabDrag(_)
                | Command::Split(_)
                | Command::Tab { .. }
                | Command::Open(_)
                | Command::Focus(true)
        ) {
            self.hide_hover();
        }
        if matches!(
            cmd,
            Command::Open(_) | Command::Focus(true) | Command::Nav(_) | Command::Tab { .. }
        ) {
            self.close_popup();
        }
        let visible = self.model.borrow().visible();
        let tab = |id| host::tab_from_wire(id, &visible);
        match cmd {
            Command::TabDrag(action) if kind == ChromeView::Tabs => {
                self.tab_drag(&c.tabs.view, action)
            }
            Command::Split(action) if kind == ChromeView::Tabs => {
                self.drag_tile(&c.tabs.view, action)
            }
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
            Command::Open(OpenTarget::Split) => self.split_options(),
            Command::Open(action) => self.action(match action {
                OpenTarget::NewTab => "new",
                OpenTarget::ZoomReset => "reset",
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
            Command::ExtensionsButton { .. } if kind == ChromeView::Toolbar => {
                self.extensions_button()
            }
            Command::DownloadsToggle { .. } => self.downloads_bubble(false),
            Command::Caption(CaptionAction::SystemMenu) => self.window_menu(),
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
                    TabAction::Select => self.tab_clicked(id),
                    TabAction::Close => self.close(id),
                    TabAction::Pin => {
                        self.select(id);
                        self.action("pin")
                    }
                    TabAction::Mute => self.toggle_mute(id),
                    TabAction::Menu => self.tab_menu(id),
                    TabAction::DoubleClick => {
                        use crate::tab_options::DoubleClick;
                        let action = self.shared.settings.borrow().tabs.double_click;
                        match action {
                            DoubleClick::Close => self.close(id),
                            DoubleClick::Rename => self.title_prompt(id),
                            DoubleClick::Ignore => {}
                        }
                    }
                }
            }
            Command::TabSelection { ids } if kind == ChromeView::Tabs => {
                let selected = ids.into_iter().filter_map(tab).collect::<Vec<_>>();
                self.selected.replace(selected);
            }
            Command::TabMove { id, before } => {
                if let Some(id) = tab(id)
                    && (before == 0 || tab(before).is_some())
                {
                    self.move_strip_tab(id, tab(before));
                }
            }
            Command::TabStack { id, onto } => {
                if let (Some(from), Some(onto)) = (tab(id), tab(onto)) {
                    self.stack_drop(from, onto);
                }
            }
            Command::Group { action, key } => self.wire_group(key, action),
            Command::Side(SideAction::Workspace) => self.action("workspaces"),
            Command::Side(SideAction::Collapse) => {
                self.change_setting(|s| s.sidebar_collapsed = !s.sidebar_collapsed)
            }
            Command::Side(SideAction::NewTab) => self.action("new"),
            Command::RailWheel { d } if kind == ChromeView::Tabs => {
                let on = {
                    let s = self.shared.settings.borrow();
                    s.tabs.workspaces && s.tabs.workspace_scroll
                };
                if on {
                    self.step_workspace(d);
                }
            }
            Command::ClosedTabs => self.closed_menu(),
            _ => {}
        }
    }
}
