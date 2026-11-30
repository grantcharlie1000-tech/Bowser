use proptest::prelude::*;
use crate::chrome::layout::Hit;
use crate::win32::window::inert_while_waiting;

/// Which HTML view (0 toolbar, 1 tabs/sidebar, 2 rail) draws the native control behind a hit, if any.
fn view_of(hit: Hit) -> Option<usize> {
    match hit {
        Hit::Back | Hit::Forward | Hit::Reload | Hit::Omnibox | Hit::SiteInfo | Hit::Split | Hit::MainMenu => Some(0),
        Hit::SidebarWorkspace | Hit::SidebarNewTab | Hit::SidebarGroup(_) | Hit::SidebarTab(_) | Hit::SidebarTabClose(_) => Some(1),
        Hit::RailBackground => Some(2),
        _ => None,
    }
}

fn sample(kind: usize, n: usize) -> Hit {
    let all = [
        Hit::Back, Hit::Forward, Hit::Reload, Hit::Omnibox, Hit::SiteInfo, Hit::Split, Hit::MainMenu,
        Hit::SidebarWorkspace, Hit::SidebarNewTab, Hit::SidebarGroup(n), Hit::SidebarTab(n), Hit::SidebarTabClose(n),
        Hit::RailBackground, Hit::Tab(n), Hit::TabClose(n), Hit::GroupBall(n),
        Hit::None, Hit::NewTab, Hit::TabMenu, Hit::SidebarResize, Hit::SplitDivider, Hit::Viewport,
        Hit::CaptionArea, Hit::CaptionMinimize, Hit::CaptionMaximize, Hit::CaptionClose,
    ];
    all[kind % all.len()]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]
    /// f6d8fd8d2 Never show the native chrome while the HTML chrome starts: a native control whose
    /// HTML view is still loading is not drawn, so it must not answer clicks or hovers either. Its hit
    /// becomes nothing (a tab of the horizontal row becomes caption/drag space); a hit whose view is
    /// live, and every hit that is not drawn by a waiting view (caption buttons, viewport, dividers,
    /// new-tab...), is returned unchanged.
    #[test]
    fn b_native_hits_are_inert_while_their_html_view_waits(
        kind in 0usize..26,
        n in 0usize..20,
        waiting in prop::array::uniform3(any::<bool>()),
    ) {
        let found = sample(kind, n);
        let result = inert_while_waiting(found, waiting);
        match (found, view_of(found)) {
            (Hit::Tab(_) | Hit::TabClose(_) | Hit::GroupBall(_), _) => {
                prop_assert_eq!(result, if waiting[1] { Hit::CaptionArea } else { found });
            }
            (_, Some(view)) => {
                prop_assert_eq!(result, if waiting[view] { Hit::None } else { found });
            }
            (_, None) => prop_assert_eq!(result, found),
        }
        // Nothing waiting: nothing changes, ever.
        prop_assert_eq!(inert_while_waiting(found, [false; 3]), found);
    }
}
