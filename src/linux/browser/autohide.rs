//! Pinned bars reserve space. A revealed bar floats above the page so
//! approaching the edge doesn't reflow the document under the pointer.
use super::*;
use crate::{
    address_settings::BarPosition,
    auto_hide::{self as rules, Bars, Fullscreen, Machine, Tick, Zone, Zones},
    chrome::layout::Arrangement,
    settings::TabLayout,
};
use gtk::{Align, Revealer, RevealerTransitionType as Slide};

// The toolbar document uses a 30 px row; leave 2 px above and below it.
const CHROME_ROW_HEIGHT: i32 = 34;

pub(super) struct Chrome {
    root: gtk::Box,
    header: Revealer,
    caption: Revealer,
    title: gtk::Box,
    label: gtk::Label,
    buttons: gtk::WindowControls,
    single_width: Cell<Option<i32>>,
    address_until: Cell<Option<u64>>,
    tabs: Revealer,
    bookmarks: Revealer,
    pub(super) has_bookmarks: Cell<bool>,
    machine: Cell<Machine>,
    polling: Cell<bool>,
    mode: Cell<Fullscreen>,
    pub(super) page: Cell<Option<TabId>>,
}

fn now() -> u64 {
    (glib::monotonic_time() / 1000) as u64
}

fn reveal(bar: &Revealer, show: bool, slide: Slide, animate: bool) {
    if bar.reveals_child() != show {
        bar.set_transition_type(slide);
        bar.set_transition_duration(if animate { 140 } else { 0 });
        bar.set_reveal_child(show);
    }
}

impl Chrome {
    pub(super) fn new(
        overlay: &gtk::Overlay,
        root: &gtk::Box,
        header: &gtk::Box,
        tabs: &gtk::Overlay,
        window: &gtk::ApplicationWindow,
    ) -> Self {
        header.add_css_class("bowser-floating");
        tabs.add_css_class("bowser-floating");
        let top = Revealer::new();
        top.set_child(Some(header));
        top.set_valign(Align::Start);
        let strip = Revealer::new();
        strip.set_child(Some(tabs));
        let bookmarks = Revealer::new();
        let caption = Revealer::new();
        caption.set_valign(Align::Start);
        let title = gtk::Box::new(Horizontal, 0);
        title.add_css_class("bowser-header");
        let buttons = gtk::WindowControls::new(gtk::PackType::End);
        buttons.set_decoration_layout(Some(":minimize,maximize,close"));
        buttons.set_valign(Align::Center);
        let label = gtk::Label::builder()
            .hexpand(true)
            .margin_start(8)
            // Let the sidebar set the width even when a long title is transparent.
            .max_width_chars(0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        window
            .bind_property("title", &label, "label")
            .sync_create()
            .build();
        title.append(&label);
        title.append(&buttons);
        let handle = gtk::WindowHandle::builder().child(&title).build();
        caption.set_child(Some(&handle));
        for bar in [&bookmarks, &strip, &top, &caption] {
            overlay.add_overlay(bar);
        }
        Self {
            root: root.clone(),
            caption,
            title,
            label,
            buttons,
            single_width: Cell::default(),
            address_until: Cell::default(),
            header: top,
            tabs: strip,
            bookmarks,
            has_bookmarks: Cell::default(),
            machine: Cell::default(),
            polling: Cell::default(),
            mode: Cell::default(),
            page: Cell::default(),
        }
    }
    pub(super) fn attach_bookmarks(&self, view: &WebView) {
        view.add_css_class("bowser-floating");
        self.bookmarks.set_child(Some(view));
    }
}

struct Config {
    plan: rules::Plan,
    zones: Zones,
    allow: bool,
    overlay_panel: bool,
    bottom: bool,
    right: bool,
    vertical: bool,
    bookmarks_bottom: bool,
    show_tabs: bool,
    hide_header: bool,
    address: bool,
    arrangement: Arrangement,
    zen: bool,
    single: bool,
    tabs_first: bool,
    html: bool,
    sidebar_width: i32,
}

impl Browser {
    fn chrome_config(&self) -> Config {
        let s = self.shared.settings.borrow();
        let html = self.shared.ui.is_some();
        let arrangement = Arrangement::from_settings(&s);
        let vertical = arrangement.sidebar_side().is_some();
        let right = s.tab_layout == TabLayout::VerticalRight;
        let enabled = s.tab_bar_visible;
        let basic = rules::effective(s.frameless, &s.auto_hide, self.chrome.mode.get());
        let effective = rules::with_compact_sidebar(basic, vertical && s.sidebar_collapsed);
        let plan = rules::plan_for(effective.hidden, s.tab_layout, enabled);
        let bookmarks_bottom = s.address.bar_position == BarPosition::Bottom;
        let zen = vertical && arrangement.address_bar_visible && html && self.html_controls();
        let mut zones = rules::zones(plan, self.chrome.has_bookmarks.get(), bookmarks_bottom);
        let hide_header = if zen {
            plan.sidebar
        } else if vertical {
            basic.hidden.contains(Bars::ADDRESS)
        } else {
            plan.top
        };
        if hide_header && !zen {
            zones = zones.with(Zone::Top);
        }
        Config {
            plan,
            zones,
            allow: effective.reveal,
            overlay_panel: rules::panel_overlays(s.frameless, effective.hidden),
            bottom: arrangement.tabs_at_bottom(),
            right,
            vertical,
            bookmarks_bottom,
            show_tabs: enabled,
            hide_header,
            address: arrangement.address_bar_visible || self.chrome.address_until.get().is_some(),
            zen,
            html,
            single: arrangement.base_variant() == TabLayout::SingleRow
                && html
                && self.html_controls(),
            tabs_first: arrangement.base_variant() == TabLayout::TabsTop,
            arrangement,
            sidebar_width: i32::from(s.effective_sidebar_width()),
        }
    }

