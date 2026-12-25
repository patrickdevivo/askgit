//! Stream non-merge edits and two-tree diffs. Git writes raw metadata before numstat.
use crate::{
    git::{GitStream, History, git},
    table::{Column, Scan, Schema, Type},
};
use anyhow::{Context, Result, ensure};
use duckdb::{
    core::{FlatVector, Inserter, LogicalTypeHandle, LogicalTypeId},
    vtab::BindInfo,
};
use std::collections::VecDeque;

#[derive(Clone, Copy)]
enum Field {
    Commit,
    Parent,
    Path,
    Status,
    OldHash,
    NewHash,
    OldMode,
    NewMode,
    Additions,
    Deletions,
    OldPath,
    RowId,
}

macro_rules! fields {
    ($(($id:ident,$name:literal,$ty:ident,$nullable:literal,$desc:literal)),+ $(,)?) => {
        const FIELDS:&[Field]=&[$(Field::$id),+];
        const COLUMNS:&[Column]=&[$(Column{name:$name,ty:Type::$ty,nullable:$nullable,description:$desc}),+];
    }
}
fields![
    (
        Commit,
        "commit_hash",
        Text,
        false,
        "Join to commits using commit_hash"
    ),
    (Parent, "parent_hash", Text, true, "Parent, NULL for a root"),
    (Path, "path", Text, false, "Exact repository-relative path"),
    (
        Status,
        "status",
        Text,
        false,
        "A added, D deleted, M modified, T type changed, R renamed"
    ),
    (
        OldHash,
        "old_hash",
        Text,
        true,
        "Previous object ID, NULL for additions"
    ),
    (
        NewHash,
        "new_hash",
        Text,
        true,
        "New object ID, NULL for deletions"
    ),
    (
        OldMode,
        "old_mode",
        Text,
        true,
        "Previous octal mode, NULL for additions"
    ),
    (
        NewMode,
        "new_mode",
        Text,
        true,
        "New octal mode, NULL for deletions"
    ),
    (
        Additions,
        "additions",
        Bigint,
        true,
        "Added lines. Computes a diff. NULL for binary data"
    ),
    (
        Deletions,
        "deletions",
        Bigint,
        true,
        "Deleted lines. Computes a diff. NULL for binary data"
    ),
    (
        OldPath,
        "old_path",
        Text,
        true,
        "Previous path when rename detection is enabled, NULL otherwise"
    ),
];

#[derive(Default)]
struct Plan {
    raw: bool,
    stats: bool,
    renames: bool,
}
impl Plan {
    fn for_fields(fields: &[Field], renames: bool) -> Self {
        use Field::*;
        Self {
            raw: fields
                .iter()
                .any(|f| matches!(f, Status | OldHash | NewHash | OldMode | NewMode | OldPath)),
            stats: fields.iter().any(|f| matches!(f, Additions | Deletions)),
            renames,
        }
    }
    fn diff_flags(&self, flags: &mut Vec<&'static str>) {
        if self.renames {
            flags.push("-M");
        } else {
            flags.push("--no-renames");
        }
        flags.extend([
            "--no-relative",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
        ]);
        if self.raw {
            flags.extend(["--raw", "--no-abbrev"]);
        }
        if self.stats {
            flags.push("--numstat");
        }
        if !self.raw && !self.stats {
            flags.push("--name-only");
        }
    }
    fn flags(&self) -> Vec<&'static str> {
        let mut flags = vec!["--no-merges", "--root"];
        self.diff_flags(&mut flags);
        flags
    }
    fn diff_tree_flags(&self) -> Vec<&'static str> {
        let mut flags = vec!["diff-tree", "-r", "-z"];
        self.diff_flags(&mut flags);
        flags
    }
}

#[derive(Default)]
struct Change {
    path: String,
    old_path: String,
    status: &'static str,
    old_hash: String,
    new_hash: String,
    old_mode: String,
    new_mode: String,
    additions: Option<i64>,
    deletions: Option<i64>,
}

