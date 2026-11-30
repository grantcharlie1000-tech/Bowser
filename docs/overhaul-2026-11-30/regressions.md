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