    pub(super) fn floating_sidebar(&self) -> bool {
        let c = self.chrome_config();
        c.vertical && c.plan.sidebar
    }

    pub(super) fn floating_panel(&self) -> bool {
        self.chrome_config().overlay_panel
    }

    pub(super) fn chrome_layout(&self, animate: bool) {
        let c = self.chrome_config();
        let bars = &self.chrome;
        let shown = bars.machine.get().shown();
        let top_shown = shown.contains(Zone::Top);
        let side_shown = shown.contains(Zone::Sidebar);
        let header =
            c.allow && c.address && (!c.hide_header || if c.zen { side_shown } else { top_shown });
        let hidden_tabs = c.plan.top || c.plan.sidebar;
        for (bar, overlay) in [
            (&bars.header, c.hide_header),
            (&bars.tabs, hidden_tabs),
            (
                &bars.caption,
                if c.zen { c.plan.sidebar } else { c.plan.top },
            ),
            (&bars.bookmarks, c.plan.bookmarks),
        ] {
            if overlay {
                bar.add_css_class("bowser-raised");
            } else {
                bar.remove_css_class("bowser-raised");
            }
        }
        let tabs = c.allow
            && c.show_tabs
            && (!hidden_tabs || if c.vertical { side_shown } else { top_shown });
        let mark_zone = if rules::bookmarks_ride_with_top(c.plan, c.bookmarks_bottom) {
            Zone::Top
        } else {
            Zone::Bookmarks
        };
        let marks =
            c.allow && bars.has_bookmarks.get() && (!c.plan.bookmarks || shown.contains(mark_zone));
        let header_h = if c.zen {
            82
        } else if self.html_controls() {
            CHROME_ROW_HEIGHT
        } else {
            self.header.measure(Vertical, -1).1.max(42)
        };
        let title = c.zen || c.arrangement.has_title_row();
        let title_h = if title && c.html { 38 } else { 0 };
        let buttons_w = if c.html {
            bars.buttons.measure(Horizontal, -1).1
        } else {
            0
        };
        let tab_h = if c.single {
            header_h
        } else {
            self.tab_height()
        };
        let caption = c.html
            && c.allow
            && if c.zen {
                tabs
            } else {
                !c.plan.top || top_shown
            };
        let address_bottom = !c.zen && c.arrangement.address_bar_at_bottom();
        let caption_on_tabs = caption
            && !title
            && tabs
            && !c.vertical
            && !c.bottom
            && (c.tabs_first || c.single || !header || address_bottom);
        let caption_on_header = caption && !title && !caption_on_tabs && header && !address_bottom;
        let separate_caption = caption && !c.zen && !caption_on_tabs && !caption_on_header;
        let top_title = if separate_caption {
            title_h.max(CHROME_ROW_HEIGHT)
        } else {
            0
        };
        let pinned_header =
            if header && !c.hide_header && !c.zen && c.arrangement.address_bar_visible {
                header_h
            } else {
                0
            };
        let pinned_tabs = if tabs && !hidden_tabs && !c.vertical && !c.single {
            tab_h
        } else {
            0
        };
        let pinned_side = if tabs && !hidden_tabs && c.vertical {
            c.sidebar_width
        } else {
            0
        };
        let pinned_title = if !c.plan.top { top_title } else { 0 };
        let pinned_marks = if marks && !c.plan.bookmarks { 28 } else { 0 };
        let root = &bars.root;
        root.set_margin_top(
            pinned_title
                + if address_bottom { 0 } else { pinned_header }
                + if c.bottom { 0 } else { pinned_tabs }
                + if c.bookmarks_bottom { 0 } else { pinned_marks },
        );
        root.set_margin_bottom(
            if address_bottom { pinned_header } else { 0 }
                + if c.bottom { pinned_tabs } else { 0 }
                + if c.bookmarks_bottom { pinned_marks } else { 0 },
        );
        root.set_margin_start(if c.right { 0 } else { pinned_side });
        root.set_margin_end(if c.right { pinned_side } else { 0 });

        let side = if c.right { Align::End } else { Align::Start };
        let column = if c.zen { c.sidebar_width } else { -1 };
        let width = c.single.then_some(480 + c.arrangement.bar_room);
        if bars.single_width.replace(width) != width {
            self.overlay.queue_allocate();
        }
        bars.label.set_visible(title);
        bars.label
            .set_opacity(if c.zen && !c.arrangement.title_bar {
                0.
            } else {
                1.
            });
        bars.caption.set_halign(if c.zen {
            side
        } else if title {
            Align::Fill
        } else {
            Align::End
        });
        let caption_h = if title {
            title_h
        } else if caption_on_tabs {
            tab_h
        } else {
            CHROME_ROW_HEIGHT
        };
        bars.title.set_size_request(column, caption_h);
        self.stack_toolbar(c.zen);
        self.header.set_size_request(column, header_h);
        self.address_host
            .set_margin_end(if caption_on_header { buttons_w } else { 0 });
        bars.header
            .set_halign(if c.zen { side } else { Align::Fill });
        bars.header.set_valign(if address_bottom {
            Align::End
        } else {
            Align::Start
        });
        bars.header.set_margin_top(if address_bottom {
            0
        } else {
            top_title + if c.tabs_first && tabs { tab_h } else { 0 }
        });
        bars.header
            .set_margin_bottom(if address_bottom && c.bottom && tabs {
                tab_h
            } else {
                0
            });

        let top_address = if header && !address_bottom {
            header_h
        } else {
            0
        };
        bars.tabs
            .set_halign(if c.vertical { side } else { Align::Fill });
        bars.tabs.set_valign(if c.vertical {
            Align::Fill
        } else if c.bottom {
            Align::End
        } else {
            Align::Start
        });
        bars.tabs.set_margin_top(if c.bottom {
            0
        } else {
            top_title
                + if c.tabs_first || c.single {
                    0
                } else {
                    top_address
                }
        });
        self.tab_host
            .set_margin_end(if caption_on_tabs { buttons_w } else { 0 });
        self.tab_host
            .set_height_request(if c.vertical { -1 } else { tab_h });
        let side_slide = if c.right {
            Slide::SlideLeft
        } else {
            Slide::SlideRight
        };
        let tabs_slide = if c.vertical {
            side_slide
        } else if c.bottom {
            Slide::SlideUp
        } else {
            Slide::SlideDown
        };
        bars.bookmarks.set_valign(if c.bookmarks_bottom {
            Align::End
        } else {
            Align::Start
        });
        bars.bookmarks
            .set_margin_start(if c.right { 0 } else { pinned_side });
        bars.bookmarks
            .set_margin_end(if c.right { pinned_side } else { 0 });
        bars.bookmarks
            .set_margin_top(if c.bookmarks_bottom || c.zen {
                0
            } else {
                top_title
                    + top_address
                    + if tabs && !c.vertical && !c.bottom && !c.single {
                        tab_h
                    } else {
                        0
                    }
            });
        bars.bookmarks.set_margin_bottom(if c.bookmarks_bottom {
            (if c.bottom && tabs { tab_h } else { 0 })
                + if address_bottom && header {
                    header_h
                } else {
                    0
                }
        } else {
            0
        });
        reveal(
            &bars.caption,
            caption,
            if c.zen { side_slide } else { Slide::SlideDown },
            animate,
        );
        // A WebKit surface must be mapped to finish the renderer handshake, even
        // when the user's initial layout has hidden one or both of the bars.
        let loading = self.loading_controls();
        for (bar, shown) in [(&bars.header, header), (&bars.tabs, tabs)] {
            bar.set_opacity(if loading && !shown { 0.01 } else { 1. });
            bar.set_can_target(!loading || shown);
        }
        reveal(
            &bars.header,
            header || loading,
            if c.zen {
                side_slide
            } else if address_bottom {
                Slide::SlideUp
            } else {
                Slide::SlideDown
            },
            animate,
        );
        reveal(&bars.tabs, tabs || loading, tabs_slide, animate);
        reveal(
            &bars.bookmarks,
            marks,
            if c.bookmarks_bottom {
                Slide::SlideUp
            } else {
                Slide::SlideDown
            },
            animate,
        );
    }

