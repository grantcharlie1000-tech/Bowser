"""Run two Bowser release test executables in alternating order and keep their raw output."""
import argparse
import csv
import hashlib
from pathlib import Path
import re
import statistics
import subprocess

PERF = re.compile(r"^PERF\t([^\t]+)\tmedian_ns=([0-9.]+)", re.MULTILINE)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--pairs", type=int, default=10)
    args = parser.parse_args()
    if args.pairs < 1:
        parser.error("--pairs must be positive")
    args.output.mkdir(parents=True, exist_ok=False)
    paths = {"baseline": args.baseline.resolve(), "candidate": args.candidate.resolve()}
    hashes = [f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {label}" for label, path in paths.items()]
    (args.output / "sha256.txt").write_text("\n".join(hashes) + "\n", encoding="utf-8")
    samples = {}
    expected = None
    expected_work = None
    for pair in range(args.pairs):
        order = list(paths) if pair % 2 == 0 else list(reversed(paths))
        for label in order:
            result = subprocess.run(
                [str(paths[label]), "--exact", "perf_bench::perf_bench", "--ignored", "--nocapture", "--test-threads=1"],
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            )
            log = args.output / f"{pair + 1:02}-{label}.txt"
            log.write_bytes(result.stdout)
            result.check_returncode()
            output = result.stdout.decode("utf-8")
            work = re.findall(r"INFO\t([^\r\n]+)", output)
            if expected_work is None:
                expected_work = work
            if not work or work != expected_work:
                raise RuntimeError(f"Workload result counts changed in {log}")
            rows = PERF.findall(output)
            values = {name: float(value) for name, value in rows}
            if not values or len(rows) != len(values) or "1 passed; 0 failed" not in output:
                raise RuntimeError(f"Incomplete benchmark in {log}")
            if expected is None:
                expected = values.keys()
            if values.keys() != expected:
                raise RuntimeError(f"Workload names changed in {log}")
            samples[pair, label] = values
    with (args.output / "summary.csv").open("w", newline="", encoding="utf-8") as stream:
        writer = csv.writer(stream, lineterminator="\n")
        writer.writerow(["operation", "pairs", "baseline_median_ns", "candidate_median_ns", "median_paired_speedup"])
        for name in expected:
            before = [samples[i, "baseline"][name] for i in range(args.pairs)]
            after = [samples[i, "candidate"][name] for i in range(args.pairs)]
            speedup = statistics.median(a / b for a, b in zip(before, after))
            writer.writerow([name, len(before), round(statistics.median(before), 3), round(statistics.median(after), 3), round(speedup, 4)])


if __name__ == "__main__":
    main()
