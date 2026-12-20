# Working on AskGit

Keep the CLI local and stateless. Git is the source of truth. Work on a fresh implementation in this repository. Keep historical MergeStat code and infrastructure independent.

- Read DESIGN.md and SCHEMA.md before changing a scan. Keep schema discovery and examples in sync.
- Pass explicit argument arrays to Git. Pin revisions before scanning. Disable lazy fetching. Never write to the queried repository.
- Test row counts and example answers against Git, including empty histories, merges, unusual messages and revision boundaries. Distinguish inference from recorded rationale.
- Keep projection and cancellation tests. Avoid eager full-history buffers in scan code. Benchmark a release binary on the same pinned repository before and after performance changes.
- Run `cargo fmt --check`, `cargo test --locked --release` and `cargo clippy --locked --release --all-targets -- -D warnings`. The first bundled DuckDB build needs a C++ toolchain.
- Keep stdout machine-readable with --json. Preserve full object IDs and UTC times. Surface failures to the caller.
- No new network access, persistent indexes, hosted integrations or publishing as side effects of queries.
