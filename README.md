# `askgit`

`askgit` is a CLI for querying git history and file contents with SQL. It uses DuckDB to execute queries against the streaming output of native `git` commands. Point it at any checkout or bare repo and run a query and see results.

![askgit demo querying kubernetes/kubernetes with SQL](assets/demo.gif)

## Install

Homebrew (macOS and Linux):

```sh
brew install patrickdevivo/tap/askgit
```

Or install prebuilt binaries directly (`macOS` and `Linux`, `arm64` / `x86_64`):

```sh
curl -fsSL https://raw.githubusercontent.com/patrickdevivo/askgit/main/install.sh | sh
```

Or install via `cargo-binstall` / build from source with Cargo (requires Rust 1.88+ and a C++ toolchain):

```sh
cargo binstall --git https://github.com/patrickdevivo/askgit askgit
# or build from source:
cargo install --git https://github.com/patrickdevivo/askgit --locked
```

## Why `askgit`?

- **SQL for complex Git questions:** Makes pipelines like `git log | awk | sort | uniq -c` easier to work with and more flexible. Groupings, rankings, time buckets, co-change analysis, and joins across history, files, and blame become a single readable query.
- **Full DuckDB power:** Use CTEs, `QUALIFY`, window functions, `regexp_matches`, `regexp_extract`, `json_extract_string`, and date math directly over repository data at any revision.
- **Fast and lazy:** `askgit` translates your `SELECT` into the lightest `git` invocation possible. Omit `additions`/`deletions` and Git skips diffing; omit `message` and Git skips commit bodies; add `LIMIT` and the `git` process stops early.
- **Built for terminals, scripts, and agents:** Renders clean tables by default, or switches to `--json`, `--jsonl`, `--tsv`, or `--csv` for pipelines and LLMs.
- **Read-only by design:** Runs directly against any local checkout, subdirectory, or bare repository without writing to it. DuckDB external access, disk spilling, and extension autoloading are disabled, and queries execute inside a single read-only `SELECT` (intended for trusted local repositories).

## What you can query

| Query | What it gives you |
|---|---|
| `commits` | Commit hashes, authors, committers, UTC timestamps, subjects, and full messages |
| `changes` | Files touched per non-merge commit, with optional status, hashes, modes, and line counts |
| `files` | Tracked files in the committed tree at the selected revision |
| `parents` | Ordered parent edges for walking merges and first-parent history |
| `trailers` | Parsed commit trailers (`Co-authored-by`, `Signed-off-by`, etc.) per commit |
| `refs` | Local branches, remotes, and tags with resolved commit targets |
| `branches` | Local and remote-tracking branches with upstream ahead/behind status |
| `tags` | Lightweight and annotated tags with tagger metadata and messages |
| `status` | Working tree and staged index changes relative to `HEAD` (excluding ignored files) |
| `repos` | Attached repositories for the current query (`repo`, `path`, `revision`) |
| `tree([rev])` | Tracked files in the committed tree at any historical revision |
| `diff(base, head, [renames])` | Net file changes and line counts between any two revisions, including merges (opt-in rename detection) |
| `diff_hunks(base, head, [path], [renames])` | Added and deleted lines with exact line numbers between any two revisions |
| `diff_worktree([scope], [path], [renames])` | Added and deleted lines in the working tree or index (`unstaged`, `staged`, or `all`) |
| `blame(path, [rev])` | Line-by-line authorship for any tracked file at any revision |
| `read_file(path, [rev])` | Contents and byte size of any tracked UTF-8 file at any revision |
| `grep(pattern, [rev], [pathspec])` | Search tracked text files at any revision (regex or fixed string) |
| `search_diffs(pattern, [regex])` | Find commits and paths whose diff added, removed, or changed `pattern` (`-S`/`-G`) |

Run `askgit schema` (or `askgit schema --json`) for the full column list, or see [SCHEMA.md](SCHEMA.md) for exact types, semantics, and limits.

## Examples

Pass any query inline with `askgit "..."`, from a file with `askgit -f query.sql`, or over stdin with `askgit - <<'SQL'`.

### Commit activity by month

```sql
SELECT strftime(committed_at, '%Y-%m') AS month,
       count(*) AS commits,
       count(DISTINCT author_email) AS authors
FROM commits
WHERE parent_count < 2
GROUP BY month
ORDER BY month DESC
LIMIT 12;
```

### Net diff between two revisions (including merges)

```sql
SELECT status, path, additions, deletions
FROM diff('HEAD~20', 'HEAD')
ORDER BY coalesce(additions, 0) + coalesce(deletions, 0) DESC, path
LIMIT 20;
```

Inspect the actual added or removed lines between two revisions with `diff_hunks`:

```sql
SELECT path, coalesce(new_line_no, old_line_no) AS line_no, kind, line
FROM diff_hunks('HEAD~5', 'HEAD', path := 'src/')
WHERE kind = '+' AND regexp_matches(line, 'TODO|FIXME', 'i')
ORDER BY path, line_no;
```

### What landed on a branch?

Run with `askgit --rev main..HEAD`:

```sql
SELECT commit_hash, committed_at, author_name, subject
FROM commits
ORDER BY committed_at DESC, commit_hash;
```

### Search commit messages with regex

```sql
SELECT commit_hash, subject, committed_at
FROM commits
WHERE regexp_matches(message, 'workaround|regression|trade.off', 'i')
ORDER BY committed_at DESC, commit_hash
LIMIT 10;
```

### Which files change together most often?

