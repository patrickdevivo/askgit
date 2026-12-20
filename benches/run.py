"""Compare release binaries on a pinned local history. No clones, writes or dependencies."""
import argparse
import os
from pathlib import Path
import statistics
import subprocess
import sys
import time

here = Path(__file__).resolve().parent
target = Path(os.environ.get("CARGO_TARGET_DIR", here.parent / "target"))
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("repo", type=Path)
parser.add_argument("--rev", default="HEAD")
parser.add_argument("--binary", type=Path, default=target / "release" / "askgit")
parser.add_argument("--baseline", type=Path)
parser.add_argument("--queries", default="*.sql", help="filename glob, e.g. '0[1-5]*.sql'")
parser.add_argument("--runs", type=int, default=5)
args = parser.parse_args()
if args.runs < 1:
    parser.error("--runs must be positive")
oid = subprocess.check_output(
    ["git", "--no-lazy-fetch", "-C", args.repo, "rev-parse", "--verify",
     "--end-of-options", args.rev + "^{commit}"], text=True
).strip()
print(f"{args.repo} @ {oid}   {args.runs} runs after warmup")
binaries = [args.binary] + ([args.baseline] if args.baseline else [])
queries = sorted((here / "queries").glob(args.queries))
if not queries:
    parser.error("no matching SQL files")
for query in queries:
    sql = query.read_text().strip()
    samples = [[] for _ in binaries]
    peak = 0
    for trial in range(args.runs + 1):
        for index in (range(len(binaries)) if trial % 2 else reversed(range(len(binaries)))):
            command = [binaries[index].resolve(), "--repo", args.repo, "--rev", oid, "--json", sql]
            start = time.perf_counter_ns()
            with subprocess.Popen(command, stdout=subprocess.DEVNULL) as proc:
                _, status, usage = os.wait4(proc.pid, 0)
                proc.returncode = os.waitstatus_to_exitcode(status)
                if proc.returncode:
                    raise SystemExit(f"{query.name} failed with code {proc.returncode}")
            elapsed = (time.perf_counter_ns() - start) / 1e6
            if trial:
                samples[index].append(elapsed)
                if index == 0:
                    peak = max(peak, usage.ru_maxrss)
    ms = statistics.median(samples[0])
    mib = peak / (1024 ** 2 if sys.platform == "darwin" else 1024)
    report = f"{query.stem:22} {ms:9.2f} ms   {mib:6.1f} MiB"
    if args.baseline:
        previous = statistics.median(samples[1])
        report += f"   vs {previous:.2f} ms   {ms / previous - 1:+.1%}"
    print(report, flush=True)
