# Schema

Run `askgit schema --json` for live capabilities. `commits`, `parents`, `trailers` and `changes` share a history selection. `files` lists the tree at its tip. `refs`, `branches`, `tags` and `status` describe the local repository at scan time. `tree`, `diff`, `diff_hunks`, `diff_worktree`, `blame`, `read_file`, `grep` and `search_diffs` are parameterized table functions.

## commits

One row per reachable commit, including empty commits and merges. Default scope is HEAD in the current repository. `--repo PATH` chooses the checkout or bare repository. `--rev REV` sets the tip. `--rev A..B` selects commits reachable from B excluding all those reachable from A. Both endpoints must be explicit. Git resolves revisions to full commit IDs before DuckDB runs. An unborn HEAD has zero rows.

| Column | SQL type | Meaning |
|---|---|---|
| commit_hash | VARCHAR | Full object ID, unique in a scan |
| tree_hash | VARCHAR | Root tree ID, which can repeat across commits |
| parent_count | INTEGER | Visible parent count from Git. A merge has at least two |
| author_name | VARCHAR | Raw author name |
| author_email | VARCHAR | Raw author email |
| authored_at | TIMESTAMP | Author instant expressed in UTC |
| committer_name | VARCHAR | Raw committer name |
| committer_email | VARCHAR | Raw committer email |
| committed_at | TIMESTAMP | Committer instant expressed in UTC |
| subject | VARCHAR | Git's subject line |
| message | VARCHAR | Full Git message including subject and embedded newlines |

Times use UTC by convention so DuckDB can apply date functions without ICU. Git's original offset is not preserved. Identities are raw by default; pass `--mailmap` to canonicalize names and emails via `.mailmap`. Missing history in shallow repositories can appear to be roots. Never infer repository inception solely from a zero parent count in a shallow checkout.

SQL gives no implicit ordering guarantee. Add `ORDER BY committed_at DESC, commit_hash` for reproducible reporting. Timestamps do not establish ancestry. Avoid reading the full message for metadata queries.

## changes

One row per path changed in a non-merge commit. The key is `(commit_hash, path)`. Join to commits with `USING (commit_hash)`. A range selects child commits. A parent may fall outside it.

| Column | SQL type | Meaning |
|---|---|---|
| commit_hash | VARCHAR | Full child commit ID |
| parent_hash | VARCHAR | Full parent commit ID, NULL at a root |
| path | VARCHAR | Exact repository-relative UTF-8 path, including any tabs and newlines |
| status | VARCHAR | A addition, M edit or mode change, D deletion, T type change, R rename (when `--renames` is set) |
| old_hash, new_hash | VARCHAR | Full object IDs, NULL on the absent side |
| old_mode, new_mode | VARCHAR | Octal mode strings, NULL on the absent side |
| additions, deletions | BIGINT | Line counts, NULL when Git reports no numeric count |
| old_path | VARCHAR | Previous path when `--renames` detects a rename, NULL otherwise |

Compare roots with the empty tree. Empty commits have no changes. Moves appear as D and A. Merge-only edits are omitted. Counts describe individual edits and are not the net difference between endpoints. A mode-only change can have two measured zeroes. Shallow checkouts are rejected for this table. A query over commits alone still works there.

`SELECT *` asks for line counts. Selecting just names, modes or status avoids line-diff work. Use a two-dot revision range to bound the walk. An SQL filter on a path is applied after Git traversal.

## files

One tracked leaf per `path` in the committed tree at the pinned tip. For `--rev A..B` this is B, even if A and B are identical. An unborn HEAD gives zero files. Index and working tree changes are excluded. Paths are relative to the repository root even when run from a subdirectory. No blob contents are requested.

| Column | SQL type | Meaning |
|---|---|---|
| path | VARCHAR | Exact repository-relative UTF-8 path, unique in a scan |
| object_hash | VARCHAR | Full blob or submodule commit ID |
| object_type | VARCHAR | blob for ordinary files and symlinks, commit for gitlinks |
| mode | VARCHAR | Octal Git mode such as 100644, 100755, 120000 or 160000 |

Use `changes JOIN files USING (path)` to limit history to paths present at the tip. This includes earlier deletions of a reused path and misses edits under previous names. It says nothing about which lines survive. A join on both `path` and `changes.new_hash = files.object_hash` finds edits with matching content, possibly multiple times.

