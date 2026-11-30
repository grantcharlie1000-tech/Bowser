//! Implicit invariants of the codebase, each checked exhaustively over a stated finite domain or by
//! property tests with recorded counterexamples. `docs/overhaul-2026-11-30/invariants.md` lists them.

mod persist;

fn config(cases: u32) -> proptest::test_runner::Config {
    proptest::test_runner::Config::with_cases(cases)
}

/// A new empty folder under the system temporary folder, removed when the guard drops.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("bowser-invariants-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temporary folder");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
