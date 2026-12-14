//! CPU benchmarks of Bowser's own Rust work on paths the user waits on. No window, no WebView2.
//!
//! Every input is built from a fixed seed, and every operation is a production entry point, so
//! this file runs unchanged on older code for a baseline. Run it in an optimised build:
//!
//! ```text
//! CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
//!   cargo test --release --locked --lib perf_bench -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Each operation prints one `PERF` line: the median, the fastest and the quartiles of its
//! samples, in nanoseconds per unit of work. `PERF_FILTER=<text>` runs only the operations whose
//! name contains the text. See docs/overhaul-2026-11-30/performance.md.

use std::{
    hint::black_box,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use url::Url;

use crate::{
    address_settings::AddressSettings,
    address_suggest::{self, MarkSource, TypedHistory},
    blocker::{self, BlockerState},
    bookmarks::BookmarkStore,
    chrome::layout,
    chrome_host::{self, protocol},
    omnibox::{self, History, SuggestSource},
    productivity,
    search_engines::EngineStore,
    session::Session,
    settings::{self, Settings},
    tab_groups::{self, DomainKey, GroupPreferences, TabGroupInput},
    tabs::TabId,
    theme,
};

// This adapter lets the same harness call the original browser's owned-vector API.
#[allow(dead_code)]
trait BaselinePatterns {
    fn patterns_for_tab(&self, host: &str, private: bool) -> Vec<String>;
}

impl BaselinePatterns for BlockerState {
    fn patterns_for_tab(&self, host: &str, private: bool) -> Vec<String> {
        if private { self.blocked_url_patterns_private(host) } else { self.blocked_url_patterns(host) }
    }
}

const SAMPLES: usize = 15;
const SAMPLE_TARGET: Duration = Duration::from_millis(20);

/// SplitMix64: small, fast and the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

const WORDS: [&str; 48] = [
    "news", "shop", "mail", "docs", "cloud", "video", "music", "maps", "photo", "travel", "bank", "games", "sport",
    "weather", "recipe", "forum", "wiki", "code", "learn", "health", "garden", "auto", "books", "film", "art",
    "science", "space", "history", "market", "design", "review", "guide", "daily", "world", "local", "tech",
    "rust", "python", "linux", "windows", "browser", "search", "story", "street", "river", "paper", "light", "green",
];
const TLDS: [&str; 7] = ["com", "org", "net", "co.uk", "io", "dev", "de"];
const ACCENTED: [&str; 6] = ["Café", "Über", "Mañana", "Zürich", "日本語", "Привет"];

fn host(rng: &mut Rng) -> String {
    format!("{}{}.{}", rng.pick(&WORDS), rng.below(400), rng.pick(&TLDS))
}

fn title(rng: &mut Rng) -> String {
    let mut words: Vec<String> = (0..3 + rng.below(5))
        .map(|_| {
            let word = rng.pick(&WORDS);
            format!("{}{}", word[..1].to_uppercase(), &word[1..])
        })
        .collect();
    if rng.below(20) == 0 {
        words.push(rng.pick(&ACCENTED).to_owned());
    }
    words.join(" ")
}

/// A page address that no other call returns (`n` makes it unique).
fn page_url(rng: &mut Rng, n: usize) -> String {
    let www = if rng.below(3) == 0 { "www." } else { "" };
    format!("https://{www}{}/{}/{}-{n}?id={}", host(rng), rng.pick(&WORDS), rng.pick(&WORDS), rng.below(100_000))
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bowser-perf-bench-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn wanted(name: &str) -> bool {
    std::env::var("PERF_FILTER").map_or(true, |filter| name.contains(&filter))
}

fn report(name: &str, mut per_unit: Vec<f64>, iterations: u64) {
    per_unit.sort_by(f64::total_cmp);
    let at = |fraction: f64| per_unit[((per_unit.len() - 1) as f64 * fraction).round() as usize];
    println!(
        "PERF\t{name}\tmedian_ns={:.1}\tmin_ns={:.1}\tp25_ns={:.1}\tp75_ns={:.1}\tsamples={}\titerations={iterations}",
        at(0.5),
        per_unit[0],
        at(0.25),
        at(0.75),
        per_unit.len(),
    );
}

/// Times `op`, which does `units` units of work each call. The call count per sample is chosen so
/// a sample lasts about [`SAMPLE_TARGET`]; the result is nanoseconds per unit.
fn bench(name: &str, units: u64, mut op: impl FnMut()) {
    if !wanted(name) {
        return;
    }
    op();
    let started = Instant::now();
    op();
    let once = started.elapsed().max(Duration::from_nanos(1));
    let iterations = (SAMPLE_TARGET.as_nanos() / once.as_nanos()).clamp(1, 1_000_000) as u64;
    let samples = (0..SAMPLES)
        .map(|_| {
            let started = Instant::now();
            for _ in 0..iterations {
                op();
            }
            started.elapsed().as_nanos() as f64 / (iterations * units) as f64
        })
        .collect();
    report(name, samples, iterations);
}

/// Times `op` on a new input from `setup` each call (work that only happens once per input, such
/// as a first read). Only `op` is timed. One call is one sample.
fn bench_fresh<S>(name: &str, units: u64, mut setup: impl FnMut(usize) -> S, mut op: impl FnMut(&S)) {
    if !wanted(name) {
        return;
    }
    let samples = (0..SAMPLES + 1)
        .map(|index| {
            let input = setup(index);
            let started = Instant::now();
            op(&input);
            started.elapsed().as_nanos() as f64 / units as f64
        })
        .skip(1)
        .collect();
    report(name, samples, 1);
}

// ----- the blocker -----

const PAGE_HOSTS: [&str; 6] = ["www.example.com", "news.site.co.uk", "shop.example.org", "www.youtube.com", "blog.example.net", "app.example.io"];

/// A list a user could add: many host rules, some path rules, a full set of substring rules and
/// element-hiding rules.
fn large_user_list() -> String {
    let mut rng = Rng(11);
    let mut text = String::new();
    for n in 0..50_000 {
        text.push_str(&format!("||ads{n}.{}{}.com^\n", rng.pick(&WORDS), rng.below(900)));
    }
    for n in 0..2_000 {
        text.push_str(&format!("||{}/{}/unit{n}/\n", host(&mut rng), rng.pick(&WORDS)));
    }
    for n in 0..200 {
        match n % 5 {
            0 => text.push_str(&format!("/{}-banner-{n}.\n", rng.pick(&WORDS))),
            1 => text.push_str(&format!("/{}/ads{n}/\n", rng.pick(&WORDS))),
            2 => text.push_str(&format!("-{}-sponsor{n}-\n", rng.pick(&WORDS))),
            3 => text.push_str(&format!("/{}/*/track{n}^\n", rng.pick(&WORDS))),
            _ => text.push_str(&format!("&ad_{}{n}=\n", rng.pick(&WORDS))),
        }
    }
    for n in 0..1_500 {
        if n % 3 == 0 {
            text.push_str(&format!("##.sponsored-box-{n}\n"));
        } else {
            text.push_str(&format!("{}##.ad-slot-{n}\n", host(&mut rng)));
        }
    }
    text
}

/// The requests of a page load: mostly third-party assets that no rule matches, some first-party,
/// some to listed hosts, some long tracking addresses, a few that a substring rule matches.
fn request_mix() -> Vec<(String, &'static str)> {
    let mut rng = Rng(7);
    let listed: Vec<&str> = blocker::BUILTIN_LIST
        .lines()
        .filter_map(|line| line.strip_prefix("||")?.strip_suffix('^'))
        .filter(|rule| !rule.contains(['/', '*', '$']))
        .step_by(37)
        .collect();
    let mut requests = Vec::new();
    for n in 0..240 {
        let page = PAGE_HOSTS[n % PAGE_HOSTS.len()];
        let url = match n % 12 {
            0 | 1 => format!("https://{page}/static/{}/app.{n}.js", rng.pick(&WORDS)),
            2 => format!("https://{}/collect?v=1&id={n}", listed[n % listed.len()]),
            3 => format!("https://cdn.{}/lib/pagead/ads?client=ca-{n}", host(&mut rng)),
            4 | 5 => {
                let mut url = format!("https://metrics.{}/v2/event?session={n}", host(&mut rng));
                while url.len() < 700 + rng.below(900) {
                    url.push_str(&format!("&{}={}", rng.pick(&WORDS), rng.next()));
                }
                url
            }
            6 => format!("https://FONTS.{}/css2?family={}", host(&mut rng), rng.pick(&WORDS)),
            _ => format!("https://img{}.{}/{}/{}/{n}.webp", rng.below(9), host(&mut rng), rng.pick(&WORDS), rng.pick(&WORDS)),
        };
        requests.push((url, page));
    }
    requests
}

fn noop_wake() {}

/// The blocker of a profile whose blocker folder is `dir`, built the way a launch builds it: the
/// built-in lists at once, the lists in the folder on a worker.
fn blocker_state(dir: &Path) -> BlockerState {
    let mut state = BlockerState::load_deferred(dir, &[], noop_wake);
    while state.building() {
        if !state.take_built() {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    state
}

fn blocker_benches() {
    let requests = request_mix();
    let dir = temp_dir("blocker");
    let large_dir = temp_dir("blocker-large");
    std::fs::write(large_dir.join(blocker::USER_LIST_NAME), large_user_list()).expect("filters.txt");
    let builtin = blocker_state(&dir);
    let large = blocker_state(&large_dir);

    for (name, state) in [("blocker_request_builtin", &builtin), ("blocker_request_large_list", &large)] {
        let blocked = requests.iter().filter(|(url, page)| state.should_block(url, page)).count();
        println!("INFO\t{name}\trequests={}\tblocked={blocked}", requests.len());
        bench(name, requests.len() as u64, || {
            for (url, page) in &requests {
                black_box(state.block_hit(black_box(url), page));
            }
        });
    }
    // A tab that moves to another site gets its list of patterns again. Most sites have no rule
    // of their own; YouTube has, so its list leaves some patterns out.
    for (name, state, pages) in [
        ("blocker_page_patterns_builtin", &builtin, &PAGE_HOSTS[..3]),
        ("blocker_page_patterns_large_list", &large, &PAGE_HOSTS[..3]),
        ("blocker_page_patterns_own_rules_builtin", &builtin, &PAGE_HOSTS[3..4]),
        ("blocker_page_patterns_own_rules_large_list", &large, &PAGE_HOSTS[3..4]),
    ] {
        println!("INFO\t{name}\tpatterns={}", state.patterns_for_tab(pages[0], false).len());
        bench(name, pages.len() as u64, || {
            for page in pages {
                black_box(state.patterns_for_tab(black_box(page), false));
            }
        });
    }
    for (name, state) in [("blocker_page_css_builtin", &builtin), ("blocker_page_css_large_list", &large)] {
        bench(name, PAGE_HOSTS.len() as u64, || {
            for page in PAGE_HOSTS {
                black_box(state.cosmetic_css_for_host(black_box(page)));
            }
        });
    }

    // Launch: the built-in lists are parsed on the UI thread, then the first tab's tables are built.
    bench("startup_blocker_build", 1, || {
        black_box(BlockerState::load_deferred(&dir, &[], noop_wake));
    });
    bench_fresh(
        "startup_blocker_first_tab",
        1,
        |_| BlockerState::load_deferred(&dir, &[], noop_wake),
        |state| {
            state.warm_for_first_tab();
            black_box(state.request_filters());
        },
    );
    // The two parts of that: the request filters, and the pattern table with one page's list.
    bench_fresh("startup_blocker_request_filters", 1, |_| BlockerState::load_deferred(&dir, &[], noop_wake), |state| {
        black_box(state.request_filters());
    });
    bench_fresh("startup_blocker_pattern_table", 1, |_| BlockerState::load_deferred(&dir, &[], noop_wake), |state| {
        black_box(state.patterns_for_tab("www.example.com", false));
    });
    bench_fresh(
        "blocker_first_tab_large_list",
        1,
        |_| blocker_state(&large_dir),
        |state| {
            state.warm_for_first_tab();
            black_box(state.request_filters());
        },
    );
    // The worker's part of a launch with an added list: read and parse every list.
    let registry = blocker::sources::Registry::load(&large_dir);
    bench("blocker_build_large_list", 1, || {
        black_box(blocker::sources::build(&large_dir, &registry));
    });
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(large_dir);
}

// ----- history -----

const HISTORY_ENTRIES: usize = 5_000;

fn history_entries() -> Vec<(u64, String, String)> {
    let mut rng = Rng(3);
    let mut time = 1_760_000_000u64;
    (0..HISTORY_ENTRIES)
        .map(|n| {
            // One visit in ten shares its second with the one before (a redirect).
            if rng.below(10) != 0 {
                time += 1 + rng.below(600) as u64;
            }
            (time, page_url(&mut rng, n), title(&mut rng))
        })
        .collect()
}

fn history_text(entries: &[(u64, String, String)]) -> String {
    entries.iter().map(|(time, url, title)| format!("{time}\t{url}\t{title}\n")).collect()
}

fn write_history_file(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).expect("history file");
    path
}

fn history_benches() {
    let dir = temp_dir("history");
    let entries = history_entries();
    let text = history_text(&entries);
    let path = write_history_file(&dir, "history.txt", &text);
    assert_eq!(productivity::read_history(&path).len(), HISTORY_ENTRIES);

    // The History panel and page search again on every keystroke; the file is already parsed.
    for (name, query) in [
        ("history_search_empty_query", ""),
        ("history_search_common_word", "rust"),
        ("history_search_rare_text", "garden77.co.uk/space"),
        ("history_search_no_match", "zzzzqq"),
        ("history_search_accented", "zürich"),
    ] {
        println!("INFO\t{name}\tmatches={}", productivity::search_history(&path, query, 500).len());
        bench(name, 1, || {
            black_box(productivity::search_history(&path, black_box(query), 500));
        });
    }
    // The command palette reads the whole list when it opens.
    bench("history_read_cached", 1, || {
        black_box(productivity::read_history(&path));
    });
    // The first read of a file parses it. 32 copies: the parse cache holds 16, so each read is new.
    let copies: Vec<PathBuf> = (0..32).map(|n| write_history_file(&dir, &format!("history-{n}.txt"), &text)).collect();
    bench_fresh("history_first_read_parse", 1, |index| copies[index % copies.len()].clone(), |path| {
        black_box(productivity::read_history(path));
    });
    // At launch (and after a deletion) the address bar's ranked list is rebuilt from every visit.
    bench("history_build_suggestion_list", 1, || {
        let mut history = History::default();
        for (_, url, title) in &entries {
            history.record(url, title);
        }
        black_box(history);
    });
    #[cfg(windows)]
    {
        let shown: Vec<(u64, String, String)> = entries.iter().rev().take(500).cloned().collect();
        bench("history_panel_snapshot_500", 1, || {
            black_box(chrome_host::panels::history::snapshot_with(black_box(&shown), "", 1_763_000_000, 0, |_| None));
        });
    }
    let _ = std::fs::remove_dir_all(dir);
}

// ----- the address field -----

fn address_benches() {
    let mut rng = Rng(5);
    let mut history = History::default();
    for n in 0..omnibox::HISTORY_LIMIT {
        let url = page_url(&mut rng, n);
        history.record(&url, &title(&mut rng));
        if n % 4 == 0 {
            history.record(&url, "");
        }
    }
    history.record("https://github.com/rust-lang/rust", "rust-lang/rust: Empowering everyone");
    history.record("https://docs.rs/regex/latest/regex/", "regex - Rust");
    let marks: Vec<(String, String, String)> = (0..2_000)
        .map(|n| (page_url(&mut rng, n), title(&mut rng), if n % 50 == 0 { format!("nick{n}") } else { String::new() }))
        .collect();
    let tabs: Vec<(String, String)> = (0..60).map(|n| (page_url(&mut rng, n), title(&mut rng))).collect();
    let mut typed_history = TypedHistory::default();
    for n in 0..address_suggest::TYPED_LIMIT {
        typed_history.record(&format!("{} {} {n}", rng.pick(&WORDS), rng.pick(&WORDS)), n % 2 == 0);
    }
    let mark_sources: Vec<MarkSource<'_>> = marks.iter().map(|(url, title, nickname)| MarkSource { url, title, nickname }).collect();
    let tab_sources: Vec<SuggestSource<'_>> = tabs.iter().map(|(url, title)| SuggestSource { url, title }).collect();
    let engines = EngineStore::default();
    let settings = AddressSettings::default();
    // Each prefix of each line is one keystroke.
    let typed: Vec<&str> = ["github.com/ru", "news", "how to cook rice", "docs.rs/reg", "shop12", "weather tomorrow"]
        .iter()
        .flat_map(|line| (1..=line.len()).map(move |end| &line[..end]))
        .collect();
    let keystroke = |typed: &str| {
        let completion = omnibox::inline_completion(&history, typed, true);
        let typed_url = Url::parse(typed).ok();
        let ctx = address_suggest::Context {
            typed,
            completion: completion.as_ref(),
            typed_url: typed_url.as_ref(),
            history: &history,
            bookmarks: &mark_sources,
            tabs: &tab_sources,
            typed_history: &typed_history,
            engines: &engines,
            settings: &settings,
            engine_suggestions: &[],
            private: false,
        };
        address_suggest::compose(&ctx)
    };
    println!("INFO\taddress_keystroke\tkeystrokes={}\trows={}", typed.len(), typed.iter().map(|text| keystroke(text).len()).sum::<usize>());
    bench("address_keystroke", typed.len() as u64, || {
        for text in &typed {
            black_box(keystroke(black_box(text)));
        }
    });

    let items: Vec<protocol::SuggestItem> = keystroke("news")
        .into_iter()
        .map(|row| protocol::SuggestItem { kind: row.kind.wire().to_owned(), text: row.text, title: row.title, url: row.url, png: None, badge: false })
        .collect();
    bench("protocol_suggest_json", 1, || {
        black_box(protocol::suggest_json(0, 7, 640, 0, "news", black_box(&items)));
    });
}

// ----- bookmarks -----

fn bookmark_benches() {
    let mut rng = Rng(9);
    let mut store = BookmarkStore::new();
    let mut folders: Vec<Option<u64>> = vec![None];
    for n in 0..150 {
        let parent = folders[rng.below(folders.len().min(40))];
        folders.push(Some(store.add_folder(parent, &format!("{} folder {n}", rng.pick(&WORDS))).expect("folder")));
    }
    for n in 0..3_000 {
        let parent = folders[rng.below(folders.len())];
        store.add_bookmark(parent, &title(&mut rng), &page_url(&mut rng, n)).expect("bookmark");
    }
    let text = store.serialize();
    bench("bookmarks_parse_file", 1, || {
        black_box(BookmarkStore::parse(black_box(&text)).expect("parse"));
    });
    // A panel, the bar, the palette and the start page each load the tree for what they show.
    let dir = temp_dir("bookmarks");
    store.save(&dir).expect("save");
    assert_eq!(BookmarkStore::load(&dir).expect("load").items().len(), store.items().len());
    bench("bookmarks_load_unchanged_file", 1, || {
        black_box(BookmarkStore::load(black_box(&dir)).expect("load"));
    });
    let _ = std::fs::remove_dir_all(dir);
    for (name, query) in [("bookmarks_search_common_word", "shop"), ("bookmarks_search_no_match", "zzzzqq")] {
        println!("INFO\t{name}\tmatches={}", store.search(query).len());
        bench(name, 1, || {
            black_box(store.search(black_box(query)));
        });
    }
    bench("bookmarks_flat_links", 1, || {
        black_box(store.flat_links());
    });
}

// ----- the chrome protocol, the tab strip, the session and the settings -----

fn tab_items(count: usize) -> Vec<protocol::TabItem> {
    let mut rng = Rng(13);
    (0..count)
        .map(|n| protocol::TabItem {
            id: n as u32 + 1,
            title: title(&mut rng),
            loading: n % 17 == 0,
            pinned: n < 3,
            muted: n % 29 == 0,
            private: false,
            marker: -1,
            group: if n % 5 < 2 { (n / 5) as u32 + 1 } else { 0 },
            leader: n % 5 == 0,
            group_name: if n % 5 == 0 { host(&mut rng) } else { String::new() },
            group_colour: (n % 8) as i32,
            collapsed: false,
            group_size: 2,
            has_favicon: n % 3 != 0,
            marks: protocol::TabMarks { unread: n % 7 == 0, notify: (n % 11 == 0) as u32 * 3, ..Default::default() },
        })
        .collect()
}

fn view_state() -> protocol::ViewState {
    protocol::ViewState {
        scale: 1.25,
        pillx: 310,
        pillw: 720,
        menux: 1480,
        solid: false,
        dark: true,
        back: true,
        forward: false,
        loading: true,
        split: false,
        bookmarked: true,
        progress: 40,
        show_progress: true,
        security: protocol::Security::None,
        label: "Connection is secure".to_owned(),
        permblocked: false,
        zoom: 110,
        show_zoom: true,
        private: false,
        reader: crate::reader::Pill::Hidden,
        translate: crate::translate::Pill::Hidden,
        font_scale: 100,
        ui_font: "Segoe UI".to_owned(),
        density: Default::default(),
        compact_menus: false,
        look: Default::default(),
        bar: protocol::BarItems { items: Some("back,forward,reload,address,downloads,extensions,menu".to_owned()), ..Default::default() },
        theme: chrome_host::theme_tokens(theme::palette(theme::Appearance::Dark, false)),
    }
}

const PAGE_MESSAGES: [&str; 10] = [
    r#"{"v":1,"t":"edit","seq":41,"text":"github.com/rust-lang/ru"}"#,
    r#"{"v":1,"t":"submit","text":"https://a.example/?q=\"x\"&y=\\z"}"#,
    r#"{"v":1,"t":"tab","a":"close","id":17}"#,
    r#"{"v":1,"t":"hover","k":"tab","id":3,"r":"0,0,200,34"}"#,
    r#"{"v":1,"t":"tip","text":"Back","r":"4,6,28,28"}"#,
    r#"{"v":1,"t":"size","tok":7,"w":240,"h":400,"c":"8,0,140,400,152,280,88,92"}"#,
    r#"{"v":1,"t":"nav","a":"back"}"#,
    r#"{"v":1,"t":"tabmove","id":3,"before":9}"#,
    r#"{"v":1,"t":"suggestPreview","seq":0,"i":0}"#,
    r#"{"v":1,"t":"focus","on":true}"#,
];

fn chrome_benches() {
    let items = tab_items(200);
    bench("protocol_tabs_json_200", 1, || {
        black_box(protocol::tabs_json(57, black_box(&items)));
    });
    let state = view_state();
    bench("protocol_view_state_json", 1, || {
        black_box(black_box(&state).to_json());
        black_box(state.theme_only().to_json());
    });
    for message in PAGE_MESSAGES {
        assert!(protocol::parse_command(message).is_ok(), "{message}");
    }
    bench("protocol_parse_command", PAGE_MESSAGES.len() as u64, || {
        for message in PAGE_MESSAGES {
            let _ = black_box(protocol::parse_command(black_box(message)));
        }
    });

    let mut rng = Rng(17);
    let sites: Vec<DomainKey> = (0..40).filter_map(|n| DomainKey::parse(&format!("{}{n}.com", rng.pick(&WORDS)))).collect();
    let inputs: Vec<TabGroupInput> = (0..200u32)
        .map(|n| TabGroupInput { id: TabId(n + 1), domain: Some(sites[rng.below(sites.len())].clone()), pinned: n < 3, manual: false, group: None })
        .collect();
    let preferences = GroupPreferences::default();
    bench("tabs_group_keys_200", 1, || {
        black_box(tab_groups::group_keys(black_box(&inputs), &preferences));
    });
    bench("layout_compute_200_tabs", 1, || {
        let computed = layout::compute_in_frame(1920, 1080, 96, black_box(200), 57, false);
        black_box(layout::hit_test(&computed, 900, 20));
        black_box(computed);
    });

    let pages: Vec<(Url, String)> = (0..200).map(|n| (Url::parse(&page_url(&mut rng, n)).expect("url"), title(&mut rng))).collect();
    let session = Session::from_tabs(pages.iter().enumerate().map(|(n, (url, title))| (Some(url), title.as_str(), n < 3)), 57).expect("session");
    let text = session.serialize();
    bench("session_serialize_200_tabs", 1, || {
        black_box(black_box(&session).serialize());
    });
    bench("session_parse_200_tabs", 1, || {
        black_box(Session::parse(black_box(&text)));
    });

    let settings_text = settings::render_updated("", &Settings::default());
    bench("startup_settings_parse", 1, || {
        black_box(Settings::parse(black_box(&settings_text)));
    });
}

#[test]
#[ignore = "a benchmark: run it alone in a release build (see the module notes)"]
fn perf_bench() {
    blocker_benches();
    history_benches();
    address_benches();
    bookmark_benches();
    chrome_benches();
}