impl Change {
    fn reset(&mut self) {
        self.path.clear();
        self.old_path.clear();
        self.status = "";
        self.old_hash.clear();
        self.new_hash.clear();
        self.old_mode.clear();
        self.new_mode.clear();
        self.additions = None;
        self.deletions = None;
    }

    fn set_raw(&mut self, spec: &str) -> Result<()> {
        self.reset();
        let mut fields = spec.split(' ');
        let (Some(old_mode), Some(new_mode), Some(old), Some(new), Some(status), None) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            anyhow::bail!("invalid Git raw diff record")
        };
        self.status = match status {
            "A" => "A",
            "D" => "D",
            "M" => "M",
            "T" => "T",
            s if s.starts_with('R') => "R",
            _ => anyhow::bail!("unexpected change status: {status}"),
        };
        if old_mode != "000000" {
            self.old_mode.push_str(old_mode);
            self.old_hash.push_str(old);
        }
        if new_mode != "000000" {
            self.new_mode.push_str(new_mode);
            self.new_hash.push_str(new);
        }
        Ok(())
    }

    fn read_raw_paths(&mut self, stream: &mut GitStream) -> Result<()> {
        if self.status == "R" {
            self.old_path
                .push_str(stream.next_field()?.context("missing raw old path")?);
        }
        self.path
            .push_str(stream.next_field()?.context("missing raw path")?);
        Ok(())
    }

    fn set_stats(&mut self, record: &str, stream: &mut GitStream) -> Result<()> {
        let mut parts = record.splitn(3, '\t');
        let (Some(a), Some(d), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            anyhow::bail!("invalid Git numstat record")
        };
        let counts = if (a, d) != ("-", "-") {
            Some((a.parse()?, d.parse()?))
        } else {
            None
        };
        if path.is_empty() {
            // In -z --numstat, renames emit an empty path followed by old_path\0new_path\0.
            let old = stream
                .next_field()?
                .context("missing numstat old path")?
                .to_owned();
            let new = stream.next_field()?.context("missing numstat new path")?;
            if self.path.is_empty() {
                self.old_path = old;
                self.path.push_str(new);
            } else {
                ensure!(
                    new == self.path && old == self.old_path,
                    "raw and numstat paths differ"
                );
            }
        } else {
            if self.path.is_empty() {
                self.path.push_str(path);
            }
            ensure!(path == self.path, "raw and numstat paths differ");
        }
        if let Some((add, del)) = counts {
            self.additions = Some(add);
            self.deletions = Some(del);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Parser {
    commit: String,
    parent: String,
    first: bool,
    scratch: Change,
    pending: VecDeque<Change>,
    plan: Plan,
}

impl Parser {
    fn next(&mut self, log: &mut GitStream) -> Result<bool> {
        loop {
            let Some(record) = log.next_field()? else {
                ensure!(self.pending.is_empty(), "missing line counts at EOF");
                return Ok(false);
            };
            // An empty NUL-delimited field introduces a commit. Empty paths are impossible.
            if record.is_empty() {
                ensure!(
                    self.pending.is_empty(),
                    "missing line counts before next commit"
                );
                let header = log.next_field()?.context("missing changes header")?;
                let (hash, parent) = header.split_once(' ').context("invalid changes header")?;
                hash.clone_into(&mut self.commit);
                parent.clone_into(&mut self.parent);
                self.first = true;
                continue;
            }
            // Git places exactly one LF between the commit header and the first diff.
            // Preserve embedded and leading newlines in actual names.
            let record = if std::mem::take(&mut self.first) {
                record
                    .strip_prefix('\n')
                    .context("missing diff separator")?
            } else {
                record
            };
            if self.plan.raw
                && let Some(meta) = record.strip_prefix(':')
            {
                if !self.plan.stats {
                    self.scratch.set_raw(meta)?;
                    self.scratch.read_raw_paths(log)?;
                    return Ok(true);
                }
                let mut change = Change::default();
                change.set_raw(meta)?;
                change.read_raw_paths(log)?;
                self.pending.push_back(change);
                continue;
            }
            if self.plan.raw {
                self.scratch = self.pending.pop_front().context("unmatched numstat row")?;
            } else {
                self.scratch.reset();
            }
            if self.plan.stats {
                let record = record.to_owned();
                self.scratch.set_stats(&record, log)?;
            } else {
                self.scratch.path.push_str(record);
            }
            return Ok(true);
        }
    }
}

pub struct Changes {
    columns: Vec<Field>,
    log: Option<GitStream>,
    parser: Parser,
    offset: i64,
}

fn write_change_row(
    columns: &[Field],
    vectors: &mut [FlatVector],
    row: usize,
    commit: &str,
    parent: &str,
    change: &Change,
    offset: i64,
) {
    use Field::*;
    for (field, v) in columns.iter().zip(vectors) {
        let text = match field {
            Commit => Some(commit),
            Parent => (!parent.is_empty()).then_some(parent),
            Path => Some(change.path.as_str()),
            Status => Some(change.status),
            OldHash => (!change.old_hash.is_empty()).then_some(change.old_hash.as_str()),
            NewHash => (!change.new_hash.is_empty()).then_some(change.new_hash.as_str()),
            OldMode => (!change.old_mode.is_empty()).then_some(change.old_mode.as_str()),
            NewMode => (!change.new_mode.is_empty()).then_some(change.new_mode.as_str()),
            OldPath => (!change.old_path.is_empty()).then_some(change.old_path.as_str()),
            Additions | Deletions | RowId => {
                let n = match field {
                    Additions => change.additions,
                    Deletions => change.deletions,
                    _ => Some(offset),
                };
                if let Some(value) = n {
                    v.as_mut_slice::<i64>()[row] = value;
                } else {
                    v.set_null(row);
                }
                continue;
            }
        };
        if let Some(value) = text {
            v.insert(row, value);
        } else {
            v.set_null(row);
        }
    }
}

impl Scan for Changes {
    const SCHEMA: &'static Schema = &Schema {
        name: "changes",
        signature: None,
        key: &["commit_hash", "path"],
        columns: COLUMNS,
        scope: "One row per changed path per non-merge commit in --rev. Roots included. Moves are D and A. Requires full history.",
    };
    type Args = ();
    fn bind(_: &BindInfo, _: &History) -> Result<()> {
        Ok(())
    }
    fn open(history: &History, _: &(), ids: Vec<u64>) -> Result<Self> {
        history.check_complete()?;
        let columns = ids
            .into_iter()
            .map(|id| {
                if id == u64::MAX {
                    Ok(Field::RowId)
                } else {
                    FIELDS
                        .get(id as usize)
                        .copied()
                        .context("invalid changes projection")
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let plan = Plan::for_fields(&columns, history.renames);
        let log = history.scan("%x00%H %P", &plan.flags())?;
        Ok(Self {
            columns,
            log,
            parser: Parser {
                plan,
                ..Parser::default()
            },
            offset: 0,
        })
    }
    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        let Some(log) = &mut self.log else {
            return Ok(0);
        };
        for row in 0..limit {
            if !self.parser.next(log)? {
                return Ok(row);
            }
            write_change_row(
                &self.columns,
                vectors,
                row,
                &self.parser.commit,
                &self.parser.parent,
                &self.parser.scratch,
                self.offset,
            );
            self.offset += 1;
        }
        Ok(limit)
    }
}

pub struct DiffArgs {
    base: String,
    head: String,
    renames: bool,
}

pub struct Diff {
    columns: Vec<Field>,
    stream: GitStream,
    plan: Plan,
    scratch: Change,
    pending: VecDeque<Change>,
    offset: i64,
}

impl Diff {
    fn next_change(&mut self) -> Result<bool> {
        loop {
            let Some(record) = self.stream.next_field()? else {
                ensure!(self.pending.is_empty(), "missing line counts at EOF");
                return Ok(false);
            };
            if self.plan.raw
                && let Some(meta) = record.strip_prefix(':')
            {
                if !self.plan.stats {
                    self.scratch.set_raw(meta)?;
                    self.scratch.read_raw_paths(&mut self.stream)?;
                    return Ok(true);
                }
                let mut change = Change::default();
                change.set_raw(meta)?;
                change.read_raw_paths(&mut self.stream)?;
                self.pending.push_back(change);
                continue;
            }
            if self.plan.raw {
                self.scratch = self.pending.pop_front().context("unmatched numstat row")?;
            } else {
                self.scratch.reset();
            }
            if self.plan.stats {
                let record = record.to_owned();
                self.scratch.set_stats(&record, &mut self.stream)?;
            } else {
                self.scratch.path.push_str(record);
            }
            return Ok(true);
        }
    }
}

impl Scan for Diff {
    const SCHEMA: &'static Schema = &Schema {
        name: "diff",
        signature: Some("diff(base, head, renames := false)"),
        key: &["path"],
        columns: &[
            COLUMNS[2],
            COLUMNS[3],
            COLUMNS[4],
            COLUMNS[5],
            COLUMNS[6],
            COLUMNS[7],
            COLUMNS[8],
            COLUMNS[9],
            COLUMNS[10],
        ],
        scope: "Net path changes between two resolved trees (base to head), including merge changes. Moves are D and A unless renames := true (or --renames).",
    };
    type Args = DiffArgs;
    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Bigint.into(),
        ])
    }
    fn bind(info: &BindInfo, history: &History) -> Result<Self::Args> {
        let base = info.get_parameter(0).to_string();
        let head = info.get_parameter(1).to_string();
        let renames = info.get_parameter(2).to_int64() != 0;
        Ok(DiffArgs {
            base: history.resolve_tree(&base)?,
            head: history.resolve_tree(&head)?,
            renames,
        })
    }
    fn open(history: &History, args: &Self::Args, ids: Vec<u64>) -> Result<Self> {
        let diff_fields = &FIELDS[2..];
        let columns = ids
            .into_iter()
            .map(|id| {
                if id == u64::MAX {
                    Ok(Field::RowId)
                } else {
                    diff_fields
                        .get(id as usize)
                        .copied()
                        .context("invalid diff projection")
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let plan = Plan::for_fields(&columns, args.renames || history.renames);
        let mut cmd = git(&history.repo);
        cmd.args(plan.diff_tree_flags())
            .args([args.base.as_str(), args.head.as_str(), "--"]);
        Ok(Self {
            columns,
            stream: GitStream::start(&mut cmd, "diff-tree", 0)?,
            plan,
            scratch: Change::default(),
            pending: VecDeque::new(),
            offset: 0,
        })
    }
    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        for row in 0..limit {
            if !self.next_change()? {
                return Ok(row);
            }
            write_change_row(
                &self.columns,
                vectors,
                row,
                "",
                "",
                &self.scratch,
                self.offset,
            );
            self.offset += 1;
        }
        Ok(limit)
    }
}

pub struct SearchDiffsArgs {
    pattern: String,
    regex: bool,
    ignore_case: bool,
}

pub struct SearchDiffs {
    columns: Vec<Field>,
    log: Option<GitStream>,
    parser: Parser,
    offset: i64,
}

impl Scan for SearchDiffs {
    const SCHEMA: &'static Schema = &Schema {
        name: "search_diffs",
        signature: Some("search_diffs(pattern, regex := false, ignore_case := false)"),
        key: &["commit_hash", "path"],
        columns: COLUMNS,
        scope: "Non-merge commit path changes in --rev whose diff matches pattern (-S fixed string, or -G regex when regex := true). Requires full history.",
    };
    type Args = SearchDiffsArgs;

    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Bigint.into(),
            LogicalTypeId::Bigint.into(),
        ])
    }

    fn bind(info: &BindInfo, _: &History) -> Result<Self::Args> {
        let pattern = info.get_parameter(0).to_string();
        ensure!(
            !pattern.is_empty() && !pattern.contains('\0'),
            "expected a non-empty search pattern"
        );
        let regex = info.get_parameter(1).to_int64() != 0;
        let ignore_case = info.get_parameter(2).to_int64() != 0;
        Ok(SearchDiffsArgs {
            pattern,
            regex,
            ignore_case,
        })
    }

    fn open(history: &History, args: &Self::Args, ids: Vec<u64>) -> Result<Self> {
        history.check_complete()?;
        let columns = ids
            .into_iter()
            .map(|id| {
                if id == u64::MAX {
                    Ok(Field::RowId)
                } else {
                    FIELDS
                        .get(id as usize)
                        .copied()
                        .context("invalid search_diffs projection")
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let plan = Plan::for_fields(&columns, history.renames);
        let pickaxe = if args.regex {
            format!("-G{}", args.pattern)
        } else {
            format!("-S{}", args.pattern)
        };
        let mut flags: Vec<&str> = plan.flags();
        if args.ignore_case {
            flags.push("--regexp-ignore-case");
        }
        flags.push(&pickaxe);
        let log = history.scan("%x00%H %P", &flags)?;
        Ok(Self {
            columns,
            log,
            parser: Parser {
                plan,
                ..Parser::default()
            },
            offset: 0,
        })
    }

    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        let Some(log) = &mut self.log else {
            return Ok(0);
        };
        for row in 0..limit {
            if !self.parser.next(log)? {
                return Ok(row);
            }
            write_change_row(
                &self.columns,
                vectors,
                row,
                &self.parser.commit,
                &self.parser.parent,
                &self.parser.scratch,
                self.offset,
            );
            self.offset += 1;
        }
        Ok(limit)
    }
}

fn parse_diff_path(raw: &str, prefix: &str) -> Result<Option<String>> {
    if raw == "/dev/null" {
        return Ok(None);
    }
    // Unified diffs append a trailing tab on unquoted paths containing spaces.
    let cleaned = if raw.starts_with('"') {
        raw
    } else {
        raw.strip_suffix('\t').unwrap_or(raw)
    };
    let unquoted = crate::inspect::unquote_git_path(cleaned)?;
    let stripped = unquoted.strip_prefix(prefix).unwrap_or(&unquoted);
    Ok(Some(stripped.to_owned()))
}

fn parse_hunk_range(token: &str) -> Result<(i32, usize)> {
    match token.split_once(',') {
        Some((start, count)) => Ok((start.parse()?, count.parse()?)),
        None => Ok((token.parse()?, 1)),
    }
}

fn parse_hunk_header(line: &str) -> Result<(i32, usize, i32, usize)> {
    let rest = line.strip_prefix("@@ ").context("invalid hunk header")?;
    let (ranges, _) = rest.split_once(" @@").context("missing closing @@")?;
    let mut parts = ranges.split_ascii_whitespace();
    let old_tok = parts
        .next()
        .and_then(|s| s.strip_prefix('-'))
        .context("missing old hunk range")?;
    let new_tok = parts
        .next()
        .and_then(|s| s.strip_prefix('+'))
        .context("missing new hunk range")?;
    let (os, oc) = parse_hunk_range(old_tok)?;
    let (ns, nc) = parse_hunk_range(new_tok)?;
    Ok((os, oc, ns, nc))
}

const HUNK_COLUMNS: &[Column] = &[
    Column {
        name: "path",
        ty: Type::Text,
        nullable: false,
        description: "Exact repository-relative path",
    },
    Column {
        name: "old_line_no",
        ty: Type::Integer,
        nullable: true,
        description: "1-based line number in base, NULL for added lines",
    },
    Column {
        name: "new_line_no",
        ty: Type::Integer,
        nullable: true,
        description: "1-based line number in head, NULL for deleted lines",
    },
    Column {
        name: "kind",
        ty: Type::Text,
        nullable: false,
        description: "'+' for added line, '-' for deleted line",
    },
    Column {
        name: "hunk_header",
        ty: Type::Text,
        nullable: false,
        description: "Unified diff hunk header (@@ -a,b +c,d @@)",
    },
    Column {
        name: "line",
        ty: Type::Text,
        nullable: false,
        description: "Changed line text without leading +/- or trailing LF",
    },
];

struct HunkReader {
    ids: Vec<u64>,
    stream: GitStream,
    old_path: Option<String>,
    cur_path: String,
    hunk_header: String,
    old_line: i32,
    new_line: i32,
    old_rem: usize,
    new_rem: usize,
    offset: i64,
}

impl HunkReader {
    fn new(ids: Vec<u64>, stream: GitStream) -> Self {
        Self {
            ids,
            stream,
            old_path: None,
            cur_path: String::new(),
            hunk_header: String::new(),
            old_line: 0,
            new_line: 0,
            old_rem: 0,
            new_rem: 0,
            offset: 0,
        }
    }

    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        for row in 0..limit {
            loop {
                let Some(entry) = self.stream.next_field()? else {
                    return Ok(row);
                };
                if self.old_rem > 0 || self.new_rem > 0 {
                    if entry.starts_with('\\') {
                        continue;
                    }
                    if let Some(text) = entry.strip_prefix('-')
                        && self.old_rem > 0
                    {
                        let old_no = self.old_line;
                        self.old_line += 1;
                        self.old_rem -= 1;
                        for (&id, v) in self.ids.iter().zip(&mut *vectors) {
                            match id {
                                0 => v.insert(row, self.cur_path.as_str()),
                                1 => v.as_mut_slice::<i32>()[row] = old_no,
                                2 => v.set_null(row),
                                3 => v.insert(row, "-"),
                                4 => v.insert(row, self.hunk_header.as_str()),
                                5 => v.insert(row, text),
                                u64::MAX => v.as_mut_slice::<i64>()[row] = self.offset,
                                _ => anyhow::bail!("invalid diff_hunks projection"),
                            }
                        }
                        self.offset += 1;
                        break;
                    }
                    if let Some(text) = entry.strip_prefix('+')
                        && self.new_rem > 0
                    {
                        let new_no = self.new_line;
                        self.new_line += 1;
                        self.new_rem -= 1;
                        for (&id, v) in self.ids.iter().zip(&mut *vectors) {
                            match id {
                                0 => v.insert(row, self.cur_path.as_str()),
                                1 => v.set_null(row),
                                2 => v.as_mut_slice::<i32>()[row] = new_no,
                                3 => v.insert(row, "+"),
                                4 => v.insert(row, self.hunk_header.as_str()),
                                5 => v.insert(row, text),
                                u64::MAX => v.as_mut_slice::<i64>()[row] = self.offset,
                                _ => anyhow::bail!("invalid diff_hunks projection"),
                            }
                        }
                        self.offset += 1;
                        break;
                    }
                    if entry.starts_with(' ') && self.old_rem > 0 && self.new_rem > 0 {
                        self.old_line += 1;
                        self.new_line += 1;
                        self.old_rem -= 1;
                        self.new_rem -= 1;
                        continue;
                    }
                }
                if entry.starts_with("diff --git ") {
                    self.old_path = None;
                    self.cur_path.clear();
                } else if let Some(raw) = entry.strip_prefix("--- ") {
                    self.old_path = parse_diff_path(raw, "a/")?;
                } else if let Some(raw) = entry.strip_prefix("+++ ") {
                    let new_p = parse_diff_path(raw, "b/")?;
                    self.cur_path = new_p.or_else(|| self.old_path.clone()).unwrap_or_default();
                } else if entry.starts_with("@@ -") {
                    let (os, oc, ns, nc) = parse_hunk_header(entry)?;
                    self.old_line = os;
                    self.old_rem = oc;
                    self.new_line = ns;
                    self.new_rem = nc;
                    entry.clone_into(&mut self.hunk_header);
                }
            }
        }
        Ok(limit)
    }
}