```sql
WITH small_commits AS (
  SELECT commit_hash, path
  FROM changes
  QUALIFY count(*) OVER (PARTITION BY commit_hash) <= 10
)
SELECT path, count(*) AS shared_commits
FROM small_commits
JOIN files USING (path)
WHERE path <> 'src/main.rs'
  AND commit_hash IN (
    SELECT commit_hash FROM small_commits WHERE path = 'src/main.rs'
  )
GROUP BY path
ORDER BY shared_commits DESC, path
LIMIT 10;
```

Capping paths per commit keeps large refactors from skewing results, and joining `files` limits matches to paths still present at the tip.

### Blame a file and join to commit metadata

```sql
SELECT b.line_no, c.author_name, c.committed_at, b.line
FROM blame('src/main.rs') b
JOIN commits c USING (commit_hash)
ORDER BY b.line_no
LIMIT 20;
```

### Inspect a tracked file at any revision

```sql
SELECT path,
       size,
       regexp_extract(content, 'version = "([^"]+)"', 1) AS version
FROM read_file('Cargo.toml', 'v1.0.0');
```

DuckDB's `json` extension is also bundled, so you can query tracked JSON files directly:

```sql
SELECT path,
       json_extract_string(content, '$.name') AS name,
       content->>'$.version' AS version
FROM read_file('package.json', 'HEAD~10');
```

### Search tracked code or historical diffs

```sql
-- Find TODOs in src/ at HEAD
SELECT path, line_no, line
FROM grep('TODO|FIXME', pathspec := 'src/', ignore_case := true)
ORDER BY path, line_no;

-- Find commits that introduced or removed a symbol
SELECT s.commit_hash, c.committed_at, c.author_name, s.path, s.status, c.subject
FROM search_diffs('SETUP_SQL') s
JOIN commits c USING (commit_hash)
ORDER BY c.committed_at DESC;
```

### Run saved queries or pipe from stdin

```sh
askgit -f examples/hot_files.sql
askgit --tsv -f examples/contributors_by_year.sql

askgit --jsonl - <<'SQL'
SELECT count(*) AS commits FROM commits
SQL
```

More ready-to-run queries live in [examples/](examples/) (including first-parent merge walks, annotated tag reports, and per-directory contributor rankings).

## CLI reference

| Flag | Description |
|---|---|
| `-r, --repo PATH` | Local checkout, subdirectory, or bare repository (default `.`, repeatable for multi-repo queries) |
| `--repos-dir DIR` | Discover all immediate Git repositories inside `DIR` for multi-repo queries |
| `--rev REV` | Commit, branch, tag, or two-dot range `A..B` (default `HEAD`) |
| `--all` | Walk commits across all local branches and tags |
| `--since / --after DATE` | Limit commits more recent than `DATE` (pushed down to `git log`) |
| `--until / --before DATE` | Limit commits older than `DATE` (pushed down to `git log`) |
| `--author PATTERN` | Limit commits whose author matches `PATTERN` (pushed down to `git log`) |
| `--first-parent` | Follow only the first parent upon seeing a merge commit |
| `--path PATHSPEC` | Limit history scans to commits touching `PATHSPEC` (repeatable) |
| `--mailmap` | Canonicalize author and committer identities using `.mailmap` |
| `--renames` | Detect file renames (`-M`) in `changes`, `diff`, and `search_diffs` |
| `-f, --file PATH` | Read SQL from a file, or `-` for stdin (positional `-` also reads stdin) |
| `-x, --expanded` | One field per line in vertical record format (useful for wide `SELECT *` queries) |
| `--timeout SECONDS` | Abort the query if it runs longer than `SECONDS` |
| `--json` | JSON envelope with repo path, pinned revision, Arrow column types, and rows |
| `--jsonl` | One compact JSON object per row (NDJSON) |
| `--tsv` | Escaped tab-separated values with a header row |
| `--csv` | RFC 4180 comma-separated values with a header row |
| `--markdown / --md` | GitHub-flavored Markdown pipe table |
| `--no-header` | Omit the header row in `--tsv` and `--csv` output |

Terminal tables automatically fit your terminal width, preview the first and last 20 rows for large results, and dim table borders (respecting `NO_COLOR`). Use `-x` for vertical record view or `--json`/`--tsv`/`--markdown` for full output. Run `askgit` with no arguments (or `askgit repl`) for an interactive SQL prompt (with arrow-key line editing, persistent `~/.askgit_history`, and `.timer on`), `askgit schema [name]` to inspect a table or function, `askgit skill` for built-in LLM/agent usage guidance, `askgit completions <bash|zsh|fish>` for shell completions, or `askgit --help` for a quick cheat sheet. Pass `--repo` multiple times or `--repos-dir DIR` to query across repositories with an automatic leading `repo` column.

## Using `askgit` with coding agents

Instead of chaining brittle `git log` shell pipelines, a coding agent can answer multi-commit questions in a single structured query. Use `--tsv` or `--jsonl` to keep token usage low, or `--json` when column types and pinned revisions matter.

The agent skill is built directly into the binary so an LLM can discover and load usage guidance on demand without installing anything extra:

```sh
askgit skill
```

Or install the bundled agent skill from [skills/askgit/SKILL.md](skills/askgit/SKILL.md):

```sh
npx skills add patrickdevivo/askgit
```

## Development

```sh
cargo fmt --check
cargo test --release --locked
cargo clippy --release --locked --all-targets -- -D warnings
python3 benches/run.py /path/to/repo --rev HEAD
```

See [DESIGN.md](DESIGN.md) for architecture details and [benches/README.md](benches/README.md) for reproducible benchmarks.

## License

MIT. See [LICENSE](LICENSE).
