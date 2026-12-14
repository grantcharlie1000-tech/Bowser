//! Chrome layout and HTML chrome host regressions (range A). Each test names the commit whose fix
//! it guards.

use crate::chrome::layout::{compute_arranged_in_frame, Arrangement};
use crate::layout_prefs::BarPosition;
#[cfg(windows)]
use crate::chrome_host::host::{view_accepts_command, View};
#[cfg(windows)]
use crate::chrome_host::protocol::{Command, SideAction};
use crate::settings::TabLayout;
use proptest::prelude::*;

/// 5c11d8a41: the Tabs view (which hosts the vertical sidebar) may send every side command:
/// workspace, new tab, collapse and hover were dropped. Views that never show the sidebar may not.
/// The domain is finite, so every value is checked.
#[cfg(windows)]
#[test]
fn fix_5c11d8a41_tabs_view_accepts_side_commands() {
    let actions = [SideAction::Workspace, SideAction::NewTab, SideAction::Collapse, SideAction::Hover(true), SideAction::Hover(false)];
    for action in actions {
        let command = Command::Side(action);
        assert!(view_accepts_command(View::Tabs, &command), "{action:?}");
        for view in [View::Toolbar, View::Rail, View::Panel, View::Popup, View::Dialog] {
            assert!(!view_accepts_command(view, &command), "{view:?} {action:?}");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// 66a302a87: in a sidebar layout there is no tab row, so fitting group slots never places an
    /// overflow picker (it would sit above the window).
    #[test]
    fn fix_66a302a87_sidebar_layout_has_no_overflow_picker(
        right: bool,
        address_bar_visible: bool,
        bottom: bool,
        width in 200..3000i32,
        height in 200..2000i32,
        dpi in prop::sample::select(vec![96u32, 120, 144, 192]),
        tab_count in 0usize..80,
        slots in prop::collection::vec((any::<bool>(), any::<bool>(), any::<bool>()), 0..80),
    ) {
        let arrangement = Arrangement {
            tabs: if right { TabLayout::VerticalRight } else { TabLayout::Vertical },
            address_bar: if bottom { BarPosition::Bottom } else { BarPosition::Top },
            address_bar_visible,
            ..Arrangement::default()
        };
        let active = tab_count.saturating_sub(1);
        let (layout, _) = compute_arranged_in_frame(arrangement, width, height, dpi, tab_count, active, false, 260, true, 36);
        let layout = layout.with_group_slots(
            slots.iter().map(|s| s.0),
            slots.iter().map(|s| s.1),
            slots.iter().map(|s| s.2),
        );
        prop_assert!(layout.tab_menu_button.is_empty(), "picker at {:?}", layout.tab_menu_button);
        prop_assert!(layout.tab_row.is_empty());
    }
}