pub struct DiffHunksArgs {
    base: String,
    head: String,
    path: Option<String>,
    renames: bool,
}

pub struct DiffHunks {
    reader: HunkReader,
}

impl Scan for DiffHunks {
    const SCHEMA: &'static Schema = &Schema {
        name: "diff_hunks",
        signature: Some("diff_hunks(base, head, path := NULL, renames := false)"),
        key: &["path", "old_line_no", "new_line_no"],
        scope: "Added and deleted lines between two resolved trees (base to head), optionally filtered by pathspec. Skips binary files.",
        columns: HUNK_COLUMNS,
    };
    type Args = DiffHunksArgs;

    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Bigint.into(),
        ])
    }

    fn bind(info: &BindInfo, history: &History) -> Result<Self::Args> {
        let base = history.resolve_tree(&info.get_parameter(0).to_string())?;
        let head = history.resolve_tree(&info.get_parameter(1).to_string())?;
        let raw_path = info.get_parameter(2).to_string();
        ensure!(!raw_path.contains('\0'), "pathspec contains a NUL byte");
        let path = (!raw_path.is_empty()).then_some(raw_path);
        let renames = info.get_parameter(3).to_int64() != 0;
        Ok(DiffHunksArgs {
            base,
            head,
            path,
            renames,
        })
    }

    fn open(history: &History, args: &Self::Args, ids: Vec<u64>) -> Result<Self> {
        for &id in &ids {
            ensure!(id == u64::MAX || id < 6, "invalid diff_hunks projection");
        }
        let root = history.work_root()?;
        let mut cmd = git(&root);
        cmd.args([
            "-c",
            "core.quotePath=false",
            "diff-tree",
            "-r",
            "-p",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ]);
        if args.renames || history.renames {
            cmd.arg("-M");
        } else {
            cmd.arg("--no-renames");
        }
        cmd.args([args.base.as_str(), args.head.as_str(), "--"]);
        if let Some(p) = &args.path {
            cmd.arg(p);
        }
        Ok(Self {
            reader: HunkReader::new(ids, GitStream::start(&mut cmd, "diff-tree", b'\n')?),
        })
    }

    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        self.reader.fill(vectors, limit)
    }
}

