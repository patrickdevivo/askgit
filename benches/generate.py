"""Generate a disposable million-commit stress fixture for metadata scans."""
from pathlib import Path
import argparse
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("dest", type=Path, help="new path for a bare repository")
args = parser.parse_args()
args.dest.mkdir()
subprocess.run(["git", "init", "--quiet", "--bare", "-b", "main", args.dest], check=True)
with subprocess.Popen(
    ["git", "-C", args.dest, "-c", "gc.auto=0", "fast-import", "--quiet"],
    stdin=subprocess.PIPE,
) as proc:
    for i in range(1_000_000):
        author = i % 101
        msg = "fix" if i % 10 == 0 else "add"
        proc.stdin.write((
            "commit refs/heads/main\n"
            f"committer Dev{author} <dev{author}@example.invalid> {1500000000+i} +0000\n"
            f"data 3\n{msg}\n\n"
        ).encode())
    proc.stdin.write(b"done\n")
if proc.returncode:
    raise SystemExit(proc.returncode)
subprocess.run(["git", "-C", args.dest, "rev-parse", "HEAD"], check=True)
