//! Pure decisions of the native window code (range A). Each test names the commit whose fix it guards.

use crate::win32::html_dialog::dialog_rect;
use crate::win32::html_hover::{user_is_away, Foreground};
use crate::win32::window::{rail_menu_anchor, should_focus_page_after_commit, workspace_move_enabled};
use proptest::prelude::*;
use windows::Win32::Foundation::{POINT, RECT};

fn rect() -> impl Strategy<Value = RECT> {
    (-3000..3000i32, -3000..3000i32, 1..3000i32, 1..3000i32)
        .prop_map(|(left, top, w, h)| RECT { left, top, right: left + w, bottom: top + h })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// c32a7a46f: "Move up" and "Move down" are enabled only when the workspace can move that way.
    #[test]
    fn fix_c32a7a46f_workspace_move_only_when_possible(count in 0usize..20, index in prop::option::of(0usize..20)) {
        let index = index.filter(|i| *i < count);
        let (up, down) = workspace_move_enabled(index, count);
        prop_assert_eq!(up, index.is_some_and(|i| i > 0));
        prop_assert_eq!(down, index.is_some_and(|i| i + 1 < count));
    }

    /// c32a7a46f: a rail context menu opens rightwards from the rail, never over the window edge.
    #[test]
    fn fix_c32a7a46f_rail_menu_opens_right_of_rail(x in -2000..2000i32, y in -2000..2000i32, rail_right in 0..400i32) {
        let anchor = rail_menu_anchor(POINT { x, y }, rail_right);
        prop_assert!(anchor.x >= rail_right);
        prop_assert!(anchor.x >= x);
        prop_assert_eq!(anchor.y, y);
    }

    /// 27d194760: a dialog that fits the monitor work area is placed wholly inside it.
    #[test]
    fn fix_27d194760_dialog_stays_in_work_area(owner in rect(), work in rect(), w in 1..3000i32, h in 1..3000i32, fit: bool) {
        prop_assume!(fit || (w <= work.right - work.left && h <= work.bottom - work.top));
        let r = dialog_rect(owner, work, w, h, fit);
        prop_assert!(r.left >= work.left && r.top >= work.top, "{r:?} starts outside {work:?}");
        prop_assert!(r.right <= work.right && r.bottom <= work.bottom, "{r:?} ends outside {work:?}");
        prop_assert!(r.right - r.left <= w && r.bottom - r.top <= h);
    }
}

/// 3cc53342c: only another application in the foreground means the user went away. A hidden popup
/// of Bowser's own that kept the foreground closed every tooltip. The domain is finite, so every
/// value is checked.
#[test]
fn fix_3cc53342c_only_another_app_is_away() {
    for foreground in [Foreground::Here, Foreground::Own, Foreground::StaleOwn, Foreground::Other] {
        assert_eq!(user_is_away(foreground), foreground == Foreground::Other, "{foreground:?}");
    }
}

/// 817023c45: an HTML panel draws its own header, so the side panel host gives it no native title
/// row (a second one doubled it); native content keeps one at every DPI.
#[test]
fn fix_817023c45_html_panels_have_no_native_header() {
    for dpi in [96u32, 120, 144, 168, 192, 240, 288] {
        assert_eq!(crate::win32::side_panel::header_px(false, dpi), 0, "dpi {dpi}");
        assert!(crate::win32::side_panel::header_px(true, dpi) > 0, "dpi {dpi}");
    }
}

/// Every combination of focus, edits, explicit focus claims, submission, blank pages and popups.
#[test]
fn fix_cf81562c8_e2df63915_commit_focus_rule() {
    for flags in 0u8..64 {
        let [focused, edited, claimed, submitted, blank, popup] =
            [1, 2, 4, 8, 16, 32].map(|bit| flags & bit != 0);
        let can_take_focus = focused && !blank && !popup;
        assert_eq!(
            should_focus_page_after_commit(focused, edited, claimed, submitted, blank, popup),
            can_take_focus && (submitted || !(edited || claimed)),
            "focus inputs {flags:06b}"
        );
    }
}
