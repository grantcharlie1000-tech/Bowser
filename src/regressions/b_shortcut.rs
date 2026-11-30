use proptest::prelude::*;
use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN;
use crate::commands::{live, resolve_in, ResolveContext, Source};
use crate::shortcuts::{is_toggle, GatedChords};
//        (src/engine/mod.rs `mod webview2;` -> `pub(crate) mod webview2;`)
use crate::engine::webview2::shortcut_forward_on_page;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    /// 38269dd43 run held page toggles once: for any key chord that a page forwards, the first press
    /// always runs; an auto-repeat (WasKeyDown) is still consumed but does not run when the command is
    /// a toggle, and runs again for every other command.
    #[test]
    fn b_held_toggle_chord_runs_once(key in 0u32..256, ctrl in any::<bool>(), shift in any::<bool>(), alt in any::<bool>()) {
        let down = COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN;
        let first = shortcut_forward_on_page(key, down, ctrl, shift, alt, false, GatedChords::default(), || None);
        let held = shortcut_forward_on_page(key, down, ctrl, shift, alt, true, GatedChords::default(), || None);
        prop_assert_eq!(first.is_some(), held.is_some(), "a repeat is consumed exactly when the first press is");
        if let (Some(first), Some(held)) = (first, held) {
            prop_assert!(first.run);
            let context = ResolveContext { gated: GatedChords::default(), source: Source::Page, typing: false, host: None };
            let command = resolve_in(&live(), key, ctrl, shift, alt, &context).expect("forwarded implies a command");
            prop_assert_eq!(held.run, !is_toggle(command));
        }
    }
}
