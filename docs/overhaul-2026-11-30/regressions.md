# Historical regression coverage

The original history has 866 non-merge commits through `8bd7362f6`. The table lists the commits referenced by the new tests. A reference means the test exercises part of the behavior described by the change. Some commits include several fixes. The table is a lower bound on the history examined. Full historical coverage and individual pre-fix reruns are outstanding.

Run the Rust suite with `cargo test --locked --lib regressions::`. In `ui`, run `npm ci` and `npm test`. JavaScript failures print the fast-check seed and shrink path. Rust assertion failures include their minimized input.

A historical replay exercised 256 pairs of consecutive microsecond IDs starting at 1,760,000,000,000,000. For each pair the original wire format contained one note (`id`, `title`, `body`) and one task (`id`, `text`, `complete`). The parent of `deeda689d` retained 0 of 256 pairs. The fixed commit retained 256 of 256. The new test exercises the same ID rule with the current wire format.

| Commit | Original subject | Test modules |
| --- | --- | --- |
| `051474f5e` | Tab groups: the new group's editor stays open and takes the keyboard | [regressions-protocol](../../ui/test/regressions-protocol.mjs) |
| `3e8b16245` | Settings audit: Privacy, Browsing and Shortcuts rows all act or rest | [b_settings](../../src/regressions/b_settings.rs) |
| `0b694009e` | Settings > Appearance: every row acts, or rests where it cannot | [b_theme](../../src/regressions/b_theme.rs) |
| `b0fc4bf55` | Settings: On startup opens its pages in front of the restored tabs | [b_startup](../../src/regressions/b_startup.rs) |
| `63cf09f88` | Tab strip: an ordinary mouse wheel scrolls it sideways | [regressions-tabs](../../ui/test/regressions-tabs.mjs) |
| `9de1fe8c3` | Filter worker requests on one tab per profile, judged for their own site | [b_worker_filter](../../src/regressions/b_worker_filter.rs) |
| `d1bcfca50` | Toolbar: allow any number of buttons; the field and tabs make room | [regressions-protocol](../../ui/test/regressions-protocol.mjs) |
| `b48c6ceba` | Rework bookmarks on the Chrome / Edge / Firefox model | [b_bookmarks_panel](../../src/regressions/b_bookmarks_panel.rs) |
| `a4e848d28` | Reduce work that interrupts scrolling and page interactions | [b_history](../../src/regressions/b_history.rs) |
| `f2b95b90e` | Keep default-browser setup available when registration is stale | [b_default_browser](../../src/regressions/b_default_browser.rs) |
| `f6d8fd8d2` | Never show the native chrome while the HTML chrome starts | [b_chrome_hits](../../src/regressions/b_chrome_hits.rs) |
| `46a8e4ea7` | Settings: Vertical presets show the floating vertical tabs | [regressions-pages](../../ui/test/regressions-pages.mjs) |
| `f4e226c44` | Downloads: let the user review files SmartScreen holds at 100% | [b_downloads](../../src/regressions/b_downloads.rs) |
| `b835aecde` | Keep the HTML chrome from getting stuck on the native fallback on slow machines | [regressions-pages](../../ui/test/regressions-pages.mjs) |
| `92c5e0bd3` | Offer an extension's Options only when its manifest declares that page | [regressions-pages](../../ui/test/regressions-pages.mjs) |
| `2c6ce68d6` | Give tab reordering a keyboard chord that reaches the tab views | [regressions-tabs](../../ui/test/regressions-tabs.mjs) |
| `3f20b2c85` | Keep the tab strip and sidebar where the user scrolled them | [regressions-tabs](../../ui/test/regressions-tabs.mjs) |
| `6c65b1248` | History page: name the Settings switch that really exists | [regressions-pages](../../ui/test/regressions-pages.mjs) |
| `92b73e53d` | Extensions: say updates are unavailable; offer Options only when it can open | [regressions-pages](../../ui/test/regressions-pages.mjs) |
| `41007e296` | Lift a submenu opened near the screen bottom so all its rows show | [regressions-menus](../../ui/test/regressions-menus.mjs) |
| `5ea02f8cb` | Close one submenu level on Escape instead of the whole menu | [regressions-menus](../../ui/test/regressions-menus.mjs) |
| `5b25ba378` | Fix Chrome Web Store installs: unpack cap, dead placeholder download, install page | [regressions-pages](../../ui/test/regressions-pages.mjs) |
| `05541ae3f` | Keep the keyboard on the tabs after Delete closes the focused tab (U10) | [regressions-tabs](../../ui/test/regressions-tabs.mjs) |
| `d6aec97af` | Step a tab over a collapsed group the way a drag does (U2) | [regressions-tabs](../../ui/test/regressions-tabs.mjs) |
| `11838c49f` | Keep the marks of a split's second and middle panes in the strip (U1) | [regressions-tabs](../../ui/test/regressions-tabs.mjs) |
| `a2c194cb8` | Keep settings size limits consistent so big allow lists still save (H3-3) | [regressions-protocol](../../ui/test/regressions-protocol.mjs) |
| `825109788` | Keep workspaces across restarts and fix tab moves and drags that lost them | [regressions-pages](../../ui/test/regressions-pages.mjs), [regressions-tabs](../../ui/test/regressions-tabs.mjs) |
| `38269dd43` | Search bare numbers and word-colon queries; run held page toggles once | [b_navigation](../../src/regressions/b_navigation.rs), [b_shortcut](../../src/regressions/b_shortcut.rs) |
| `710c9dc81` | Stop bookmark and settings saves from losing or misreporting data | [b_bookmarks](../../src/regressions/b_bookmarks.rs), [b_settings](../../src/regressions/b_settings.rs) |
| `fe5b4317d` | Keep a picked accent as chosen, as v0.0.18 did | [b_theme](../../src/regressions/b_theme.rs) |
| `b27123a7e` | Preserve unchanged sidebar app registrations across rail activation | [b_sidebar](../../src/regressions/b_sidebar.rs) |
| `8f86d3193` | Fix sidebar creation generations and native profile retirement | [b_sidebar](../../src/regressions/b_sidebar.rs) |
| `8bb9e7245` | Fail closed on existing extension-record temp files and reparse entries | [b_records](../../src/regressions/b_records.rs) |
| `fd45175f2` | Apply search_keep_text to search-field suggestions picked with the mouse | [regressions-address](../../ui/test/regressions-address.mjs) |
| `0783891a5` | Default the toolbar's highlight flag to off, as Rust's highlight_base is | [regressions-address](../../ui/test/regressions-address.mjs) |
| `3943895dc` | Hold the full address in the focused field when minimal_url condenses it | [regressions-address](../../ui/test/regressions-address.mjs) |
| `8160845a8` | fix(store): complete permission review identity and use open-license probes | [regressions-pages](../../ui/test/regressions-pages.mjs) |
| `45d603f98` | Wave-1 fixes: saves never revert newer settings, honest Reset, session-only history, tested option behaviour | [regressions-address](../../ui/test/regressions-address.mjs), [regressions-menus](../../ui/test/regressions-menus.mjs), [regressions-tabs](../../ui/test/regressions-tabs.mjs) |
| `8808ffc08` | One coherent settings page; fix the address-suggest / chain-step message clash | [regressions-pages](../../ui/test/regressions-pages.mjs) |
| `350ec287e` | Lift tabs while dragging, split into up to four panes, and fix toolbar downloads. | [regressions-menus](../../ui/test/regressions-menus.mjs) |
| `d56cbd6ee` | Make exact-URL block patterns strict and keep consent and form hosts working. | [a_blocker](../../src/regressions/a_blocker.rs) |
| `9ecd9ed82` | Block listed hosts in the renderer and strip YouTube player ads. | [a_blocker](../../src/regressions/a_blocker.rs) |
| `b56e3c0c1` | Stop grouping search result tabs by their search engine. | [a_app](../../src/regressions/a_app.rs) |
| `c945369cf` | Keep tab groups inside one workspace. | [a_app](../../src/regressions/a_app.rs) |
| `bb4a5a1ea` | Register a new tab opened from a split before it is searched. | [a_app](../../src/regressions/a_app.rs) |
| `66a302a87` | fix(chrome): vertical overflow, suggestion colours, open pill ring | [a_chrome](../../src/regressions/a_chrome.rs) |
| `e2df63915` | fix(focus): keep an open menu when a page commits | [a_win32](../../src/regressions/a_win32.rs) |
| `deeda689d` | fix(notes): accept the host's microsecond note/task ids (every new note made the snapshot invalid); test; hover.css comment | [regressions-pages](../../ui/test/regressions-pages.mjs) |
| `cf81562c8` | fix(focus): a committed page takes the keyboard from an untouched omnibox; typing or a deliberate focus is never interrupted; test | [a_win32](../../src/regressions/a_win32.rs) |
| `c32a7a46f` | fix(rail): workspace/app context menus open rightwards from the rail, Move up/down disabled when impossible; tests | [a_win32](../../src/regressions/a_win32.rs) |
| `f1c10ac01` | fix(ui): panel commands may contain hyphens (Notes add/delete never reached Rust); test | [regressions-protocol](../../ui/test/regressions-protocol.mjs) |
| `5c11d8a41` | fix(chrome-host): the Tabs view may send side commands (sidebar collapse, workspace, new tab were dropped) | [a_chrome](../../src/regressions/a_chrome.rs) |
| `3cc53342c` | fix(hover): tooltips and cards work after the menu is closed by its button | [a_win32](../../src/regressions/a_win32.rs) |
| `27d194760` | fix(dialogs): Privacy gets its own owned window, Settings and Notes are HTML-only | [a_win32](../../src/regressions/a_win32.rs) |
| `817023c45` | fix(panels): re-bound the page when a panel opens, no native header on HTML panels, panel host created inside the page area | [a_win32](../../src/regressions/a_win32.rs) |
| `11c4a0303` | fix(palette): match the secrets command by prefix so chrome sources keep the sensitive-term guard green | [regressions-menus](../../ui/test/regressions-menus.mjs) |
| `ec0f9051e` | fix(popups): opaque site info, palette and menu bodies; per-command palette glyphs and favicons; site info rhythm (V4 V21 V22) | [regressions-menus](../../ui/test/regressions-menus.mjs) |
| `fdf0c1db6` | fix(customize): Create workspace works (hyphenated panel actions were rejected), thin scrollbar, helper text wraps (V9 V25 A21) | [regressions-protocol](../../ui/test/regressions-protocol.mjs) |
| `0babb9ffe` | fix(sidebar): pinned 32px tile grid, 48px icon-only collapsed layout, group colour, no stray overflow picker (V13 V14 V15 V18) | [regressions-tabs](../../ui/test/regressions-tabs.mjs) |
| `be7894807` | fix(tabs): ellipsis, raised active island, favicon-only narrow tabs, quiet groups, pointer drop slots (V16 V17 V18 V27 V28 V32 A16) | [regressions-tabs](../../ui/test/regressions-tabs.mjs) |
| `6a32ec635` | fix(omnibox): identical pill top half open vs closed; search glyph when there is no site (V11, V34) | [regressions-address](../../ui/test/regressions-address.mjs) |
| `39f37711b` | fix(omnibox,chrome): suggestions survive emoji rows; new-tab surface; launch URL shown at once | [regressions-protocol](../../ui/test/regressions-protocol.mjs) |
| `499ddfa45` | ui(tabs): groups fill the row by tab weight; light-scheme tab wash passes contrast | [regressions-tabs](../../ui/test/regressions-tabs.mjs) |
| `c0f88558b` | ui: allow the workspace-add glyph in menus | [regressions-menus](../../ui/test/regressions-menus.mjs) |
| `7c84ed35a` | UI: left rail view, tab overflow scrolling, drag/IME/favicon/theme fixes from audit | [regressions-protocol](../../ui/test/regressions-protocol.mjs), [regressions-tabs](../../ui/test/regressions-tabs.mjs) |
| `19c5ed801` | Harden HTML chrome bridge: CSP self-test, deferred menus, rate limits, source checks, limits | [regressions-protocol](../../ui/test/regressions-protocol.mjs) |
| `c03dc2683` | Fix tabs/fav version key rejected by TS parser; add Rust-JS contract test | [regressions-protocol](../../ui/test/regressions-protocol.mjs) |

