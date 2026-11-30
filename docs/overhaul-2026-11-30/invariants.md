# Invariants checked against Bowser

| Boundary | Check | Scope |
| --- | --- | --- |
| Keyboard focus after page commit | A popup or blank page keeps the omnibox focus. A submitted address may transfer focus. | Exhaustive over all 64 inputs to the production decision in `src/regressions/a_win32.rs`. |
| Foreground ownership | Only a different application counts as away. | Exhaustive over the four foreground enum values. |
| Substring rule selection | Every candidate with a repeated four-byte anchor is evaluated at most once per request. | A fixed 2,048-byte input with two rules and a counted matcher. |
| Tab-separated profile fields | Escaping then decoding returns the original Unicode string. | Generated strings and existing readers for eight profile data modules. |
| Bookmarks | A saved URL reloads. Every retained parent is a folder. Following parents terminates. | Generated operations, serialized inputs, and fixed inputs for a broken parent chain and an address that grows during URL normalization. |
| Site preferences and permissions | Saving cannot produce a file larger than the loader accepts. Refused writes retain the prior data. | Near-limit input files with valid origins and additional decisions. Tests reload the file after the change. |
| Session, group, workspace and settings persistence | A second parse and serialization is stable. Workspace membership survives supported operations and session rebinding. | Generated records and state transitions in `src/invariants/persist.rs`. |
| Blocker, history, bookmarks and chrome JSON | Optimized operations return the reference result. | Generated rule inputs, visits including equal timestamps, searches, and JSON strings. |

Run `cargo test --locked --lib invariants::` for persistence and `cargo test --locked --lib` for the full set. The finite decision checks cover their stated input domains. Generated tests sample the larger domains. Native event delivery, disk failure at arbitrary instructions, and all possible interleavings remain outside these checks.

## Reproducible inputs

- An orphaned bookmark folder with ID 2 points to absent ID 9. Link 3 points to folder 2. Against the original release library, the first parse retained two records and a second parse retained one. The integrated parser puts folder 2 at the root, retains link 3 inside it, and reads the same tree back after serialization. Run `cargo test --lib orphaned_folders_keep_their_bookmarks`.
- A bookmark URL ends in 1,000 copies of ?. Its input fits the byte limit but URL normalization expands its stored form past 2,048 bytes. Against the original release library, the add succeeded and the one stored bookmark disappeared on reload. Adding it now returns an error before it can be saved and lost on reload. Run `cargo test --lib a_bookmark_address_that_is_saved_is_loaded_again`.
- A command palette row has an empty label and a one-space detail. The original renderer produces a blank label. The integrated renderer displays **Untitled**. Run `node --test test/regressions-menus.mjs` from `ui` after `npm ci`.

A generated two-row file disproved global bookmark URL uniqueness. Distinct IDs 1 and 2 can hold the same address. The editor prevents a third copy, while the loader preserves both original titles and IDs. The minimized seed and a fixed-input replay are committed. Run `cargo test --lib duplicate_addresses_in_existing_files_survive_reload`.
