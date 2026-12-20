# End-to-end regression checks

Build the release executable with `cargo build --release --locked`. Run from the project root on macOS or Linux with Python 3. Each SQL file is one workload.

```sh
python3 benches/run.py /path/to/local/repo --rev HEAD
python3 benches/run.py /path/to/local/repo --rev HEAD --baseline /path/to/previous/askgit
python3 benches/generate.py /tmp/askgit-million.git
python3 benches/run.py /tmp/askgit-million.git --runs 3
```

The generator requires a new path. It creates one million linear, empty commits across 101 synthetic identities, including 100,000 messages containing fix. It exercises metadata and process overhead. Real projects are essential for history shape, large messages and future file workloads. Use a locally available checkout of Git or Linux pinned to a full hash when available.

The runner resolves the tip once, warms each query once, alternates binaries during comparisons and reports median wall time and maximum observed wait4 RSS. Timings include process startup, revision resolution, Git, DuckDB and JSON serialization with stdout discarded. RSS can reflect the larger child process and is not the sum of simultaneous memory usage. Compare only on the same machine and input. Investigate sustained changes above 10% before deciding on a regression. No CI threshold.

## Initial local observations

Apple Silicon, Git 2.54.0, DuckDB 1.4.4, Rust 1.93.0. Homebrew/brew at `013bf00d550d9645bbbb3bc62071157d5069ec9f` had 54,533 commits. The generated repository at `1667cc7bffcf885b06a2aad9255e23626ab0d089` had 1,000,000. These are exploratory medians. Background work and filesystem caches affect timing.

| Workload | Homebrew, 5 runs | Synthetic, 3 runs |
|---|---:|---:|
| Startup | 21.59 ms | 22.13 ms |
| First 10 full rows | 45.31 ms | 37.25 ms |
| Count | 67.75 ms | 3,920.97 ms |
| Top authors | 387.01 ms | 4,194.78 ms |
| Search messages | 396.52 ms | 3,953.78 ms |

Peak reported RSS for the million-commit count was 286.7 MiB, compared with 26.3 MiB for the first ten rows. Profile Git and AskGit separately before attributing that difference to the parser.

## Change scans

`06_file_activity.sql` groups by path, `07_contributors.sql` ranks authors per directory with each commit counted once, and `08_line_counts.sql` requests line statistics. Use `--queries '0[1-5]*.sql'` when comparing against an earlier binary that only supports commits.

On the same Homebrew revision, three runs after warmup gave medians of 816 ms for file activity, 821 ms for contributor ranking, and 7.38 s for line counts. Maximum reported RSS was 226, 227 and 364 MiB respectively. Five paired runs of the original workloads varied by less than 1% from the previous AskGit binary in this session. These measurements apply to this machine and repository.

## Snapshot scans

On the same Homebrew tip, three runs after warmup gave 33.58 ms for grouping 3,553 tree entries (`09_files.sql`), 40.53 ms for grouping 572 local refs (`10_refs.sql`) and 1,184.27 ms for ranking contributors by paths present at the tip (`11_current_paths.sql`). Peak reported RSS was 35.6, 36.5 and 226.6 MiB respectively. Ref counts depend on local state, so keep the ref namespace stable when comparing binaries.

Three paired runs of workloads 01–08 against the previous AskGit release build ranged from 6.1% faster to 3.3% slower. Use `--queries '0[1-8]*.sql'` to reproduce that subset.
