use super::*;
use crate::{
    chrome_host::{address_page, split},
    site_security::{self, LoadState},
    tab_groups::TabGroupKey,
};

impl Browser {
    pub(in crate::linux::browser) fn browser_palette(&self) -> (theme::Palette, theme::Appearance) {
        let settings = self.shared.settings.borrow();
        let display = gtk::prelude::WidgetExt::display(&self.window);
        let solid = !self.shared.composited(&display)
            || settings.themes.contrast == crate::theme_custom::Contrast::High
            || self.shared.appearance.force_solid
            || gtk::Settings::default()
                .and_then(|s| s.gtk_theme_name())
                .is_some_and(|n| {
                    let name = n.to_ascii_lowercase();
                    name.contains("highcontrast") || name.contains("high-contrast")
                });
        let (palette, appearance) = theme::themed(
            self.shared.appearance.chrome.get(),
            solid,
            &crate::theme_custom::user_theme(
                &settings,
                self.desktop_accent(),
                self.page_colour(self.active()),
            ),
        );
        let look = settings
            .private_theme
            .appearance(self.private(self.active()), appearance);
        if look == appearance {
            (palette, appearance)
        } else {
            (theme::palette(look, solid).clone(), look)
        }
    }

    fn desktop_accent(&self) -> Option<theme::Rgba> {
        let style = self.window.style_context();
        let colour = style
            .lookup_color("accent_bg_color")
            .or_else(|| style.lookup_color("theme_selected_bg_color"))?;
        let channel = |n: f32| (n * 255.).round() as u8;
        Some(theme::Rgba {
            r: channel(colour.red()),
            g: channel(colour.green()),
            b: channel(colour.blue()),
            a: 255,
        })
    }

    pub(in crate::linux::browser) fn view_state(&self) -> wire::ViewState {
        let settings = self.shared.settings.borrow();
        let url = self.url();
        let parsed = Url::parse(&url).ok();
        let view = self.view();
        let loading = view.as_ref().is_some_and(|v| v.is_loading());
        let load = if loading {
            LoadState::Loading
        } else if url.starts_with("https:")
            && !view.as_ref().is_some_and(|v| {
                v.uri().as_deref() == Some(&url) && v.tls_info().is_some_and(|(_, e)| e.is_empty())
            })
        {
            LoadState::Failed { certificate: false }
        } else {
            LoadState::Loaded
        };
        let site = site_security::classify(parsed.as_ref(), load);
        let (palette, appearance) = self.browser_palette();
        let (reader, translate) = self.reading_buttons();
        let dark = appearance == theme::Appearance::Dark;
        wire::ViewState {
            scale: self.window.scale_factor() as f32,
            pillx: 0,
            pillw: 0,
            menux: 0,
            solid: palette.window.a == 255,
            dark,
            back: view.as_ref().is_some_and(|v| v.can_go_back()),
            forward: view.as_ref().is_some_and(|v| v.can_go_forward()),
            loading,
            split: self.model.borrow().split.is_some(),
            bookmarked: self.shared.bookmarks.borrow().find_url(&url).is_some(),
            progress: view
                .as_ref()
                .map_or(0, |v| (v.estimated_load_progress() * 100.) as u8),
            show_progress: settings.show_load_progress,
            security: host::security_of(site),
            label: site.summary().into(),
            permblocked: self.denied_here(),
            zoom: view
                .as_ref()
                .map_or(100, |v| site_prefs::percent_of_factor(v.zoom_level())),
            show_zoom: settings.show_zoom_indicator,
            private: self.private(self.active()),
            reader,
            translate,
            font_scale: crate::layout_prefs::chrome_scale_percent(&settings),
            ui_font: settings.ui_font.clone(),
            density: settings.ui_density,
            compact_menus: settings.compact_menus,
            look: crate::window_prefs::Look::of(&settings.window, !self.window.is_active()),
            bar: wire::BarItems {
                items: Some(settings.toolbar_buttons.join(",")),
                tools: host::panels::toolbar::tool_buttons(&settings.toolbar_buttons),
                extra: crate::toolbar_prefs::right_static_px(&settings).max(0) as u32,
                feeds: self.page_feeds().len() as u32,
            },
            theme: host::theme_tokens(&palette),
        }
    }

    pub(in crate::linux::browser) fn strip_rows(&self) -> Vec<(TabId, Option<TabGroupKey>)> {
        self.model
            .borrow()
            .strip(self.shared.settings.borrow().automatic_tab_grouping)
    }

