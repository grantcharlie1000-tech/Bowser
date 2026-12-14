//! Never make rendered web content click-through. Only an explicitly cut
//! blank chooser exposes the window behind it, and never under an overlay.
use super::*;
use gtk::cairo::{RectangleInt, Region};

impl Browser {
    pub(super) fn cut_out(self: &Rc<Self>, id: TabId) {
        let Some(layout) = self.model.borrow().split else {
            return;
        };
        let Some(view) = self.tiles.pickers.borrow().get(&id).cloned() else {
            return;
        };
        let display = gtk::prelude::WidgetExt::display(&self.window);
        if !self.shared.composited(&display) {
            self.message("Cutting out a pane needs a desktop compositor with transparency.");
            return;
        }
        let Some(other) = layout
            .tabs()
            .find(|&t| t != id && !self.tiles.cutouts.borrow().contains(&t))
        else {
            return;
        };
        if !self.tiles.cutouts.borrow_mut().insert(id) {
            return;
        }
        view.set_visible(false);
        self.select(other);
        if self.tiles.cutouts.borrow().len() == 1 {
            self.window.add_css_class("bowser-cutouts");
            let generation = self.tiles.generation.get();
            let previous = RefCell::new(None);
            self.window.add_tick_callback(glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move |win, _| {
                    if w.tiles.generation.get() != generation || w.tiles.cutouts.borrow().is_empty()
                    {
                        return glib::ControlFlow::Break;
                    }
                    let mut holes = Vec::new();
                    if w.popup.borrow().is_none() && !w.suggestions_visible() {
                        let frames = w.tiles.frames.borrow();
                        let (x, y) = win.surface_transform();
                        for tab in w.tiles.cutouts.borrow().iter() {
                            if let Some(bounds) =
                                frames.get(tab).and_then(|frame| frame.compute_bounds(win))
                            {
                                holes.push((
                                    bounds.x() as i32 + x.round() as i32,
                                    bounds.y() as i32 + y.round() as i32,
                                    bounds.width() as i32,
                                    bounds.height() as i32,
                                ));
                            }
                        }
                    }
                    if previous.borrow().as_ref() != Some(&holes) {
                        w.update_holes(&holes);
                        previous.replace(Some(holes));
                    }
                    glib::ControlFlow::Continue
                }
            ));
        }
    }

    fn update_holes(&self, holes: &[(i32, i32, i32, i32)]) {
        if let Some(surface) = self.window.surface() {
            let region = Region::create_rectangle(&RectangleInt::new(0, 0, 65535, 65535));
            for &(x, y, w, h) in holes {
                if w > 0 && h > 0 {
                    let _ = region.subtract_rectangle(&RectangleInt::new(x, y, w, h));
                }
            }
            surface.set_input_region(&region);
        }
    }

    pub(super) fn restore_cut_out(self: &Rc<Self>, id: TabId) {
        if !self.tiles.cutouts.borrow_mut().remove(&id) {
            return;
        }
        self.update_holes(&[]);
        if self.tiles.cutouts.borrow().is_empty() {
            self.window.remove_css_class("bowser-cutouts");
        }
        if let Some(view) = self.tiles.pickers.borrow().get(&id) {
            view.set_visible(true);
        }
        self.select(id);
    }

    pub(in crate::linux::browser) fn restore_opaque_panes(&self) {
        if !self.tiles.cutouts.borrow().is_empty() {
            self.clear_cutouts();
            for view in self.tiles.pickers.borrow().values() {
                view.set_visible(true);
            }
        }
    }

    pub(super) fn clear_cutouts(&self) {
        if !self.tiles.cutouts.take().is_empty() {
            self.window.remove_css_class("bowser-cutouts");
            self.update_holes(&[]);
        }
    }
}