## refs

One row per local `refs/*` entry enumerated by Git, including remote-tracking refs. Excludes the pseudo-ref HEAD. This is a live list independent of `--rev`. Separate scans can observe concurrent ref updates. A pinned revision does not reconstruct historical branch or tag names.

| Column | SQL type | Meaning |
|---|---|---|
| ref_name | VARCHAR | Full unique name such as refs/heads/main |
| object_hash | VARCHAR | Full direct target ID, including tag objects |
| object_type | VARCHAR | Direct target type such as commit, tag, tree or blob |
| commit_hash | VARCHAR | Full commit ID after following tags, NULL for non-commit targets |

Use `refs LEFT JOIN commits USING (commit_hash)` to retain refs outside the selected history. Multiple names can point to one commit. Joining a tag to a commit identifies its exact target, not the complete set of commits included in a release.

## parents

One ordered edge per `(commit_hash, parent_number)` for reachable commits in `--rev`. Root commits produce zero rows. For `--rev A..B`, a commit's parent may fall outside the selected range. Use `parent_number = 1` for first-parent traversal or recursive CTEs over the commit graph.

| Column | SQL type | Meaning |
|---|---|---|
| commit_hash | VARCHAR | Full child commit ID |
| parent_number | INTEGER | 1-based parent order (1 is first parent) |
| parent_hash | VARCHAR | Full parent commit ID |

## trailers

One row per parsed commit trailer (`Co-authored-by`, `Signed-off-by`, `Reviewed-by`, etc.) across reachable commits in `--rev`. Multi-line trailers are unfolded by Git. Commits without trailers produce zero rows.

| Column | SQL type | Meaning |
|---|---|---|
| commit_hash | VARCHAR | Full commit ID |
| trailer_number | INTEGER | 1-based trailer order within the commit |
| key | VARCHAR | Trailer key |
| value | VARCHAR | Unfolded trailer value |

## branches

One row per local (`refs/heads/*`) and remote-tracking (`refs/remotes/*`) branch at scan time, independent of `--rev`. Excludes symbolic remote HEAD aliases such as `origin/HEAD`. Omitting `ahead`, `behind`, and `track_status` skips Git upstream rev-list tracking work.

| Column | SQL type | Meaning |
|---|---|---|
| name | VARCHAR | Branch name without `refs/heads/` or `refs/remotes/` prefix |
| is_remote | BOOLEAN | `true` for remote-tracking branches, `false` for local branches |
| is_head | BOOLEAN | `true` for the currently checked-out branch |
| commit_hash | VARCHAR | Full tip commit ID |
| upstream | VARCHAR | Configured upstream branch name, NULL if none |
| ahead | INTEGER | Commits ahead of upstream, NULL if no upstream or gone |
| behind | INTEGER | Commits behind upstream, NULL if no upstream or gone |
| track_status | VARCHAR | `up-to-date`, `ahead`, `behind`, `diverged`, `gone`, or NULL if no upstream |

## tags

One row per local `refs/tags/*` entry at scan time, independent of `--rev`. Covers both annotated and lightweight tags. Annotation metadata columns are NULL for lightweight tags. Nested annotated tags are peeled to the final non-tag object.

| Column | SQL type | Meaning |
|---|---|---|
| tag_name | VARCHAR | Short tag name without `refs/tags/` prefix, unique in a scan |
| tag_hash | VARCHAR | Full tag object ID for annotated tags, NULL for lightweight tags |
| target_hash | VARCHAR | Full peeled target object ID |
| target_type | VARCHAR | Peeled target object type (`commit`, `tree`, `blob`) |
| tagger_name | VARCHAR | Tagger name for annotated tags, NULL otherwise |
| tagger_email | VARCHAR | Tagger email without angle brackets, NULL otherwise |
| tagged_at | TIMESTAMP | Tagger instant expressed in UTC, NULL otherwise |
| message | VARCHAR | Full annotation message for annotated tags, NULL otherwise |

## status

One row per path with staged or unstaged changes (or untracked files) in the working tree relative to `HEAD`, excluding ignored files. Requires a working tree (rejected on bare repositories). Paths are relative to the repository root even when run from a subdirectory.

