use proptest::prelude::*;
use std::{collections::HashMap, fs, path::PathBuf, sync::atomic::{AtomicU64, Ordering}};
use crate::bookmarks::BookmarkStore;
#[cfg(windows)]
use crate::chrome_host::start_page::Action;
#[cfg(windows)]
use crate::start_page::service::{apply, Paths};

static N: AtomicU64 = AtomicU64::new(0);
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bowser-prop-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn sample_text(titles: &[String]) -> String {
    let mut s = BookmarkStore::new();
    let folder = s.add_folder(None, "Read").unwrap();
    for (i, t) in titles.iter().enumerate() {
        let parent = if i % 2 == 0 { Some(folder) } else { None };
        s.add_bookmark(parent, t, &format!("https://site{i}.example/")).unwrap();
    }
    s.serialize()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    /// 710c9dc81 (H3-1/OB-6): a line that does not parse (blank, short, bad id, garbage) is skipped;
    /// every good row is kept and the tree never loads empty because of one bad line.
    #[test]
    fn b_bookmark_parse_skips_a_bad_line_keeps_the_rest(
        titles in proptest::collection::vec("[A-Za-z0-9]{1,10}", 1..6),
        bad in "[a-z ]{0,20}",
        at in 0usize..16,
    ) {
        let good = sample_text(&titles);
        let base = BookmarkStore::parse(&good).unwrap();
        let mut lines: Vec<&str> = good.lines().collect();
        let at = 1 + at % lines.len(); // never before the header
        lines.insert(at, &bad);
        let text = format!("{}\n", lines.join("\n"));
        let loaded = BookmarkStore::parse(&text).unwrap();
        prop_assert_eq!(loaded, base);
    }

    /// 710c9dc81 (OB-7): after load, no folder is its own ancestor, nothing is dropped, and search and
    /// delete end. (parents[i] % (n+1) is the parent of folder i+1; 0 means top level.)
    #[test]
    fn b_bookmark_folder_cycles_are_lifted_on_load(parents in proptest::collection::vec(0usize..9, 1..9)) {
        let n = parents.len();
        let mut text = String::from("bowser-bookmarks-v2\n");
        for (i, p) in parents.iter().enumerate() {
            let id = i + 1;
            let p = p % (n + 1);
            let parent = if p == 0 { "-".to_owned() } else { p.to_string() };
            text.push_str(&format!("{id}\t{parent}\tF\tF{id}\t\t\t0\n"));
        }
        let store = BookmarkStore::parse(&text).unwrap();
        prop_assert_eq!(store.items().len(), n, "nothing is dropped");
        let parent_of: HashMap<u64, Option<u64>> = store.items().iter().map(|i| (i.id, i.parent)).collect();
        for item in store.items() {
            let mut at = item.parent;
            let mut steps = 0;
            while let Some(p) = at {
                prop_assert!(steps <= n, "the walk up from {} must end", item.id);
                at = parent_of[&p];
                steps += 1;
            }
        }
        // Both must end (they hung or never ended on a cycle before the fix).
        let _ = store.search("F1");
        let mut store = store;
        let first = store.items()[0].id;
        store.delete(first);
    }

    /// 710c9dc81 (H3-1/OB-6): a bookmarks file that cannot be read is an error from load, never an
    /// empty store, and load does not touch the file.
    #[test]
    fn b_unreadable_bookmarks_never_load_as_empty(
        junk in proptest::collection::vec(any::<u8>(), 0..64),
        case in 0u8..3,
    ) {
        let dir = scratch("bm-load");
        let file = dir.join("bookmarks-v2.txt");
        let mut bytes = match case {
            0 => b"not-a-bookmarks-header\n".to_vec(),
            1 => b"bowser-bookmarks-v2\n\xff\xfe".to_vec(),
            _ => vec![b'a'; 1024 * 1024 + 1],
        };
        bytes.extend_from_slice(&junk);
        fs::write(&file, &bytes).unwrap();
        prop_assert!(BookmarkStore::load(&dir).is_err());
        prop_assert_eq!(fs::read(&file).unwrap(), bytes);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 710c9dc81 (H3-1/OB-6): the start page refuses an edit when the bookmarks cannot be read and
    /// leaves the file as it was (it used to save an empty store over it).
    #[cfg(windows)]
    #[test]
    fn b_start_page_edit_refused_when_bookmarks_unreadable(
        junk in "[a-z ]{1,30}",
        title in "[A-Za-z]{1,8}",
    ) {
        let dir = scratch("bm-start");
        let file = dir.join("bookmarks-v2.txt");
        let content = format!("not-a-header\n{junk}\n");
        fs::write(&file, &content).unwrap();
        let paths = Paths::in_dir(&dir);
        let mut requested = None;
        let result = apply(&paths, &mut requested, Action::AddGroup(title));
        prop_assert!(result.is_err());
        prop_assert_eq!(fs::read_to_string(&file).unwrap(), content);
        let _ = fs::remove_dir_all(&dir);
    }
}
