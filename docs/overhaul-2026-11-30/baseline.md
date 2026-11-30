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

## Release binary

`cargo build --release --locked --features html-chrome-default` (as shipped) at `8bd7362f6`: `bowser.exe` is 10,582,016 bytes, SHA-256 `a77d9e33307d233f5b1e810dd7a2e68fbe4dfbbd5fab0b45ecf30117d9ae20d2`. The build took 15 min 45 s while other builds were running.

Startup is measured at the end with `tools/measure/paired-startup.ps1`, baseline and candidate alternating on a quiet machine. `benchmarks/perf-probe.ps1 -Mode startup` reports its event columns as `n/a` with this build, because it reads Bowser's event log before Bowser writes it at shutdown.


## Integrated candidate

| Source count | Original | Candidate | Change |
| --- | ---: | ---: | ---: |
| Rust production tokens | 1,198,737 | 1,199,002 | +265 |
| UI production tokens | 471,864 | 471,490 | ?374 |
| Rust production SLOC | 128,830 | 128,810 | ?20 |
| UI production SLOC | 42,230 | 42,188 | ?42 |
| Embedded JS/CSS SLOC | 1,496 | 1,496 | 0 |

Combined Rust and UI production tokens decreased by 109 of 1,670,601 (0.0065%). Production SLOC including embedded assets decreased by 62 of 172,556 (0.036%). The 50% target remains unmet. New tests, reports, raw results and generated files are excluded from production counts. The Rust number includes the blocker index, repairs, and code shared across eight profile modules and five native window classes. The UI cleanup removes unreferenced declarations from the private UI package.

A separate 76-file deletion experiment removed 2,679 raw lines and caused 1,030 test compilation errors. That experiment stays outside the PR. Reproduce the candidate count from a clean checkout with `python -I tools/measure/code_size.py --json`. See [all candidate counts](code-size-candidate.json).