| Column | SQL type | Meaning |
|---|---|---|
| path | VARCHAR | Exact repository-relative UTF-8 path (key) |
| index_status | VARCHAR | Staged index status (`A`, `M`, `D`, `R`, `C`, `T`, `U`), NULL if unstaged or untracked |
| worktree_status | VARCHAR | Unstaged working tree status (`M`, `D`, `T`, `U`, `?` for untracked), NULL if clean |
| staged | BOOLEAN | `true` when `index_status` is non-NULL |
| old_path | VARCHAR | Original path for staged renames or copies, NULL otherwise |

## repos

One row per resolved local repository attached to the current query (one row in single-repo mode, or one row per repository when `--repo` is repeated or `--repos-dir` is used). In multi-repo mode, every table and table function also includes a leading `repo` (`VARCHAR`) column matching `repos.repo`.

| Column | SQL type | Meaning |
|---|---|---|
| repo | VARCHAR | Repository display name (directory basename, disambiguated with `#2`, `#3` if repeated) |
| path | VARCHAR | Canonical repository directory path |
| revision | VARCHAR | Pinned revision or range, NULL for unborn `HEAD` |

## Table functions

`askgit schema --json` lists parameterized Git primitives under `table_functions`.

### tree(rev := NULL)

One tracked leaf per `path` in the committed tree at `rev` (defaulting to the pinned tip of `--rev`). Accepts any commit, branch, tag, or tree revision (including subtrees such as `HEAD:src`). Uses the same columns and `--name-only` projection pushdown as `files`.

| Column | SQL type | Meaning |
|---|---|---|
| path | VARCHAR | Exact repository-relative UTF-8 path (key) |
| object_hash | VARCHAR | Full blob or submodule commit ID |
| object_type | VARCHAR | `blob` or `commit` |
| mode | VARCHAR | Octal Git mode such as `100644`, `100755`, `120000` or `160000` |

### diff(base, head, renames := false)

Net path changes between two resolved trees (`base` to `head`), including changes introduced by merges. Both arguments accept any single commit, branch, tag or tree revision. Moves appear as `D` and `A` by default, or as `R` with `old_path` populated when `renames := true` (or `--renames`). Primary key is `path`. Selecting only `path` skips raw metadata and line diffs.

| Column | SQL type | Meaning |
|---|---|---|
| path | VARCHAR | Exact repository-relative UTF-8 path |
| status | VARCHAR | `A` addition, `M` edit or mode change, `D` deletion, `T` type change, `R` rename |
| old_hash, new_hash | VARCHAR | Full object IDs, NULL on the absent side |
| old_mode, new_mode | VARCHAR | Octal mode strings, NULL on the absent side |
| additions, deletions | BIGINT | Line counts, NULL when Git reports no numeric count |
| old_path | VARCHAR | Previous path when `renames := true` (or `--renames`) detects a rename, NULL otherwise |

### diff_hunks(base, head, path := NULL, renames := false)

Added and deleted lines between two resolved trees (`base` to `head`), optionally filtered to a repository-relative `path` (pathspec). Skips binary files and context lines (`-U0`). When `renames := true` (or `--renames`), renamed files emit only their changed lines under the destination path instead of full deletion and addition.

| Column | SQL type | Meaning |
|---|---|---|
| path | VARCHAR | Exact repository-relative UTF-8 path |
| old_line_no | INTEGER | 1-based line number in `base`, NULL for added lines |
| new_line_no | INTEGER | 1-based line number in `head`, NULL for deleted lines |
| kind | VARCHAR | `'+'` for added line, `'-'` for deleted line |
| hunk_header | VARCHAR | Unified diff hunk header (`@@ -a,b +c,d @@`) |
| line | VARCHAR | Changed line text without leading `+/-` or trailing LF |

### diff_worktree(scope := 'unstaged', path := NULL, renames := false)

Added and deleted lines in the working tree or staging area, optionally filtered by repository-relative `path`. `scope` selects `'unstaged'` (working tree vs index, default), `'staged'` (index vs `HEAD`), or `'all'` (working tree vs `HEAD`). Requires a working tree (rejected on bare repositories). Uses the same columns as `diff_hunks` and skips binary files.

### blame(path, rev := NULL)

