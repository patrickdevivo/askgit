# AskGit

Query any local Git repository with SQL.

AskGit streams native `git` commands directly into an in-memory DuckDB engine—giving you joins, window functions, regex search, JSON extraction, and structured output across commits, diffs, blame, tags, and tracked files with zero setup.

```sh
askgit "
  SELECT path,
         count(*) AS commits,
         count(DISTINCT author_email) AS authors
  FROM changes
  JOIN files USING (path)
  JOIN commits USING (commit_hash)
  GROUP BY path
  ORDER BY commits DESC
  LIMIT 5"
```

```text
┌─────────────────┬─────────┬─────────┐
│ path            │ commits │ authors │
╞═════════════════╪═════════╪═════════╡
│ src/changes.rs  │ 42      │ 6       │
│ src/main.rs     │ 37      │ 5       │
│ src/output.rs   │ 29      │ 4       │
│ src/snapshot.rs │ 24      │ 4       │
│ src/commits.rs  │ 19      │ 3       │
└─────────────────┴─────────┴─────────┘
```

## Install

Prebuilt binaries for macOS (`arm64`, `x86_64`) and Linux (`x86_64`, `arm64`):

```sh
curl -fsSL https://raw.githubusercontent.com/patrickdevivo/askgit/main/install.sh | sh
```

Or build from source with Cargo (requires Rust 1.88+ and a C++ toolchain):

```sh
cargo install --git https://github.com/patrickdevivo/askgit --locked
```

## Why AskGit?

- **SQL beats `git log | awk | sort | uniq -c`** — Groupings, rankings, time buckets, co-change analysis, and joins across history, files, and blame become a single readable query.
- **Full DuckDB power** — Use CTEs, `QUALIFY`, window functions, `regexp_matches`, date math, and `json_extract_string` on tracked files at any revision.
- **Fast and lazy** — AskGit translates your `SELECT` into the lightest `git` invocation possible. Omit `additions`/`deletions` and Git skips diffing; omit `message` and Git skips commit bodies; add `LIMIT` and the `git` process stops early.
- **Built for terminals, scripts, and agents** — Renders clean tables by default, or switches to `--json`, `--jsonl`, `--tsv`, or `--csv` for pipelines and LLMs.
- **Read-only by design** — Runs directly against any local checkout, subdirectory, or bare repository without writing to it.

## What you can query

| Query | What it gives you |
|---|---|
| `commits` | Commit hashes, authors, committers, UTC timestamps, subjects, and full messages |
| `changes` | Files touched per non-merge commit, with optional status, hashes, modes, and line counts |
| `files` | Tracked files in the committed tree at the selected revision |
| `parents` | Ordered parent edges for walking merges and first-parent history |
| `refs` | Local branches, remotes, and tags with resolved commit targets |
| `tags` | Lightweight and annotated tags with tagger metadata and messages |
| `diff(base, head)` | Net file changes and line counts between any two revisions, including merges |
| `blame(path, [rev])` | Line-by-line authorship for any tracked file at any revision |
| `read_file(path, [rev])` | Contents and byte size of any tracked UTF-8 file at any revision |

Run `askgit schema` (or `askgit schema --json`) for the full column list, or see [SCHEMA.md](SCHEMA.md) for exact types, semantics, and limits.

## Examples

### Commit activity by month

```sh
askgit "
  SELECT strftime(committed_at, '%Y-%m') AS month,
         count(*) AS commits,
         count(DISTINCT author_email) AS authors
  FROM commits
  WHERE parent_count < 2
  GROUP BY month
  ORDER BY month DESC
  LIMIT 12"
```

### Net diff between two revisions (including merges)

```sh
askgit --tsv "
  SELECT status, path, additions, deletions
  FROM diff('HEAD~20', 'HEAD')
  ORDER BY coalesce(additions, 0) + coalesce(deletions, 0) DESC, path
  LIMIT 20"
```

### What landed on a branch?

```sh
askgit --rev main..HEAD --tsv "
  SELECT commit_hash, committed_at, author_name, subject
  FROM commits
  ORDER BY committed_at DESC, commit_hash"
```

### Search commit messages with regex

```sh
askgit --json "
  SELECT commit_hash, subject, committed_at
  FROM commits
  WHERE regexp_matches(message, 'workaround|regression|trade.off', 'i')
  ORDER BY committed_at DESC, commit_hash
  LIMIT 10"
```

### Which files change together most often?

```sh
askgit --json "
  WITH small_commits AS (
    SELECT commit_hash, path
    FROM changes
    QUALIFY count(*) OVER (PARTITION BY commit_hash) <= 10
  )
  SELECT path, count(*) AS shared_commits
  FROM small_commits
  JOIN files USING (path)
  WHERE path <> 'src/main.rs'
    AND commit_hash IN (SELECT commit_hash FROM small_commits WHERE path = 'src/main.rs')
  GROUP BY path
  ORDER BY shared_commits DESC, path
  LIMIT 10"
```

Capping paths per commit keeps large refactors from skewing results, and joining `files` limits matches to paths still present at the tip.

### Blame a file and join to commit metadata

```sh
askgit --jsonl "
  SELECT b.line_no, c.author_name, c.committed_at, b.line
  FROM blame('src/main.rs') b
  JOIN commits c USING (commit_hash)
  ORDER BY b.line_no
  LIMIT 20"
```

### Query a tracked JSON file at any revision

```sh
askgit "
  SELECT path, size, json_extract_string(content, '$.version') AS version
  FROM read_file('package.json', 'HEAD~10')"
```

### Run saved queries or pipe from stdin

```sh
askgit -f examples/hot_files.sql
askgit --tsv -f examples/contributors_by_year.sql
echo "SELECT count(*) AS commits FROM commits" | askgit --jsonl -
```

More ready-to-run queries live in [examples/](examples/) (including first-parent merge walks, annotated tag reports, and per-directory contributor rankings).

## CLI reference

| Flag | Description |
|---|---|
| `-r, --repo PATH` | Local checkout, subdirectory, or bare repository (default `.`) |
| `--rev REV` | Commit, branch, tag, or two-dot range `A..B` (default `HEAD`) |
| `-f, --file PATH` | Read SQL from a file, or `-` for stdin (positional `-` also reads stdin) |
| `--json` | JSON envelope with repo path, pinned revision, Arrow column types, and rows |
| `--jsonl` | One compact JSON object per row (NDJSON) |
| `--tsv` | Escaped tab-separated values with a header row |
| `--csv` | RFC 4180 comma-separated values with a header row |

Run `askgit --help` for a compact cheat sheet of all tables, functions, and columns.

## Using AskGit with coding agents

Instead of chaining brittle `git log` shell pipelines, a coding agent can answer multi-commit questions in a single structured query—with `--tsv` or `--jsonl` to keep token usage low, or `--json` when column types and pinned revisions matter.

Install the bundled agent skill from [skills/askgit/SKILL.md](skills/askgit/SKILL.md):

```sh
npx skills add patrickdevivo/askgit
```

AskGit is a local developer tool intended for trusted repositories. DuckDB external access, disk spilling, and extension autoloading are disabled, and queries execute inside DuckDB's single-`SELECT` `query(?)` function.

## Development

```sh
cargo fmt --check
cargo test --release --locked
cargo clippy --release --locked --all-targets -- -D warnings
python3 benches/run.py /path/to/repo --rev HEAD
```

See [DESIGN.md](DESIGN.md) for architecture details and [benches/README.md](benches/README.md) for reproducible benchmarks.

## License

MIT — see [LICENSE](LICENSE).
