# Working on `askgit`

Keep the CLI local, read-only, and stateless. Git is the source of truth.

## Architecture and invariants

- Read `DESIGN.md` and `SCHEMA.md` before changing a scan.
- Spawn Git only through `git::git()` and `GitStream` (`src/git.rs`) so argument arrays stay explicit, `GIT_*` override env vars are stripped, `GIT_OPTIONAL_LOCKS=0`, `--no-pager`, `--no-lazy-fetch`, and `--no-replace-objects` are preserved, stderr drains without deadlocking, and `Drop` kills/reaps unfinished children on `LIMIT` or cancellation.
- Pin revisions before scanning. Never write to the queried repository. Reject shallow repositories for `changes` (`History::check_complete`).
- Every `Scan` implementation must support projection pushdown, avoid eager full-history buffers, and handle `u64::MAX` in projection indices (DuckDB's synthetic `rowid` column).
- DuckDB runs in-memory with only the features bundled in `Cargo.toml` (`enable_autoload_extension(false)`, `enable_external_access=false`, `temp_directory=''`, `lock_configuration=true`), and user SQL runs inside `SELECT * FROM query(?)`. Only bundled extensions (such as `json`) are available; do not assume unbundled extensions (such as `httpfs` or `parquet`) work.
- Keep stdout machine-readable for `--json`, `--jsonl`, `--tsv`, and `--csv`. Emit JSON errors to stderr for `--json`/`--jsonl`. Preserve full object IDs and UTC timestamps. Surface failures to the caller.
- No network access, persistent indexes, hosted integrations, or publishing as side effects of queries.

## Keeping schema and docs in sync

When adding or changing a table, table function, column, or CLI option, update all of these together:

- `Scan::SCHEMA` in `src/{commits,changes,snapshot,inspect}.rs`
- `table::register`, `SETUP_SQL`, and `AFTER_HELP` in `src/main.rs`
- `output::schema()` in `src/output.rs`
- `SCHEMA.md`, `README.md`, `skills/askgit/SKILL.md`, `examples/`, and `tests/cli.rs`

## Verification and releases

- Run `cargo fmt --check`, `cargo clippy --locked --release --all-targets -- -D warnings`, and `cargo test --locked --release`. (The first bundled DuckDB build requires a C++ toolchain.)
- Test row counts and results against native `git`, including empty/unborn histories, merges, unusual paths/messages, revision boundaries, projection pushdown, and early cancellation. Validate any README or `examples/*.sql` queries against the built `askgit` binary.
- Benchmark a release binary on the same pinned repository (`python3 benches/run.py`) before and after performance changes.
- Release tags (`v*`) must match `version` in `Cargo.toml` (`.github/workflows/release.yml`).