One row per line of `path` at `rev` (defaulting to the pinned tip of `--rev`). Returns zero rows for an empty file or unborn HEAD when `rev` is omitted. Fails if `path` does not exist or is not a file. In a shallow clone, Git attributes older lines to boundary commits.

| Column | SQL type | Meaning |
|---|---|---|
| line_no | INTEGER | 1-based line number in the target revision (key) |
| commit_hash | VARCHAR | Full originating commit ID |
| original_line_no | INTEGER | 1-based line number in the originating commit |
| original_path | VARCHAR | Path in the originating commit |
| line | VARCHAR | Line text without trailing LF |

### read_file(path, rev := NULL, max_bytes := 1048576)

One row for a single tracked UTF-8 blob at `rev` (defaulting to the pinned tip of `--rev`). Returns zero rows on unborn HEAD when `rev` is omitted. Rejects missing paths, directories, submodules (gitlinks), invalid UTF-8 blobs and blobs exceeding `max_bytes` (default 1 MiB, hard cap 16 MiB). Selecting only metadata columns (`path`, `object_hash`, `size`) skips reading the blob contents.

| Column | SQL type | Meaning |
|---|---|---|
| path | VARCHAR | Requested repository-relative path (key) |
| object_hash | VARCHAR | Full blob object ID |
| size | BIGINT | Exact blob size in bytes |
| content | VARCHAR | UTF-8 blob contents |

### grep(pattern, rev := NULL, pathspec := NULL, fixed := false, ignore_case := false)

One row per matching line across tracked text files at `rev` (defaulting to the pinned tip of `--rev`). Uses extended regex (`git grep -E`) by default, or literal string matching when `fixed := true`. Skips binary files (`-I`). Optionally scopes matches to `pathspec` (relative to repository root). Returns zero rows on unborn HEAD when `rev` is omitted or when no lines match.

| Column | SQL type | Meaning |
|---|---|---|
| path | VARCHAR | Exact repository-relative UTF-8 path |
| line_no | INTEGER | 1-based matching line number |
| line | VARCHAR | Matching line text without trailing LF |

### search_diffs(pattern, regex := false, ignore_case := false)

Non-merge commit path changes in `--rev` whose diff matches `pattern` (`git log -S` fixed string pickaxe by default, or `git log -G` regex when `regex := true`). Uses the same columns and projection pushdown as `changes`, and rejects shallow clones.

| Column | SQL type | Meaning |
|---|---|---|
| commit_hash | VARCHAR | Full child commit ID |
| parent_hash | VARCHAR | Full parent commit ID, NULL at a root |
| path | VARCHAR | Exact repository-relative UTF-8 path |
| status | VARCHAR | `A` addition, `M` edit or mode change, `D` deletion, `T` type change, `R` rename (when `--renames` is set) |
| old_hash, new_hash | VARCHAR | Full object IDs, NULL on the absent side |
| old_mode, new_mode | VARCHAR | Octal mode strings, NULL on the absent side |
| additions, deletions | BIGINT | Line counts, NULL when Git reports no numeric count |
| old_path | VARCHAR | Previous path when `--renames` detects a rename, NULL otherwise |

## Machine output

- `--json` emits a single object with version 1, the canonical directory supplied as repo, resolved revision or null, columns with Arrow type descriptions, and rows keyed by result name. Alias expressions explicitly. Nulls, booleans and ordinary numbers are JSON primitives. Timestamps are ISO 8601 with a Z suffix. Exact decimals, oversized integers and complex values can be strings.
- `--jsonl` emits one compact JSON object per row (NDJSON) using the same value encoding without the outer envelope.
- `--tsv` emits a header row (omitted with `--no-header`) followed by tab-separated rows, escaping `\`, tabs, CR and LF so every row stays single-line, with NULL rendered as an empty field.
- `--csv` emits RFC 4180 comma-separated values with a header row (omitted with `--no-header`), quoting fields containing commas, quotes or line breaks, with NULL rendered as an empty field.
- `--markdown` (`--md`) emits a GitHub-flavored Markdown pipe table, escaping `|` as `\|` and line breaks as `<br>`, with NULL rendered as an empty cell.

Prefer scalar result columns. Results are never silently truncated. Bound large responses in SQL. On a runtime error discard stdout and check the exit code and stderr.

## Potential future additions

Potential additions include byte budgets and truly streaming result delivery. A file listing should never implicitly read blob contents.
