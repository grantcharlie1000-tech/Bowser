pub mod agent;
#[cfg(windows)]
pub mod app;
pub mod backup; // password-encrypted export and restore of a profile (docs/design/backup.md)
pub mod autofill; // addresses, cards and the in-page field detector for form autofill
pub mod background_write; // small files replaced on a writer thread, never on the UI thread
pub mod blocker;
pub mod bookmark_extras;
#[cfg(any(windows, target_os = "linux"))]
pub mod bookmark_icons; // site icons for bookmarks: the cache re-encoded small, and fetched when missing
pub mod bookmarks;
pub mod address_input;
pub mod address_runtime;
pub mod address_settings;
pub mod address_suggest;
pub mod calc;
pub mod chrome;
pub mod chrome_host;
#[cfg(any(windows, target_os = "linux"))]
pub mod currency;
pub mod commands;
#[cfg(any(windows, target_os = "linux"))]
pub mod crx;
#[cfg(any(windows, target_os = "linux"))]
pub mod crx_fetch;
#[cfg(any(windows, target_os = "linux"))]
pub mod store;
#[cfg(windows)]
pub mod crx_file;
#[cfg(any(windows, target_os = "linux"))]
pub mod crx_unpack;
#[cfg(windows)]
pub mod default_browser;
#[cfg(windows)]
pub mod download_shell;
pub mod downloads;
pub mod efficiency;
#[cfg(windows)]
pub mod engine;
#[cfg(target_os = "linux")]
#[path = "extensions/linux.rs"]
pub mod extensions;
#[cfg(windows)]
pub mod extensions;
pub mod favicon;
pub mod feeds; // the feed reader: reading, finding, storing and fetching feeds (T13)
pub(crate) mod manifest_json;
pub mod import;
#[cfg(windows)]
pub mod instance;
pub mod internal_page;
pub mod navigation;
pub mod omnibox;
pub mod page_tools; // capture, spatial navigation, reader defaults, zoom scope, pop-out video (T7)
#[cfg(windows)]
pub mod capture; // page capture: CDP requests, image stitching, files, clipboard (T7)
pub mod notes_book; // notes: folders, sort, markdown, export and import (T7)
pub mod passwords;
pub mod performance;
pub mod permissions;
pub mod privacy_stats;
#[cfg(windows)]
pub mod private;
mod line_fields;
pub mod productivity;
pub mod profile;
pub mod reader;
pub mod translate;
pub mod search_engines;
#[cfg(windows)]
pub mod self_install; // a downloaded release build moves itself into the install folder the updater keeps
pub mod session;
pub mod settings;
pub mod settings_privacy; // blocker level, history retention, website appearance, private theme (T3)
pub mod browsing_data; // Delete Browsing Data: kinds, ranges and the plan (T3)
mod history_model;
pub mod history_retention; // drops visits older than the retention setting (T3)
pub mod website_look; // the colour scheme sites are told, and forced dark mode (T3)
pub mod layout_prefs; // bar positions, presets, density, UI zoom (T6)
pub mod window_prefs; // window appearance and panel options (T9)
pub mod panel_prefs; // per-web-panel zoom, mute, reload, width, notifications and removed panels (T9)
pub mod shortcuts;
pub mod sidebar;
pub mod site_prefs;
pub mod site_security;
pub mod split_view;
pub mod auto_hide; // auto-hide of the toolbars, tabs and panels, and full screen (docs/design/t11-auto-hide.md)
pub mod start_page; // the new-tab start page: speed dials, widgets, startup (docs/design/start-page.md)
pub mod drop_intent; // when a dragged tab over the page means "split" (docs/design/tab-drag.md)
pub mod spoiler;
pub mod spoiler_feed;
#[cfg(windows)]
pub mod spoiler_ocr;
pub mod tab_groups;
pub mod tab_options;
pub mod tab_state;
pub mod thumbnail;
pub mod file_icon;
pub mod tab_organisation;
pub mod tabs;
pub mod theme;
pub mod theme_custom; // colours, accent mode, light/dark schedule, theme file (T8)
pub mod toolbar_prefs; // the address, tab and panel bars' buttons and the feed settings (T13)
mod update_version;
#[cfg(windows)]
pub mod updater;
pub mod vertical_tabs;
#[cfg(windows)]
pub mod win32;
pub mod workspaces;
pub mod stacks; // tab stacks, tiling and workspace rules: the pure rules (T10)
pub mod workspace_rules; // sites that open in a named workspace (T10)

// Executable specification only; production update activation remains unavailable.
#[cfg(test)]
mod extension_update_model;

#[cfg(all(test, windows))]
mod extension_window_probe;

#[cfg(test)]
mod invariants;

#[cfg(test)]
mod regressions;

// CPU benchmarks of the paths a user waits on; ignored tests, run in a release build.
#[cfg(test)]
mod perf_bench;

#[cfg(windows)]
mod web_app_lifecycle;

#[cfg(target_os = "linux")]
pub mod linux;
