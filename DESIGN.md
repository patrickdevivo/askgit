# Architecture and scope

The question to test is whether SQL helps an agent answer historical questions more accurately or cheaply than ordinary Git alone. Start with grouping, window functions, message search and bounded history. Simple lookups remain useful controls.

## Current execution path

1. Resolve the local path and pin the revision selection to commit IDs with native Git. The CLI passes argument arrays directly. No shell evaluation, remote clone, lazy fetch or replacement refs.
2. Open embedded DuckDB in memory and register each table function with a per-connection copy of each repository's history selection. All nine Git views (`commits`, `parents`, `trailers`, `changes`, `files`, `refs`, `branches`, `tags`, `status`), the `repos` metadata view, and eight parameterized table functions (`tree`, `diff`, `diff_hunks`, `diff_worktree`, `blame`, `read_file`, `grep`, `search_diffs`) share the scan adapter. When multiple repositories are attached (via repeated `--repo` or `--repos-dir`), views and macros union per-repo scans with a leading `repo` column. History and tree scans use the pinned IDs (or `--all` for all local refs). Ref, branch, tag, and working-tree scans are live. Turn off disk spilling, external access and extension loading, lock the configuration, and pass user SQL (from an argument, `-f FILE`, stdin `-`, or the interactive REPL with persistent history and raw-mode editing) as the argument to DuckDB's single-SELECT query function with an optional `--timeout` interrupt timer.
3. Map the requested columns of each history scan to a Git pretty format and diff options at initialization. One Git log process feeds each history scan. For example, grouping by raw author email requests only %ae (or %aE with `--mailmap`). A count may still request the first column. Multiple scans of the same relation may run Git multiple times.
4. Read delimited fields into a reusable byte buffer, validate UTF-8 and write directly into DuckDB vectors. Newlines inside messages survive. Timestamps arrive as integer epoch seconds. The initial batch is capped at 64 rows and later batches at 1,024. DuckDB controls actual read-ahead. Dropping a scan kills and reaps unfinished Git children.
5. DuckDB computes the result. The Rust binding currently materializes query results before exposing Arrow batches. JSON, JSONL, TSV, CSV and `-x` expanded records write rows incrementally from those batches. Terminal tables fit to TTY width and bound preview buffering to the first and last 20 rows.

## File changes

Git emits a NUL-delimited commit header with the full child and parent IDs. An empty field signals a header. A single separator newline precedes the first diff entry, so the parser can preserve even a leading newline in a filename.

| Requested data | Git log options |
|---|---|
| Commit, parent and path only | --name-only |
| Status, hashes or modes | --raw --no-abbrev |
| Line counts without raw metadata | --numstat |
| Both metadata and line counts | --raw --no-abbrev --numstat |

Git emits all raw records before the line counts for each commit. Only the combined scan queues raw rows, for at most one commit, checking the paths as counts arrive. This can be substantial for a very large single change. Never infer a root from a shallow boundary. Check for a shallow repository before a changes scan and return a clear error. Do not simplify the graph with Git path filters.

## Tree, ref and inspection scans

`files` and `tree(rev := NULL)` use `git ls-tree --full-tree -rz` at the pinned tip or resolved tree, with `--name-only` for path-only scans. Split metadata at the first tab and read paths to NUL. Gitlinks remain leaves. Never request blob sizes or descend into submodules.

`refs`, `branches`, and `tags` use `git for-each-ref` over `refs/`, `refs/heads/ refs/remotes/`, and `refs/tags/` respectively. `branches` skips symbolic remote HEAD aliases via `%(symref)` and omits `%(upstream:track)` unless ahead/behind/track_status columns are projected. `tags` uses NUL-delimited fields followed by a consumed LF so multiline annotation messages survive verbatim, and masks annotation fields to NULL for lightweight tags. Request object types and tag dereferencing only when needed. If Git exposes an intermediate tag, peel its pinned object ID and check the final type. Each scan reads the namespace independently. No atomic snapshot across scans.

`diff(base, head, renames := false)` pins both arguments to tree IDs at bind time and streams `git diff-tree -r -z` using the same adaptive `--name-only` / `--raw --no-abbrev` / `--numstat` parser (with optional `-M` rename detection) as `changes` and `search_diffs`. `diff_hunks(base, head, path := NULL, renames := false)` and `diff_worktree(scope := 'unstaged', path := NULL, renames := false)` share a streaming unified-diff hunk parser (`-p -U0`) run from the repository root, tracking exact old/new hunk line counts so file contents resembling diff headers cannot disrupt parsing. `blame(path, rev := NULL)` resolves the repository root and streams `git -c core.quotePath=false blame --porcelain`, caching per-commit filenames only when `original_path` is projected. `read_file(path, rev := NULL, max_bytes := 1048576)` checks `git --literal-pathspecs ls-tree -z --full-tree -l` to verify the path is a blob within `max_bytes` before calling `git cat-file blob`, skipping the blob read when `content` is not projected. `grep(pattern, rev := NULL, pathspec := NULL, fixed := false, ignore_case := false)` streams `git grep --no-color --no-column --no-heading --no-break --full-name -n -I -z` from the repository root, treating exit code 1 as zero matches.

## Constraints and follow-ups

- Git data stays on disk in the existing repository. No persistent analytical storage. The Git process has its own traversal memory, which can grow with history size. Benchmark the entire invocation.
- Column projection is implemented. SQL predicates run in DuckDB. Use explicit revision bounds (`--rev A..B`) or pushed-down Git history filters (`--since`, `--until`, `--author`, `--first-parent`, `--path`) to reduce Git work on large repositories.
- The input contract is ordinary Git text log output. Invalid UTF-8 fails the scan. Malformed objects with embedded NULs are outside the supported input contract. A query stopped early cannot verify unread commits.
- Local trusted use only. External access restrictions are defense in depth. No promises of isolation for untrusted SQL, repositories or Git configuration. Future work includes byte budgets, structured diagnostics, shallow-history warnings and truly streaming result delivery.
- Keep one small Rust package until there is a demonstrated second consumer for the scanner. No hosted services, model calls, GitHub credentials, daemon or extension installation.
