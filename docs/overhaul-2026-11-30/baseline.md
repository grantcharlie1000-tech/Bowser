# Baseline of the 2026-11-30 overhaul

The baseline is `main` at `8bd7362f614b23fbcb1dfe74001026e473e33618` (v0.0.43 pinned). Machine: Intel i5-7300HQ (4 logical processors), 15.9 GiB RAM, Windows 10 Home 19045, rustc 1.99.0.

## Code size

`python -I tools/measure/code_size.py --rev 8bd7362f6` (full output in `code-size-baseline.json`).

| Measure | Baseline |
| --- | --- |
| Rust production tokens | 1,198,737 |
| Rust production SLOC | 128,830 |
| Rust test SLOC | 72,410 |
| UI (`ui/src`) production SLOC, generated files excluded | 42,230 |
| UI test SLOC | 19,649 |
| Page JS/CSS embedded from `src/` | 1,496 SLOC |

Rust production code is the module graph from `src/lib.rs`, `src/main.rs` and `build.rs`, minus every item whose `cfg` is false in a shipping Windows build. SLOC counts lines that hold at least one token; comments and blank lines are not counted. Tokens do not change when code is reformatted, so tokens are the primary measure.

## Tests

`cargo test --locked` (default features): 3,385 passed, 0 failed, 44 ignored. Library tests ran in 50.8 s; the whole command took 1 min 24 s after a 3 min 23 s build.
