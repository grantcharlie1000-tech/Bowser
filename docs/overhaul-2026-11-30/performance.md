# CPU and launch measurements

## Measured CPU results

Ten complete alternating pairs ran on the baseline machine. All 38 workload names and all reported work counts matched across the 20 runs. The candidate benchmark executable was built from the Rust integration at `7580390d`. Later changes spell one bookmark traversal as a while-let loop, refine tests, and remove unused private UI exports. These numbers describe the identified binaries. The original product comparison uses the baseline production sources with the same test harness. The embedded browser and renderer were outside these timers.

[All 38 workloads](cpu-summary.csv) ? [20 process logs and executable hashes](cpu-raw.zip)

| Workload | Original | Candidate | Paired speedup |
| --- | ---: | ---: | ---: |
| One request, built-in rules | 11.68 ?s | 1.97 ?s | 6.09? |
| One request, large ruleset | 105.66 ?s | 2.13 ?s | 50.35? |
| Obtain a shared built-in pattern list? | 177.31 ?s | 0.23 ?s | 754.73? |
| Build a first-party-filtered pattern list | 178.95 ?s | 162.79 ?s | 1.11? |
| Build the built-in blocker | 1,081.22 ?s | 1,109.01 ?s | 0.98? |
| History search, common word | 1,970.56 ?s | 772.26 ?s | 2.52? |
| Rebuild history suggestions | 13,496.30 ?s | 13,926.20 ?s | 0.95? |
| Reload an unchanged bookmark file | 8,660.20 ?s | 952.82 ?s | 9.03? |
| Bookmark search, common word | 1,072.73 ?s | 1,121.59 ?s | 0.94? |

? On pages with no first-party exclusions, the new operation returns a reference to a ready list. Sending and applying that list in WebView2 take additional time. The large synthetic list shows a 77,113? ratio for this individual lookup. No whole-browser multiplier follows from it. A ratio below one records a measured loss. Sampling variability is visible in the raw logs.

## Reproduce the CPU comparison

1. Create separate checkouts for this PR and `baeff4b56`. The latter adds test support and the benchmark to original revision `8bd7362f6`. Its production sources match the original. Copy the PR version of `src/perf_bench.rs` to the baseline checkout. The same benchmark file runs in both.
2. In each checkout, set PowerShell environment variables `$env:CARGO_PROFILE_RELEASE_LTO='false'` and `$env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS='16'`. Run `cargo test --release --locked --lib --no-run`. Copy the reported test executable to a separate file for each build.
3. Run `python tools/measure/paired_cpu.py BASELINE.exe CANDIDATE.exe OUTPUT_DIR --pairs 10`. The output directory must be new. Each pair measures the same fixed inputs. The starting executable alternates. Each process records 15 samples per workload. The summary gives medians across runs and the median of the per-pair baseline/candidate ratios. A ratio above one means the candidate finished faster. Raw logs include the minimum, quartiles and iteration count.
4. Run `cargo test --locked --all-features` and the UI checks separately. Release microbenchmarks measure Rust operations in one process. They exclude page rendering, user input, network, and WebView2 execution.

The pattern benchmark calls the path the WebView2 integration actually uses on each revision. The baseline constructs an owned vector. The candidate can share a pattern table after checking first-party exclusions. Pattern counts are printed in each run. Unit tests compare complete ordered pattern contents against freshly generated patterns. The timers for first-use measurements exclude input preparation and destruction. Repeated build operations include disposal of their returned value.

## Reproduce a native launch

Build both application checkouts with `cargo build --release --locked --features html-chrome-default`, using the repository release profile. Run `tools/measure/paired-startup.ps1 -BaselineExe BASELINE.exe -CandidateExe CANDIDATE.exe -OutputDirectory OUTPUT_DIR` from PowerShell. The runner creates a unique directory per invocation. Missing HTML presentation or a failed warm-up invalidates the prime. A surviving process group stops the run and its diagnostic files remain available. First window visibility, HTML chrome and engine readiness are separate events. Host private memory excludes WebView2 child processes.