    pub(super) fn control_state(&self, kind: ChromeView) -> Vec<String> {
        let s = self.shared.settings.borrow();
        let state = self.view_state();
        let m = self.model.borrow();
        let active = m.tabs.active();
        let pair = m
            .split
            .or(m.parked)
            .and_then(|view| {
                let pair = (
                    host::tab_to_wire(view.left)?,
                    host::tab_to_wire(view.right)?,
                    view.focused,
                    m.split.is_some(),
                    view.orientation,
                );
                if view.is_pair() {
                    return Some(split::pair_json(Some(pair)));
                }
                let panes = view
                    .panes()
                    .filter_map(|(pane, id)| Some((host::tab_to_wire(id)?, view.zone_of(pane))))
                    .collect::<Vec<_>>();
                Some(split::layout_json(pair, &panes, view.focused_zone()))
            })
            .unwrap_or_else(|| split::pair_json(None));
        match kind {
            ChromeView::Toolbar => {
                let url = self.url();
                let engines = self.shared.engines.borrow();
                let chosen = self.controls.get().and_then(|c| c.engine.borrow().clone());
                let engine = chosen
                    .as_deref()
                    .and_then(|id| engines.find(id))
                    .or_else(|| {
                        (s.address.keep_engine && !state.private)
                            .then(|| engines.find(&s.address.last_engine))
                            .flatten()
                    })
                    .unwrap_or_else(|| engines.effective(state.private));
                let selected = engines
                    .engines()
                    .iter()
                    .position(|e| e.id == engine.id)
                    .unwrap_or_default();
                let host = engine::web_url(&url)
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_default();
                let text = if let Some(c) = self.controls.get()
                    && c.editing.get()
                    && c.active.get() == Some(active)
                    && let Some(old) = c.toolbar.last.borrow().get(1)
                {
                    old.clone()
                } else {
                    self.address_message(&url, false)
                };
                let movable = !s.tab_bar_visible
                    || s.tab_layout == settings::TabLayout::TabsBottom
                    || (s.tab_layout == settings::TabLayout::ToolbarTop
                        && s.address_bar_position == crate::layout_prefs::BarPosition::Top);
                vec![
                    state.flex_json(!movable || s.centred_address_bar),
                    text,
                    address_page::addr_json(&s.address, &host),
                    address_page::sfield_json(&s.address, &engines, selected),
                    self.shared
                        .download_log
                        .borrow()
                        .snapshot_for_toolbar()
                        .json(),
                    self.shared.extensions.button(state.private, &url),
                    pair,
                ]
            }
            ChromeView::Tabs => {
                let layout = match s.tab_layout {
                    settings::TabLayout::Vertical | settings::TabLayout::VerticalRight => {
                        wire::LayoutMode::Vertical {
                            right: s.tab_layout == settings::TabLayout::VerticalRight,
                            rail: s.sidebar_collapsed,
                            float: self.floating_sidebar(),
                        }
                    }
                    _ => wire::LayoutMode::Horizontal {
                        bottom: s.tab_layout == settings::TabLayout::TabsBottom,
                    },
                };
                let opts = &s.tabs;
                let tabopts = wire::StripOptions {
                    close_left: opts.close_button_left,
                    close_always: opts.close_button_always,
                    scroll: opts.scroll_tabs,
                    min_width: opts.active_min_width.0,
                    indicator: opts.load_indicator.key(),
                    wheel: opts.wheel_switch,
                    separator: opts.pinned_separator,
                    align_close: opts.align_close_button,
                    selection: opts.selection,
                    selection_active: opts.selection_active,
                    remove_spacing: opts.remove_spacing_maximised,
                    maximised: self.window.is_maximized(),
                    closed: m.closed.len() as u32,
                    closed_button: s.toolbar_tabs.iter().any(|id| id == "closed-tabs"),
                    tools: host::panels::toolbar::tool_buttons(&s.toolbar_tabs),
                };
                let ws = m.spaces.active();
                let workspace = wire::workspace_json_with(
                    &self.workspace_title(ws),
                    &format!("g:{}", ws.icon().key()),
                    ws.emoji(),
                    opts.workspaces,
                )
                .unwrap();
                let views = self.views.borrow();
                let icons = self.icons.borrow();
                let rows = self
                    .strip_rows()
                    .into_iter()
                    .filter_map(|(id, group)| {
                        let t = m.tabs.get(id)?;
                        let v = views.get(&id);
                        let loading = v.is_some_and(|v| v.is_loading());
                        let extra = m.extra.get(&id).cloned().unwrap_or_default();
                        let title = extra.display_title(&t.title);
                        Some(host::TabRow {
                            id,
                            title: if title.is_empty() {
                                t.url.clone().unwrap_or_else(|| "New tab".into())
                            } else {
                                title.to_owned()
                            },
                            pinned: t.pinned,
                            private: m.private.contains(&id),
                            loading,
                            muted: v.is_some_and(|v| v.is_muted()),
                            marker: self.hover.marker(id, group.as_ref()),
                            group: group
                                .as_ref()
                                .map(|key| host::row_group(key, m.preferences())),
                            has_favicon: icons.contains_key(&id),
                            marks: wire::TabMarks {
                                progress: v
                                    .filter(|_| loading)
                                    .map(|v| (v.estimated_load_progress() * 100.) as u8),
                                reload: extra
                                    .reload
                                    .map(|timer| timer.remaining_secs(std::time::Instant::now())),
                                notify: if opts.title_notifications {
                                    extra.notify
                                } else {
                                    0
                                },
                                idle: extra.last_used > 0
                                    && crate::tab_options::is_inactive(
                                        opts,
                                        crate::tab_state::unix_now()
                                            .saturating_sub(extra.last_used),
                                    ),
                                unread: opts.unread_indicator && extra.unread,
                                asleep: opts.dim_hibernated
                                    && v.is_none()
                                    && t.url.as_deref().and_then(engine::web_url).is_some(),
                            },
                        })
                    })
                    .collect::<Vec<_>>();
                let mut messages = vec![
                    state.theme_only().to_json(),
                    wire::layout_json(layout),
                    workspace,
                    wire::tabopts_json(&tabopts),
                    wire::tabs_json(
                        host::tab_to_wire(active).unwrap_or_default(),
                        &host::tab_items(&rows),
                    ),
                    pair,
                ];
                messages.extend(rows.iter().filter_map(|row| {
                    wire::fav_json(host::tab_to_wire(row.id)?, icons.get(&row.id)?)
                }));
                messages
            }
            ChromeView::Rail => vec![],
        }
    }
}