    fn tab_height(&self) -> i32 {
        if self.shared.ui.is_some() && self.html_controls() {
            CHROME_ROW_HEIGHT
        } else {
            46
        }
    }

    pub(super) fn reset_bars(&self) {
        self.chrome.machine.set(Machine::default());
        self.chrome_layout(false);
        self.panel_layout();
    }

    pub(super) fn in_fullscreen(&self) -> bool {
        self.chrome.mode.get() != Fullscreen::No
    }

    pub(super) fn set_page_fullscreen(&self, id: TabId, on: bool) {
        if !rules::page_fullscreen_event_applies(
            on,
            id == self.active(),
            self.chrome.page.get() == Some(id),
        ) {
            return;
        }
        self.chrome.page.set(on.then_some(id));
        self.fullscreen(on);
    }

    pub(super) fn fullscreen(&self, on: bool) {
        if !on {
            self.chrome.page.take();
        }
        self.chrome.mode.set(if !on {
            Fullscreen::No
        } else if self.chrome.page.get().is_some() {
            Fullscreen::Page
        } else {
            Fullscreen::Window
        });
        self.reset_bars();
        if on {
            self.window.fullscreen()
        } else {
            self.window.unfullscreen()
        }
    }

    pub(super) fn connect_auto_hide(self: &Rc<Self>) {
        // In a single row the tabs get all space to the right of the toolbar.
        // Let GTK run this on every allocation, including a live window resize.
        self.overlay.connect_get_child_position(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            None,
            move |layer, child| {
                let bars = &w.chrome;
                let wanted = bars.single_width.get()?;
                let width = layer.width().max(1);
                let left = wanted.min((width - 310).max(width / 2)).max(1);
                let (x, span) = if child == &bars.header {
                    (0, left)
                } else if child == &bars.tabs {
                    (left, (width - left).max(1))
                } else {
                    return None;
                };
                Some(gdk::Rectangle::new(
                    x,
                    0,
                    span,
                    child.measure(Vertical, -1).1,
                ))
            }
        ));
        let motion = gtk::EventControllerMotion::new();
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        motion.connect_motion(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |_, _, _| {
                if !w.chrome.polling.get() && w.auto_tick() {
                    w.poll_bars();
                }
            }
        ));
        self.window.add_controller(motion);
        self.window.connect_fullscreened_notify(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |win| {
                if !win.is_fullscreen() {
                    w.chrome.mode.set(Fullscreen::No);
                    w.chrome.page.take();
                } else if !w.in_fullscreen() {
                    w.chrome.mode.set(Fullscreen::Window);
                }
                w.reset_bars();
            }
        ));
    }

    pub(super) fn reveal_address(self: &Rc<Self>) {
        let c = self.chrome_config();
        if !c.allow || (!c.hide_header && c.arrangement.address_bar_visible) {
            return;
        }
        if !c.arrangement.address_bar_visible {
            self.chrome.address_until.set(Some(now() + 250));
        }
        let mut m = self.chrome.machine.get();
        m.reveal(
            Zones::NONE.with(if c.zen { Zone::Sidebar } else { Zone::Top }),
            now(),
        );
        self.chrome.machine.set(m);
        self.chrome_layout(false);
        self.poll_bars();
    }

    fn poll_bars(self: &Rc<Self>) {
        if self.chrome.polling.replace(true) {
            return;
        }
        glib::timeout_add_local(
            Duration::from_millis(40),
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move || {
                    if w.auto_tick() {
                        glib::ControlFlow::Continue
                    } else {
                        w.chrome.polling.set(false);
                        glib::ControlFlow::Break
                    }
                }
            ),
        );
    }

    fn auto_tick(&self) -> bool {
        let c = self.chrome_config();
        if let Some(at) = self.chrome.address_until.get() {
            if now() >= at && !self.editing_text() && !self.suggestions_visible() {
                self.chrome.address_until.set(None);
                self.chrome_layout(false);
            } else if c.zones.is_empty() {
                return true;
            }
        }
        if !c.allow || c.zones.is_empty() {
            return false;
        }
        let bars = &self.chrome;
        let mut m = bars.machine.get();
        let at = now();
        let point = self
            .pointer()
            .map(|(_, _, x, y)| gtk::graphene::Point::new(x as f32, y as f32));
        let mut over = false;
        let mut candidate = None;
        if let Some(p) = point {
            let x = p.x() as i32;
            let y = p.y() as i32;
            let bottom = y > self.window.height() - 7;
            let top = y < 7;
            if (if c.right {
                x > self.window.width() - 7
            } else {
                x < 7
            }) && c.zones.contains(Zone::Sidebar)
            {
                candidate = Some(Zone::Sidebar)
            } else if (top || ((c.bottom || c.arrangement.address_bar_at_bottom()) && bottom))
                && c.zones.contains(Zone::Top)
            {
                candidate = Some(Zone::Top)
            } else if c.zones.contains(Zone::Bookmarks)
                && if c.bookmarks_bottom {
                    bottom
                } else {
                    self.viewport
                        .compute_bounds(&self.window)
                        .is_some_and(|b| (b.y() as i32 - y).abs() < 6)
                }
            {
                candidate = Some(Zone::Bookmarks);
            }
            over = [&bars.header, &bars.tabs, &bars.bookmarks, &bars.caption]
                .into_iter()
                .any(|bar| {
                    bar.reveals_child()
                        && bar.can_target()
                        && bar
                            .compute_bounds(&self.window)
                            .is_some_and(|r| r.contains_point(&p))
                });
        }
        for zone in [Zone::Top, Zone::Sidebar, Zone::Bookmarks] {
            if candidate == Some(zone) {
                m.enter_sensor(zone, at)
            } else {
                m.leave_sensor(zone)
            }
        }
        let changed = m.tick(
            at,
            Tick {
                pointer_over_bars: over,
                held: self.editing_text()
                    || self.popup.borrow().is_some()
                    || self.suggestions_visible()
                    || self.dragging.borrow().is_some()
                    || self.hover.engaged(),
            },
        );
        bars.machine.set(m);
        if changed {
            self.chrome_layout(true);
        }
        m.active() || bars.address_until.get().is_some()
    }
}
