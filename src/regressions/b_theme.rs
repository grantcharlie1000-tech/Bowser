use proptest::prelude::*;
use crate::theme::{palette_base, themed, with_accent, Appearance, Rgba, UserTheme};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    /// fe5b4317d Keep a picked accent as chosen, as v0.0.18 did: an accent the person picked, with no
    /// other theme option and not from a page, is applied exactly with `with_accent` on Bowser's own
    /// palette (focus ring and progress bar are that colour; nothing else moves), for every colour,
    /// appearance and solid/glass variant. The contrast pass used to wash it out.
    #[test]
    fn b_chosen_accent_alone_is_used_as_chosen(rgb in 0u32..0x100_0000, dark in any::<bool>(), solid in any::<bool>()) {
        let appearance = if dark { Appearance::Dark } else { Appearance::Light };
        let accent = Rgba::hex(rgb, 0xFF);
        let user = UserTheme { accent: Some(accent), ..UserTheme::default() };
        prop_assert!(user.is_chosen_accent_only());
        let (palette, look) = themed(appearance, solid, &user);
        prop_assert_eq!(look, appearance);
        prop_assert_eq!(&palette, &with_accent(palette_base(appearance, solid), Some(accent)));
        prop_assert_eq!(palette.omnibox_focus_border, accent);
        prop_assert_eq!(palette.progress_fill, accent);
    }
}


/// HSL saturation of a colour, 0.0 to 1.0.
fn hsl_saturation(c: Rgba) -> f64 {
    let (r, g, b) = (f64::from(c.r) / 255.0, f64::from(c.g) / 255.0, f64::from(c.b) / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let delta = max - min;
    if delta == 0.0 {
        return 0.0;
    }
    let lightness = (max + min) / 2.0;
    delta / (1.0 - (2.0 * lightness - 1.0).abs())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    /// 0b694009e Settings > Appearance: with no accent chosen, "Limit accent saturation" acts on the
    /// palette's own accent colours (focus ring and progress bar). For every palette and every limit
    /// below 100, neither colour is more saturated than the limit (small slack for 8-bit rounding) or
    /// than it was; at 0 they are grey; nothing else in the palette moves. Before the fix the limit
    /// was a no-op on the default theme.
    #[test]
    fn b_the_saturation_limit_reaches_the_palettes_own_accent(
        cap in 0u8..100,
        dark in any::<bool>(),
        solid in any::<bool>(),
    ) {
        let appearance = if dark { Appearance::Dark } else { Appearance::Light };
        let base = palette_base(appearance, solid);
        let user = UserTheme { own_accent_saturation: Some(cap), ..UserTheme::default() };
        let (limited, look) = themed(appearance, solid, &user);
        prop_assert_eq!(look, appearance);
        let slack = 0.05;
        for (before, after) in [
            (base.omnibox_focus_border, limited.omnibox_focus_border),
            (base.progress_fill, limited.progress_fill),
        ] {
            prop_assert!(hsl_saturation(after) <= f64::from(cap) / 100.0 + slack, "{after:?} over {cap}%");
            prop_assert!(hsl_saturation(after) <= hsl_saturation(before) + 1e-9);
            if cap == 0 {
                prop_assert!(after.r == after.g && after.g == after.b);
            }
        }
        prop_assert_eq!(limited.window, base.window);
        prop_assert_eq!(limited.tab_text_active, base.tab_text_active);
    }
}
