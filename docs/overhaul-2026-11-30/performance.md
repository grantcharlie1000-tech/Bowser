# CPU and launch measurements

## Reproduce the CPU comparison

1. Create separate checkouts for this PR and `baeff4b56`. The latter adds test support and the benchmark to original revision `8bd7362f6`. Its production sources match the original. Copy the PR version of `src/perf_bench.rs` to the baseline checkout. The same benchmark file runs in both.
2. In each checkout, set PowerShell environment variables `$env:CARGO_PROFILE_RELEASE_LTO='false'` and `$env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS='16'`. Run `cargo test --release --locked --lib --no-run`. Copy the reported test executable to a separate file for each build.
3. Run `python tools/measure/paired_cpu.py BASELINE.exe CANDIDATE.exe OUTPUT_DIR --pairs 10`. The output directory must be new. Each pair measures the same fixed inputs. The starting executable alternates. Each process records 15 samples per workload. The summary gives medians across runs and the median of the per-pair baseline/candidate ratios. A ratio above one means the candidate finished faster. Raw logs include the minimum, quartiles and iteration count.
4. Run `cargo test --locked --all-features` and the UI checks separately. Release microbenchmarks measure Rust operations in one process. They exclude page rendering, user input, network, and WebView2 execution.

The pattern benchmark calls the path the WebView2 integration actually uses on each revision. The baseline constructs an owned vector. The candidate can share a pattern table after checking first-party exclusions. Pattern counts are printed in each run. Unit tests compare complete ordered pattern contents against freshly generated patterns. The timers for first-use measurements exclude input preparation and destruction. Repeated build operations include disposal of their returned value.

## Reproduce a native launch

Build both application checkouts with `cargo build --release --locked --features html-chrome-default`, using the repository release profile. Run `tools/measure/paired-startup.ps1 -BaselineExe BASELINE.exe -CandidateExe CANDIDATE.exe -OutputDirectory OUTPUT_DIR` from PowerShell. The runner creates a unique directory per invocation. Missing HTML presentation or a failed warm-up invalidates the prime. A surviving process group stops the run and its diagnostic files remain available. First window visibility, HTML chrome and engine readiness are separate events. Host private memory excludes WebView2 child processes.
