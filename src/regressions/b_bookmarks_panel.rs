use proptest::prelude::*;
use std::collections::HashSet;
use crate::bookmarks::BookmarkStore;
// Already pub(crate): chrome_host::panels::bookmarks::{View, snapshot_view}
use crate::chrome_host::panels::bookmarks::{snapshot_view, View};

/// The page drops any message over 256 KiB; leave room for the envelope.
const LIMIT: usize = 256 * 1024 - 8 * 1024;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]
    /// b48c6ceba Rework bookmarks (budgeted snapshot): however large the tree (up to the store's
    /// 5000-item cap) and however long titles and addresses are, the bookmarks panel's snapshot,
    /// browsing or searching, stays under the page's message limit, still carries every folder, and
    /// reports the true search total. Before, a big imported tree exceeded 256 KiB, the page dropped
    /// the message and the panel was empty.
    #[test]
    fn b_a_bookmarks_snapshot_always_fits_one_message(
        links in 50usize..1500,
        title_len in 1usize..300,
        url_len in 1usize..300,
        folders in 1usize..6,
        open_folders in any::<bool>(),
    ) {
        let mut store = BookmarkStore::new();
        let mut folder_ids = Vec::new();
        for f in 0..folders {
            folder_ids.push(store.add_folder(None, &format!("Folder {f}")).unwrap());
        }
        let pad_title = "t".repeat(title_len);
        let pad_url = "u".repeat(url_len);
        for n in 0..links {
            let parent = if n % (folders + 1) == 0 { None } else { Some(folder_ids[n % folders]) };
            store.add_bookmark(parent, &format!("Site {n} {pad_title}"), &format!("https://site{n}.example/{pad_url}")).unwrap();
        }
        let expanded: HashSet<u64> = if open_folders { folder_ids.iter().copied().collect() } else { HashSet::new() };
        let view = View { expanded: Some(&expanded), ..View::default() };
        let json = snapshot_view(&store, &view, |_| Some(vec![0; 10]));
        prop_assert!(json.len() < LIMIT, "{} bytes", json.len());
        for f in 0..folders {
            let wanted = format!("\"title\":\"Folder {f}\"");
            prop_assert!(json.contains(&wanted), "folder {f} missing");
        }
        let found = snapshot_view(&store, &View { query: "site", ..View::default() }, |_| None);
        prop_assert!(found.len() < LIMIT, "{} bytes", found.len());
        let total = format!("\"total\":{links}");
        prop_assert!(found.contains(&total));
    }
}