#[derive(Clone, Copy)]
enum WorktreeScope {
    Unstaged,
    Staged,
    All,
}

pub struct DiffWorktreeArgs {
    scope: WorktreeScope,
    path: Option<String>,
    renames: bool,
}

pub struct DiffWorktree {
    reader: HunkReader,
}

impl Scan for DiffWorktree {
    const SCHEMA: &'static Schema = &Schema {
        name: "diff_worktree",
        signature: Some("diff_worktree(scope := 'unstaged', path := NULL, renames := false)"),
        key: &["path", "old_line_no", "new_line_no"],
        scope: "Added and deleted lines in the working tree or index ('unstaged', 'staged', or 'all'). Requires a working tree. Skips binary files.",
        columns: HUNK_COLUMNS,
    };
    type Args = DiffWorktreeArgs;

    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Bigint.into(),
        ])
    }

    fn bind(info: &BindInfo, _: &History) -> Result<Self::Args> {
        let raw_scope = info.get_parameter(0).to_string();
        let scope = match raw_scope.as_str() {
            "" | "unstaged" => WorktreeScope::Unstaged,
            "staged" => WorktreeScope::Staged,
            "all" => WorktreeScope::All,
            other => anyhow::bail!(
                "invalid diff_worktree scope {other:?} (expected 'unstaged', 'staged', or 'all')"
            ),
        };
        let raw_path = info.get_parameter(1).to_string();
        ensure!(!raw_path.contains('\0'), "pathspec contains a NUL byte");
        let path = (!raw_path.is_empty()).then_some(raw_path);
        let renames = info.get_parameter(2).to_int64() != 0;
        Ok(DiffWorktreeArgs {
            scope,
            path,
            renames,
        })
    }

    fn open(history: &History, args: &Self::Args, ids: Vec<u64>) -> Result<Self> {
        for &id in &ids {
            ensure!(id == u64::MAX || id < 6, "invalid diff_worktree projection");
        }
        ensure!(
            !history.is_bare()?,
            "diff_worktree requires a working tree (bare repository has no working tree)"
        );
        let root = history.work_root()?;
        let mut cmd = git(&root);
        cmd.args([
            "-c",
            "core.quotePath=false",
            "diff",
            "-p",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ]);
        if args.renames || history.renames {
            cmd.arg("-M");
        } else {
            cmd.arg("--no-renames");
        }
        match args.scope {
            WorktreeScope::Unstaged => {}
            WorktreeScope::Staged => {
                cmd.arg("--cached");
            }
            WorktreeScope::All => {
                if history.tip().is_some() {
                    cmd.arg("HEAD");
                } else {
                    let out = git(&root)
                        .args(["hash-object", "-t", "tree", "/dev/null"])
                        .output()?;
                    ensure!(out.status.success(), "cannot compute empty tree ID");
                    let empty_tree = std::str::from_utf8(&out.stdout)?.trim().to_owned();
                    cmd.arg(empty_tree);
                }
            }
        }
        cmd.arg("--");
        if let Some(p) = &args.path {
            cmd.arg(p);
        }
        Ok(Self {
            reader: HunkReader::new(ids, GitStream::start(&mut cmd, "diff", b'\n')?),
        })
    }

    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        self.reader.fill(vectors, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plan_only_requests_necessary_work() {
        use Field::*;
        let flags = |fields: &[Field], renames: bool| Plan::for_fields(fields, renames).flags();
        assert!(flags(&[Commit, Path], false).contains(&"--name-only"));
        assert!(flags(&[Commit, Path], false).contains(&"--no-renames"));
        assert!(flags(&[Commit, Path], true).contains(&"-M"));
        assert!(!flags(&[Commit, Path], false).contains(&"--numstat"));
        assert!(flags(&[OldHash], false).contains(&"--raw"));
        assert!(flags(&[OldPath], true).contains(&"--raw"));
        assert!(!flags(&[Status], false).contains(&"--numstat"));
        assert!(!flags(&[Additions], false).contains(&"--raw"));
        assert!(flags(&[Deletions, NewMode], false).contains(&"--numstat"));
        assert!(flags(&[Deletions, NewMode], false).contains(&"--raw"));
    }

    #[test]
    fn parses_diff_hunk_headers_and_paths() {
        let h = parse_hunk_header("@@ -10,3 +12,4 @@ fn demo()").unwrap();
        assert_eq!(h, (10, 3, 12, 4));
        assert_eq!(parse_hunk_header("@@ -0,0 +1 @@").unwrap(), (0, 0, 1, 1));
        assert_eq!(parse_hunk_header("@@ -5 +0,0 @@").unwrap(), (5, 1, 0, 0));
        assert_eq!(parse_diff_path("/dev/null", "a/").unwrap(), None);
        let spaced = parse_diff_path("a/has space.txt\t", "a/").unwrap();
        assert_eq!(spaced, Some("has space.txt".into()));
        let tabbed = parse_diff_path("\"b/has\\ttab.txt\"", "b/").unwrap();
        assert_eq!(tabbed, Some("has\ttab.txt".into()));
    }
}
