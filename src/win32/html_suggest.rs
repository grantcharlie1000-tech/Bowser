//! Omnibox suggestion rows for the HTML toolbar: pure row building plus a cached bookmark list.
//!
//! The dropdown itself is drawn by the hover layer (`html_hover.rs`, `Kind::Suggest`); this module
//! only decides what the rows are and what picking each one does. Ranking lives in
//! `crate::omnibox::suggest`. Everything runs on the UI thread, once per edit.

use std::{cell::RefCell, collections::HashSet, path::PathBuf, rc::Rc, time::SystemTime};

use crate::bookmarks::{BookmarkKind, BookmarkStore};
pub(crate) use crate::chrome_host::suggest::*;

struct MarkCache {
    root: PathBuf,
    stamps: [Option<(SystemTime, u64)>; 2],
    marks: Rc<Vec<Mark>>,
}

thread_local! {
    static MARKS: RefCell<Option<MarkCache>> = const { RefCell::new(None) };
}

/// Every bookmarked page with its nickname, re-read only when the bookmark file or the nickname file
/// changed (two `stat`s per call). Empty in a guest profile.
pub(crate) fn marks() -> Rc<Vec<Mark>> {
    let Ok(profile) = crate::profile::active() else { return Rc::default() };
    if !crate::productivity::profile_allows_productivity(&profile) {
        return Rc::default();
    }
    let root = profile.root().to_path_buf();
    let stamps = [stamp_of(&root.join("bookmarks-v2.txt")), stamp_of(&root.join(crate::bookmark_extras::FILE_NAME))];
    if let Some(hit) = MARKS.with(|cell| cell.borrow().as_ref().filter(|cache| cache.root == root && cache.stamps == stamps).map(|cache| cache.marks.clone())) {
        return hit;
    }
    let store = BookmarkStore::load(&root).unwrap_or_default();
    let extras = crate::bookmark_extras::Extras::load(&root);
    let marks: Rc<Vec<Mark>> = Rc::new(
        store
            .items()
            .iter()
            .filter_map(|item| match &item.kind {
                BookmarkKind::Link { url, .. } => Some((url.clone(), item.title.clone(), extras.nickname(item.id).to_owned())),
                BookmarkKind::Folder => None,
            })
            .collect(),
    );
    MARKS.with(|cell| *cell.borrow_mut() = Some(MarkCache { root, stamps, marks: marks.clone() }));
    marks
}

// ----- bookmarks -----

struct BookmarkCache {
    path: PathBuf,
    stamp: Option<(SystemTime, u64)>,
    links: Rc<Vec<(String, String)>>,
    /// Every bookmarked address, for `is_bookmarked`.
    urls: Rc<HashSet<String>>,
}

thread_local! {
    static BOOKMARKS: RefCell<Option<BookmarkCache>> = const { RefCell::new(None) };
}

fn stamp_of(path: &std::path::Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Every bookmarked page in `store` as (address, title). Pure.
fn links_of(store: &BookmarkStore) -> Vec<(String, String)> {
    store
        .items()
        .iter()
        .filter_map(|item| match &item.kind {
            BookmarkKind::Link { url, .. } => Some((url.clone(), item.title.clone())),
            BookmarkKind::Folder => None,
        })
        .collect()
}

/// The addresses of `links`, one lookup each. Pure.
fn url_set(links: &[(String, String)]) -> HashSet<String> {
    links.iter().map(|(url, _)| url.clone()).collect()
}

/// Re-reads the bookmark file if it changed since the cache was filled, and reports whether the set
/// of bookmarked addresses changed. Called where bookmarks may have been edited (`WM_RAIL_CHANGED`,
/// which every bookmark editor in the window posts), not per paint. Nothing is read while nothing
/// is cached: the first lookup reads the file then.
pub(crate) fn refresh_bookmarks() -> bool {
    let Some(before) = BOOKMARKS.with(|cell| cell.borrow().as_ref().map(|cache| cache.urls.clone())) else {
        return false;
    };
    match refreshed() {
        Some((_, after)) => !Rc::ptr_eq(&before, &after) && before != after,
        None => !before.is_empty(),
    }
}

type BookmarkSnapshot = (Rc<Vec<(String, String)>>, Rc<HashSet<String>>);

/// The cached links and address set, re-read only when the file's time or size changed. `None` in
/// a guest profile or without a profile.
fn refreshed() -> Option<BookmarkSnapshot> {
    let profile = crate::profile::active().ok()?;
    if !crate::productivity::profile_allows_productivity(&profile) {
        return None;
    }
    let path = profile.root().join("bookmarks-v2.txt");
    let stamp = stamp_of(&path);
    Some(BOOKMARKS.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(hit) = cache.as_ref().filter(|c| c.path == path && c.stamp == stamp && stamp.is_some()) {
            return (hit.links.clone(), hit.urls.clone());
        }
        let links = BookmarkStore::load(profile.root()).map(|store| links_of(&store)).unwrap_or_default();
        let urls = Rc::new(url_set(&links));
        let links = Rc::new(links);
        *cache = Some(BookmarkCache { stamp: stamp_of(&path), path, links: links.clone(), urls: urls.clone() });
        (links, urls)
    }))
}

/// Whether `url` is bookmarked: one lookup in the in-memory set. The file is read only the first
/// time; after that the set follows `refresh_bookmarks` and `bookmarks`, so a paint or a sync never
/// touches the disk.
pub(crate) fn is_bookmarked(url: &str) -> bool {
    let cached = BOOKMARKS.with(|cell| cell.borrow().as_ref().map(|cache| cache.urls.clone()));
    match cached {
        Some(urls) => urls.contains(url),
        None => refreshed().is_some_and(|(_, urls)| urls.contains(url)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`rows_for`] under the default options and engines.
    #[test]
    fn bookmark_lookups_use_one_set_of_link_addresses() {
        let mut store = BookmarkStore::new();
        let folder = store.add_folder(None, "Reading").unwrap();
        store.add_bookmark(Some(folder), "Rust", "https://www.rust-lang.org/").unwrap();
        store.add_bookmark(None, "Example", "https://example.com/a").unwrap();
        let links = links_of(&store);
        assert_eq!(links.len(), 2, "folders are not links");
        let urls = url_set(&links);
        assert!(urls.contains("https://www.rust-lang.org/"));
        assert!(urls.contains("https://example.com/a"));
        assert!(!urls.contains("https://example.com/"), "a lookup is exact, as the old scan was");
    }
}
