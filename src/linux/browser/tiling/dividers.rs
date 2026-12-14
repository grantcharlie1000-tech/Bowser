use super::*;
use crate::split_view::{MAX_RATIO, MIN_RATIO};

fn distance_to_grip(paned: &gtk::Paned, layer: &gtk::Overlay, x: f64, y: f64) -> Option<i32> {
    let frame = paned.compute_bounds(layer)?;
    let (x, y) = (
        x.round() as i32 - frame.x() as i32,
        y.round() as i32 - frame.y() as i32,
    );
    if x < 0 || y < 0 || x >= paned.width() || y >= paned.height() {
        return None;
    }
    let pos = if paned.orientation() == Horizontal {
        x
    } else {
        y
    };
    Some((pos - paned.position() - if paned.is_wide_handle() { 2 } else { 0 }).abs())
}

impl Browser {
    // The overlapping WebViews otherwise reduce GTK's wide drag target to the
    // visible separator (one pixel in compact mode).
    pub(super) fn divider_input(self: &Rc<Self>) {
        let drag = gtk::GestureDrag::new();
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        let held = Rc::new(RefCell::new(None));
        drag.connect_drag_begin(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[strong]
            held,
            move |gesture, x, y| {
                held.take();
                if w.tiles.mounted.get().is_some() && !w.tiles.updating.get() {
                    for pane in std::iter::once(&w.split).chain(w.tiles.dividers.borrow().iter()) {
                        if distance_to_grip(pane, &w.page_layer, x, y).is_some_and(|d| d <= 5) {
                            held.replace(Some((pane.clone(), pane.position())));
                            gesture.set_state(gtk::EventSequenceState::Claimed);
                            return;
                        }
                    }
                }
                gesture.set_state(gtk::EventSequenceState::Denied);
            }
        ));
        drag.connect_drag_update(glib::clone!(
            #[strong]
            held,
            move |_, dx, dy| {
                if let Some((pane, start)) = held.borrow().as_ref() {
                    let offset = if pane.orientation() == Horizontal {
                        dx
                    } else {
                        dy
                    };
                    let len = length(pane);
                    let pos = (start + offset.round() as i32).clamp(
                        len * i32::from(MIN_RATIO) / 100,
                        len * i32::from(MAX_RATIO) / 100,
                    );
                    pane.set_position(pos);
                }
            }
        ));
        drag.connect_drag_end(move |_, _, _| {
            held.take();
        });
        self.page_layer.add_controller(drag);
    }
}
