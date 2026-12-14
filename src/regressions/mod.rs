//! Regression tests for the fixes listed in docs/overhaul-2026-11-30/regressions.md.

#[cfg(windows)]
mod a_app;
mod a_blocker;
mod a_chrome;
#[cfg(windows)]
mod a_win32;
mod b_bookmarks;
#[cfg(windows)]
mod b_bookmarks_panel;
#[cfg(windows)]
mod b_chrome_hits;
#[cfg(windows)]
mod b_default_browser;
mod b_downloads;
mod b_history;
mod b_navigation;
#[cfg(windows)]
mod b_records;
mod b_settings;
#[cfg(windows)]
mod b_shortcut;
#[cfg(windows)]
mod b_sidebar;
mod b_startup;
mod b_theme;
#[cfg(windows)]
mod b_worker_filter;