## Outstanding history audit

A case-insensitive search for the words *fix*, *fixes*, *fixed*, *regression* or *repair* in commit subjects found 86 candidates. Of these, 60 have no reference in the new suites. They are listed below so the gap can be checked. This search includes release pins, test repairs and documentation. Other subjects can contain bug fixes too. Deciding whether every change needs a product property requires review of its patch.

| Candidate | Original subject |
| --- | --- |
| `46b0f8c6c` | Fix sign-up autofill: one filler, dates of birth and split phones |
| `5f10811de` | Redesign the start page and fix the settings dropdown |
| `7c4d89528` | Blank new tabs by default; welcome fixes from the real first-boot runs |
| `a08fa7ea2` | Fix what the real Windows runs found |
| `8791f5d8e` | Welcome: plain background, simple default step; first-run fix; first-boot recorder |
| `b477a69f3` | Rebuild ui/dist for the merged fixes |
| `eeec03108` | Fix the toolbar customiser: accept the tbar command family |
| `0f02eb95f` | Fix release publisher pagination and tag matching |
| `0d0abbd24` | Fix Windows CI: guard term in icon map, child_rect test expectation |
| `7e7a2c166` | Stop OCR stalling every image on the UI thread; fix a startup crash |
| `b7f05003d` | Register: the dashboard row, layout and dropdown fixes |
| `8023ce451` | Fix the QA harness's confirmed findings and gate them |
| `44ff51460` | Add the UI/UX repair defect register |
| `a0f2444be` | fix: preserve saved split panes at the session cap |
| `4a697afd5` | Adapt persistence regression tests to production flush API |
| `df8c609fe` | Fix currency symbols after UTF-8 transfer |
| `e54bc8382` | Fix frameless chrome and place the side panel opposite vertical tabs (#101) |
| `866ccc7a1` | Pin verified Bowser v0.0.23 fullscreen fix |
| `09e23d5ed` | Fix pinned windows-rs namespace in test-only Reload probe |
| `b6369b009` | Fix page-tools capture at zoom, menu mojibake, private zoom and IP sites |
| `8ed883e35` | Fix the notes panel use-after-free and window-follow bugs |
| `c173036be` | Measure retained NewTab bookmark bar with fixed owned-input baseline |
| `df86bc49b` | Compare immutable sidebar lifecycle binaries with fixed matched resource pairs |
| `ce7d73e4b` | test(benchmarks): resume fixed sidebar resource baseline through verified native route |
| `9ebaf522d` | fix(benchmarks): retain zero single and duplicate sidebar acknowledgements as arrays |
| `da9f2d9cb` | fix(benchmarks): seed visible sidebar apps and confirm initial activation |
| `057c04c57` | fix(benchmarks): preserve shared measurement exports and reuse pinned sidebar build |
| `d7a61e9f7` | Observe owned GUI-thread focus at fixed input boundaries without changing input |
| `60d4ded24` | Predeclare one fixed failure-inclusive interaction replication using frozen binaries |
| `9862f716c` | Trace fixed-label interaction ordering in matched diagnostic controls |
| `1c002797b` | test: measure all fixed alternating ranking pairs at unchanged 3x budget |
| `f19c55cd9` | Isolate fixed keyboard diagnostics and make failed native cleanup fail closed |
| `75d485d55` | Fix Windows disposition binding boolean without changing retention authority |
| `57d458b0b` | fix(store): omit verified Chrome metadata before immutable staging |
| `7b243c746` | Repair release blockers and gate exact native Windows candidate |
| `848af5cd6` | Fix settings read-order bugs, stale page after Ctrl+F11, URL cap and Reset scope |
| `a439e3511` | Keep Appearance at ten core rows and fix a theme spacing token after merging T8 and T11 |
| `dcae81394` | Address bar thread: tests, docs, screenshots, built UI, clippy fixes |
| `25eed5dd8` | fix(chrome): keep tabs visible while HTML strip loads |
| `152937a67` | Pin the stable release to the split-tab navigation fix. |
| `3907739f2` | fix(flyout): rail press defers to the rail click; hover-then-click confirms |
| `d8c7ef5e3` | fix(omnibox): anti-aliased dropdown bottom corners (region inside the curve plus a coverage fringe window); tests |
| `da624b9d9` | fix(settings): Save button works (it sat outside the form), shows a saved message; stacked layout no longer pushes the footer off the window |
| `a74c7c0dc` | fix(passwords): plain-language copy, clearly disabled row buttons, hint when nothing is selected |
| `1ed40fef4` | fix(tokens): --bw-window-opaque really is opaque (V4 root cause) |
| `259e00d6d` | fix(menus): hover card without tooltip flash or stray bullet, drill-in keeps width and footer on root, distinct mute-site / close-others glyphs, tab menu opens below the tab (V29 V30 V36) |
| `551cab206` | fix(history): favicon images from the snapshot's favs map, letter tile fallback (V24) |
| `8141589b9` | fix(workspaces): new workspaces take the next unused icon and colour |
| `cdf6ade3e` | ui: rebuild dist after tab strip, panels and suggest fixes |
| `e5965675a` | fix(chrome): load HTML chrome visible at 1px so it becomes ready promptly |
| `87f8ad7b3` | ui: rebuild dist after merging the shortcut fixes |
| `6bc507837` | Fix Ctrl+Shift+V paste leak, route Ctrl+Shift+Delete from omnibox, bind Ctrl+H to History; document shortcuts |
| `8497d3590` | Drive toolbar back/forward from real WebView2 history; fix PiP eligibility borrow panic |
| `15c077e3d` | Fix HTML chrome vertical sidebar and panels |
| `a07f23d00` | HTML rail host; audit fixes: display-text cap, state broadcast, send-failure fallback, startup edit handoff, stale-dist guard, borrow safety, serializer fixtures |
| `9c7eaab9f` | Start HTML chrome right after first paint instead of after a fixed 1s delay |
| `6dd6a8336` | Fix snapped/maximized window layout and collapsed tab group close target |
| `f02053343` | Remove liquid glass rim, compact tab groups, fix tab strip layout tests |
| `7233fd077` | Fix blank tab backdrop and maximized corners |
| `c9cce73d9` | Fix RefCell panic when submitting the benchmark startup URL |
