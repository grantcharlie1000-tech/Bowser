use proptest::prelude::*;
use crate::settings::{mark_agreed, merge_changed, Settings, MAX_SLEEP_AFTER_SECS, MIN_SLEEP_AFTER_SECS};

fn settings(secs: u64, enabled: bool) -> Settings {
    Settings::parse(&format!("sleep_after_secs={secs}\nsleep_enabled={enabled}\n"))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    /// 710c9dc81 (H3-2): after the settings page wrote file F1 and memory M agrees with F1 on a key,
    /// that key counts as synced, so a later save from memory does not push M's value over a newer
    /// value another window wrote (F2). Keys where M and F1 differ keep their old synced state, so a
    /// real app change (M != S) is still written.
    #[test]
    fn b_mark_agreed_stops_memory_reverting_newer_file_values(
        s_secs in MIN_SLEEP_AFTER_SECS..=MAX_SLEEP_AFTER_SECS,
        m_secs in MIN_SLEEP_AFTER_SECS..=MAX_SLEEP_AFTER_SECS,
        f2_secs in MIN_SLEEP_AFTER_SECS..=MAX_SLEEP_AFTER_SECS,
        s_on in any::<bool>(),
        m_on in any::<bool>(),
        f1_on in any::<bool>(),
        f2_on in any::<bool>(),
    ) {
        let synced = settings(s_secs, s_on);
        let memory = settings(m_secs, m_on);
        // The page wrote F1: it agrees with memory on sleep_after_secs; sleep_enabled is f1_on.
        let file1 = settings(m_secs, f1_on);
        let synced2 = mark_agreed(&synced, &memory, &file1);
        prop_assert_eq!(synced2.sleep_after_secs, m_secs);
        let expect_enabled = if m_on == f1_on { f1_on } else { s_on };
        prop_assert_eq!(synced2.sleep_enabled, expect_enabled);
        // Another window then changes the file; a save from memory merges against the new synced state.
        let file2 = settings(f2_secs, f2_on);
        let merged = merge_changed(&synced2, &memory, &file2);
        prop_assert_eq!(merged.sleep_after_secs, f2_secs, "an agreed key follows the newer file value");
        let app_changed_enabled = m_on != expect_enabled;
        prop_assert_eq!(merged.sleep_enabled, if app_changed_enabled { m_on } else { f2_on });
    }
}

#[cfg(windows)]
use crate::{app::keep_file_owned_keys, settings::TrackingLevel};

#[cfg(windows)]
proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    /// 3e8b16245 Settings audit (tracking prevention is live): the in-memory value of
    /// `tracking_prevention` is the truth once the setting is applied to the running profile, so a
    /// later save must not put the (older) file value back. `keep_file_owned_keys` copies only the
    /// keys the settings page writes straight to the file; memory-owned keys (tracking_prevention,
    /// automatic_tab_grouping) survive it for every pair of values, and the file-owned ones come
    /// from the file.
    #[test]
    fn b_memory_owns_the_live_privacy_keys(
        memory_strict in any::<bool>(),
        file_strict in any::<bool>(),
        memory_ads in any::<bool>(),
        file_ads in any::<bool>(),
        memory_group in any::<bool>(),
        file_group in any::<bool>(),
    ) {
        let level = |strict: bool| if strict { TrackingLevel::Strict } else { TrackingLevel::Balanced };
        let mut memory = Settings::default();
        memory.tracking_prevention = level(memory_strict);
        memory.block_youtube_video_ads = memory_ads;
        memory.automatic_tab_grouping = memory_group;
        let mut file = Settings::default();
        file.tracking_prevention = level(file_strict);
        file.block_youtube_video_ads = file_ads;
        file.automatic_tab_grouping = file_group;

        keep_file_owned_keys(&mut memory, &file);
        prop_assert_eq!(memory.tracking_prevention, level(memory_strict), "memory's live value was overwritten by the file");
        prop_assert_eq!(memory.automatic_tab_grouping, memory_group);
        prop_assert_eq!(memory.block_youtube_video_ads, file_ads, "file-owned key must come from the file");
    }
}
