//! Committed tree entries and the repository's live ref namespace.
use crate::{
    git::{GitStream, History, git},
    table::{Column, Scan, Schema, Type},
};
use anyhow::{Context, Result, ensure};
use duckdb::{
    core::{FlatVector, Inserter, LogicalTypeHandle, LogicalTypeId},
    vtab::BindInfo,
};
use std::path::PathBuf;

const fn text(name: &'static str, description: &'static str, nullable: bool) -> Column {
    Column {
        name,
        ty: Type::Text,
        nullable,
        description,
    }
}

#[derive(Default)]
struct Projection {
    ids: Vec<u64>,
    offset: i64,
}

impl Projection {
    fn write(
        &mut self,
        vectors: &mut [FlatVector],
        row: usize,
        fields: [Option<&str>; 4],
    ) -> Result<()> {
        for (&id, v) in self.ids.iter().zip(vectors) {
            if id == u64::MAX {
                v.as_mut_slice::<i64>()[row] = self.offset;
            } else {
                match fields.get(id as usize).context("invalid projection")? {
                    Some(value) => v.insert(row, *value),
                    None => v.set_null(row),
                }
            }
        }
        self.offset += 1;
        Ok(())
    }
}

const TREE_COLUMNS: &[Column] = &[
    text("path", "Exact repository-relative path", false),
    text("object_hash", "Full blob or submodule commit ID", false),
    text("object_type", "blob or commit", false),
    text(
        "mode",
        "Octal Git mode, including 120000 symlinks and 160000 gitlinks",
        false,
    ),
];

fn open_ls_tree(
    history: &History,
    rev: Option<&str>,
    ids: &[u64],
) -> Result<(Option<GitStream>, bool)> {
    let names_only = !ids.iter().any(|id| matches!(id, 1..=3));
    let tree = if let Some(target) = rev {
        let mut cmd = git(&history.repo);
        cmd.args(["ls-tree", "--full-tree", "-rz"]);
        if names_only {
            cmd.arg("--name-only");
        }
        cmd.args([target, "--"]);
        Some(GitStream::start(&mut cmd, "ls-tree", 0)?)
    } else {
        None
    };
    Ok((tree, names_only))
}

fn fill_ls_tree(
    projection: &mut Projection,
    tree: &mut Option<GitStream>,
    names_only: bool,
    vectors: &mut [FlatVector],
    limit: usize,
) -> Result<usize> {
    let Some(tree) = tree else {
        return Ok(0);
    };
    for row in 0..limit {
        let Some(entry) = tree.next_field()? else {
            return Ok(row);
        };
        let fields = if names_only {
            [Some(entry), None, None, None]
        } else {
            // Only the first tab is structural. Everything else belongs to the path.
            let (header, path) = entry.split_once('\t').context("invalid ls-tree entry")?;
            let mut parts = header.split_ascii_whitespace();
            let mode = parts.next().context("missing mode")?;
            let kind = parts.next().context("missing object type")?;
            let hash = parts.next().context("missing object ID")?;
            ensure!(
                parts.next().is_none(),
                "unexpected trailing ls-tree metadata"
            );
            [Some(path), Some(hash), Some(kind), Some(mode)]
        };
        projection.write(vectors, row, fields)?;
    }
    Ok(limit)
}

pub struct Files {
    projection: Projection,
    tree: Option<GitStream>,
    names_only: bool,
}

impl Scan for Files {
    const SCHEMA: &'static Schema = &Schema {
        name: "files",
        signature: None,
        key: &["path"],
        scope: "One tracked leaf per path at the pinned tip (B for A..B). Excludes working tree edits.",
        columns: TREE_COLUMNS,
    };
    type Args = ();
    fn bind(_: &BindInfo, _: &History) -> Result<()> {
        Ok(())
    }

    fn open(history: &History, _: &(), ids: Vec<u64>) -> Result<Self> {
        let (tree, names_only) = open_ls_tree(history, history.tip(), &ids)?;
        Ok(Self {
            projection: Projection { ids, offset: 0 },
            tree,
            names_only,
        })
    }

    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        fill_ls_tree(
            &mut self.projection,
            &mut self.tree,
            self.names_only,
            vectors,
            limit,
        )
    }
}

pub struct TreeArgs {
    rev: Option<String>,
}

pub struct Tree {
    projection: Projection,
    tree: Option<GitStream>,
    names_only: bool,
}

impl Scan for Tree {
    const SCHEMA: &'static Schema = &Schema {
        name: "tree",
        signature: Some("tree(rev := NULL)"),
        key: &["path"],
        scope: "One tracked leaf per path in the committed tree at rev (defaulting to the pinned tip).",
        columns: TREE_COLUMNS,
    };
    type Args = TreeArgs;

    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![LogicalTypeId::Varchar.into()])
    }

    fn bind(info: &BindInfo, history: &History) -> Result<Self::Args> {
        let raw = info.get_parameter(0).to_string();
        let rev = if raw.is_empty() {
            history.tip().map(str::to_owned)
        } else {
            Some(history.resolve_tree(&raw)?)
        };
        Ok(TreeArgs { rev })
    }

    fn open(history: &History, args: &Self::Args, ids: Vec<u64>) -> Result<Self> {
        let (tree, names_only) = open_ls_tree(history, args.rev.as_deref(), &ids)?;
        Ok(Self {
            projection: Projection { ids, offset: 0 },
            tree,
            names_only,
        })
    }

    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        fill_ls_tree(
            &mut self.projection,
            &mut self.tree,
            self.names_only,
            vectors,
            limit,
        )
    }
}

pub struct Refs {
    projection: Projection,
    refs: GitStream,
    repo: PathBuf,
}

fn ref_format(ids: &[u64]) -> &'static str {
    if ids.contains(&3) {
        "%(refname)%09%(objectname)%09%(objecttype)%09%(*objectname)%09%(*objecttype)"
    } else if ids.contains(&2) {
        "%(refname)%09%(objectname)%09%(objecttype)"
    } else if ids.contains(&1) {
        "%(refname)%09%(objectname)"
    } else {
        "%(refname)"
    }
}

// Some Git versions dereference only one tag layer in for-each-ref.
// Resolve the captured ID, so a concurrent ref update cannot change this target.
fn peel_tag(repo: &PathBuf, tag: &str) -> Result<(String, String)> {
    let peeled = git(repo)
        .args([
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{tag}^{{}}"),
        ])
        .output()?;
    ensure!(peeled.status.success(), "cannot peel tag {tag}");
    let oid = std::str::from_utf8(&peeled.stdout)?.trim().to_owned();
    let kind = git(repo).args(["cat-file", "-t", &oid]).output()?;
    ensure!(kind.status.success(), "cannot inspect object {oid}");
    let kind = std::str::from_utf8(&kind.stdout)?.trim().to_owned();
    Ok((oid, kind))
}

impl Scan for Refs {
    const SCHEMA: &'static Schema = &Schema {
        name: "refs",
        signature: None,
        key: &["ref_name"],
        scope: "One local refs/* entry per scan, independent of --rev. Excludes HEAD.",
        columns: &[
            text("ref_name", "Full ref name including refs/ prefix", false),
            text("object_hash", "Full direct target ID", false),
            text("object_type", "Direct target type, including tag", false),
            text(
                "commit_hash",
                "Peeled commit ID, NULL for a tree or blob",
                true,
            ),
        ],
    };
    type Args = ();
    fn bind(_: &BindInfo, _: &History) -> Result<()> {
        Ok(())
    }

    fn open(history: &History, _: &(), ids: Vec<u64>) -> Result<Self> {
        let mut cmd = git(&history.repo);
        cmd.arg("for-each-ref")
            .arg(format!("--format={}", ref_format(&ids)))
            .arg("refs/");
        Ok(Self {
            refs: GitStream::start(&mut cmd, "for-each-ref", b'\n')?,
            projection: Projection { ids, offset: 0 },
            repo: history.repo.clone(),
        })
    }

    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        for row in 0..limit {
            let Some(entry) = self.refs.next_field()? else {
                return Ok(row);
            };
            // Git forbids control characters in ref names, including tabs and LF.
            let mut parts = entry.split('\t');
            let name = parts.next();
            let hash = parts.next();
            let kind = parts.next();
            let target = parts.next();
            let target_kind = parts.next();
            let nested;
            let commit = match (kind, target_kind) {
                (Some("commit"), _) => hash,
                (Some("tag"), Some("commit")) => target,
                (Some("tag"), Some("tag")) => {
                    let (oid, peeled_kind) =
                        peel_tag(&self.repo, target.context("missing nested tag")?)?;
                    nested = (peeled_kind == "commit").then_some(oid);
                    nested.as_deref()
                }
                _ => None,
            };
            self.projection
                .write(vectors, row, [name, hash, kind, commit])?;
        }
        Ok(limit)
    }
}

pub struct Tags {
    ids: Vec<u64>,
    fields: usize,
    tags: GitStream,
    repo: PathBuf,
    bufs: Vec<String>,
    offset: i64,
}

fn tag_format(ids: &[u64]) -> (&'static str, usize) {
    if ids.contains(&7) {
        (
            "%(refname:strip=2)%00%(objectname)%00%(objecttype)%00%(*objectname)%00%(*objecttype)%00%(taggername)%00%(taggeremail:trim)%00%(taggerdate:unix)%00%(contents)%00",
            9,
        )
    } else if ids.iter().any(|id| matches!(id, 4..=6)) {
        (
            "%(refname:strip=2)%00%(objectname)%00%(objecttype)%00%(*objectname)%00%(*objecttype)%00%(taggername)%00%(taggeremail:trim)%00%(taggerdate:unix)%00",
            8,
        )
    } else if ids.iter().any(|id| matches!(id, 1..=3)) {
        (
            "%(refname:strip=2)%00%(objectname)%00%(objecttype)%00%(*objectname)%00%(*objecttype)%00",
            5,
        )
    } else {
        ("%(refname:strip=2)%00", 1)
    }
}

impl Scan for Tags {
    const SCHEMA: &'static Schema = &Schema {
        name: "tags",
        signature: None,
        key: &["tag_name"],
        scope: "One local refs/tags/* entry per scan, independent of --rev. Annotated tag fields are NULL for lightweight tags.",
        columns: &[
            text("tag_name", "Tag name without refs/tags/ prefix", false),
            text(
                "tag_hash",
                "Full tag object ID for annotated tags, NULL for lightweight tags",
                true,
            ),
            text("target_hash", "Full peeled target object ID", false),
            text(
                "target_type",
                "Peeled target object type (commit, tree, blob)",
                false,
            ),
            text(
                "tagger_name",
                "Tagger name for annotated tags, NULL otherwise",
                true,
            ),
            text(
                "tagger_email",
                "Tagger email without angle brackets, NULL otherwise",
                true,
            ),
            Column {
                name: "tagged_at",
                ty: Type::Timestamp,
                nullable: true,
                description: "Tagger timestamp as a UTC instant, NULL otherwise",
            },
            text(
                "message",
                "Full annotation message for annotated tags, NULL otherwise",
                true,
            ),
        ],
    };
    type Args = ();
    fn bind(_: &BindInfo, _: &History) -> Result<()> {
        Ok(())
    }

    fn open(history: &History, _: &(), ids: Vec<u64>) -> Result<Self> {
        for &id in &ids {
            ensure!(id == u64::MAX || id < 8, "invalid tags projection");
        }
        let (format, fields) = tag_format(&ids);
        let mut cmd = git(&history.repo);
        cmd.arg("for-each-ref")
            .arg(format!("--format={format}"))
            .arg("refs/tags/");
        Ok(Self {
            ids,
            fields,
            tags: GitStream::start(&mut cmd, "for-each-ref", 0)?,
            repo: history.repo.clone(),
            bufs: vec![String::new(); fields],
            offset: 0,
        })
    }

    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        for row in 0..limit {
            let Some(name) = self.tags.next_field()? else {
                return Ok(row);
            };
            name.clone_into(&mut self.bufs[0]);
            for slot in &mut self.bufs[1..self.fields] {
                let f = self.tags.next_field()?.context("incomplete tag record")?;
                f.clone_into(slot);
            }
            self.tags.consume_lf()?;
            let rec = &self.bufs;

            let annotated = rec.get(2).is_some_and(|k| k == "tag");
            let (target_hash, target_type) = if annotated {
                let peeled_oid = rec.get(3).map(String::as_str).unwrap_or("");
                let peeled_kind = rec.get(4).map(String::as_str).unwrap_or("");
                if peeled_kind == "tag" {
                    peel_tag(&self.repo, peeled_oid)?
                } else {
                    (peeled_oid.to_owned(), peeled_kind.to_owned())
                }
            } else {
                (
                    rec.get(1).cloned().unwrap_or_default(),
                    rec.get(2).cloned().unwrap_or_default(),
                )
            };

            let tag_hash = annotated.then(|| rec.get(1).map(String::as_str)).flatten();
            let tagger_name = annotated
                .then(|| rec.get(5).map(String::as_str).filter(|s| !s.is_empty()))
                .flatten();
            let tagger_email = annotated
                .then(|| rec.get(6).map(String::as_str).filter(|s| !s.is_empty()))
                .flatten();
            let tagged_at: Option<i64> = if annotated {
                match rec.get(7).map(String::as_str).filter(|s| !s.is_empty()) {
                    Some(ts) => Some(
                        ts.parse::<i64>()?
                            .checked_mul(1_000_000)
                            .context("timestamp overflow")?,
                    ),
                    None => None,
                }
            } else {
                None
            };
            let message = annotated.then(|| rec.get(8).map(String::as_str)).flatten();

            for (&id, v) in self.ids.iter().zip(&mut *vectors) {
                match id {
                    0 => v.insert(row, rec[0].as_str()),
                    1 => match tag_hash {
                        Some(s) => v.insert(row, s),
                        None => v.set_null(row),
                    },
                    2 => v.insert(row, target_hash.as_str()),
                    3 => v.insert(row, target_type.as_str()),
                    4 => match tagger_name {
                        Some(s) => v.insert(row, s),
                        None => v.set_null(row),
                    },
                    5 => match tagger_email {
                        Some(s) => v.insert(row, s),
                        None => v.set_null(row),
                    },
                    6 => match tagged_at {
                        Some(ts) => v.as_mut_slice::<i64>()[row] = ts,
                        None => v.set_null(row),
                    },
                    7 => match message {
                        Some(s) => v.insert(row, s),
                        None => v.set_null(row),
                    },
                    u64::MAX => v.as_mut_slice::<i64>()[row] = self.offset,
                    _ => anyhow::bail!("invalid tags projection"),
                }
            }
            self.offset += 1;
        }
        Ok(limit)
    }
}

fn status_code(b: u8) -> Result<Option<&'static str>> {
    Ok(match b {
        b' ' => None,
        b'M' => Some("M"),
        b'A' => Some("A"),
        b'D' => Some("D"),
        b'R' => Some("R"),
        b'C' => Some("C"),
        b'T' => Some("T"),
        b'U' => Some("U"),
        b'?' => Some("?"),
        _ => anyhow::bail!("unexpected git status code: {:?}", b as char),
    })
}

pub struct Status {
    ids: Vec<u64>,
    stream: GitStream,
    offset: i64,
}

impl Scan for Status {
    const SCHEMA: &'static Schema = &Schema {
        name: "status",
        signature: None,
        key: &["path"],
        scope: "Working tree and staged index changes relative to HEAD (excluding ignored files). Requires a working tree.",
        columns: &[
            text("path", "Exact repository-relative path", false),
            text(
                "index_status",
                "Staged index status (A, M, D, R, C, T, U), NULL if unstaged or untracked",
                true,
            ),
            text(
                "worktree_status",
                "Unstaged working tree status (M, D, T, U, ? for untracked), NULL if clean",
                true,
            ),
            Column {
                name: "staged",
                ty: Type::Boolean,
                nullable: false,
                description: "True when the path has staged changes in the index",
            },
            text(
                "old_path",
                "Original path for staged renames or copies, NULL otherwise",
                true,
            ),
        ],
    };
    type Args = ();

    fn bind(_: &BindInfo, _: &History) -> Result<()> {
        Ok(())
    }

    fn open(history: &History, _: &(), ids: Vec<u64>) -> Result<Self> {
        for &id in &ids {
            ensure!(id == u64::MAX || id < 5, "invalid status projection");
        }
        ensure!(
            !history.is_bare()?,
            "status requires a working tree (bare repository has no working tree)"
        );
        let root = history.work_root()?;
        let mut cmd = git(&root);
        cmd.args([
            "-c",
            "core.quotePath=false",
            "-c",
            "status.relativePaths=false",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignored=no",
        ]);
        Ok(Self {
            ids,
            stream: GitStream::start(&mut cmd, "status", 0)?,
            offset: 0,
        })
    }

    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        for row in 0..limit {
            let Some(entry) = self.stream.next_field()? else {
                return Ok(row);
            };
            let bytes = entry.as_bytes();
            ensure!(
                bytes.len() >= 4 && bytes[2] == b' ',
                "invalid git status record"
            );
            let x = bytes[0];
            let y = bytes[1];
            let path = entry[3..].to_owned();
            let old_path = if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
                Some(
                    self.stream
                        .next_field()?
                        .context("missing status original path")?
                        .to_owned(),
                )
            } else {
                None
            };
            let untracked = x == b'?' && y == b'?';
            let index_status = if untracked { None } else { status_code(x)? };
            let worktree_status = status_code(y)?;
            let staged = index_status.is_some();

            for (&id, v) in self.ids.iter().zip(&mut *vectors) {
                match id {
                    0 => v.insert(row, path.as_str()),
                    1 => match index_status {
                        Some(s) => v.insert(row, s),
                        None => v.set_null(row),
                    },
                    2 => match worktree_status {
                        Some(s) => v.insert(row, s),
                        None => v.set_null(row),
                    },
                    3 => v.as_mut_slice::<bool>()[row] = staged,
                    4 => match old_path.as_deref() {
                        Some(s) => v.insert(row, s),
                        None => v.set_null(row),
                    },
                    u64::MAX => v.as_mut_slice::<i64>()[row] = self.offset,
                    _ => anyhow::bail!("invalid status projection"),
                }
            }
            self.offset += 1;
        }
        Ok(limit)
    }
}

fn branch_format(ids: &[u64]) -> (&'static str, usize) {
    if ids.iter().any(|id| matches!(id, 5..=7)) {
        (
            "%(HEAD)%00%(refname)%00%(symref)%00%(objectname)%00%(upstream:short)%00%(upstream:track,nobracket)%00",
            6,
        )
    } else if ids.contains(&4) {
        (
            "%(HEAD)%00%(refname)%00%(symref)%00%(objectname)%00%(upstream:short)%00",
            5,
        )
    } else {
        ("%(HEAD)%00%(refname)%00%(symref)%00%(objectname)%00", 4)
    }
}

fn parse_track_info(
    has_upstream: bool,
    track: &str,
) -> Result<(Option<i32>, Option<i32>, Option<&'static str>)> {
    if !has_upstream {
        return Ok((None, None, None));
    }
    let trimmed = track.trim();
    if trimmed.is_empty() {
        return Ok((Some(0), Some(0), Some("up-to-date")));
    }
    if trimmed == "gone" {
        return Ok((None, None, Some("gone")));
    }
    let mut ahead = 0i32;
    let mut behind = 0i32;
    for part in trimmed.split(", ") {
        if let Some(n) = part.strip_prefix("ahead ") {
            ahead = n.parse().context("invalid ahead count")?;
        } else if let Some(n) = part.strip_prefix("behind ") {
            behind = n.parse().context("invalid behind count")?;
        }
    }
    let status = match (ahead > 0, behind > 0) {
        (true, true) => "diverged",
        (true, false) => "ahead",
        (false, true) => "behind",
        (false, false) => "up-to-date",
    };
    Ok((Some(ahead), Some(behind), Some(status)))
}

pub struct Branches {
    ids: Vec<u64>,
    fields: usize,
    stream: GitStream,
    bufs: Vec<String>,
    offset: i64,
}

impl Scan for Branches {
    const SCHEMA: &'static Schema = &Schema {
        name: "branches",
        signature: None,
        key: &["is_remote", "name"],
        scope: "Local and remote-tracking branches at scan time, independent of --rev. Excludes symbolic remote HEAD aliases.",
        columns: &[
            text(
                "name",
                "Branch name without refs/heads/ or refs/remotes/ prefix",
                false,
            ),
            Column {
                name: "is_remote",
                ty: Type::Boolean,
                nullable: false,
                description: "True for remote-tracking branches, false for local branches",
            },
            Column {
                name: "is_head",
                ty: Type::Boolean,
                nullable: false,
                description: "True for the currently checked-out branch",
            },
            text("commit_hash", "Full tip commit object ID", false),
            text(
                "upstream",
                "Configured upstream branch name, NULL if none",
                true,
            ),
            Column {
                name: "ahead",
                ty: Type::Integer,
                nullable: true,
                description: "Commits ahead of upstream, NULL if no upstream or gone",
            },
            Column {
                name: "behind",
                ty: Type::Integer,
                nullable: true,
                description: "Commits behind upstream, NULL if no upstream or gone",
            },
            text(
                "track_status",
                "Tracking status (up-to-date, ahead, behind, diverged, gone), NULL if no upstream",
                true,
            ),
        ],
    };
    type Args = ();

    fn bind(_: &BindInfo, _: &History) -> Result<()> {
        Ok(())
    }

    fn open(history: &History, _: &(), ids: Vec<u64>) -> Result<Self> {
        for &id in &ids {
            ensure!(id == u64::MAX || id < 8, "invalid branches projection");
        }
        let (format, fields) = branch_format(&ids);
        let mut cmd = git(&history.repo);
        cmd.arg("for-each-ref")
            .arg(format!("--format={format}"))
            .args(["refs/heads/", "refs/remotes/"]);
        Ok(Self {
            ids,
            fields,
            stream: GitStream::start(&mut cmd, "for-each-ref", 0)?,
            bufs: vec![String::new(); fields],
            offset: 0,
        })
    }

    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        for row in 0..limit {
            loop {
                let Some(head) = self.stream.next_field()? else {
                    return Ok(row);
                };
                head.clone_into(&mut self.bufs[0]);
                for slot in &mut self.bufs[1..self.fields] {
                    let f = self
                        .stream
                        .next_field()?
                        .context("incomplete branch record")?;
                    f.clone_into(slot);
                }
                self.stream.consume_lf()?;
                // Skip symbolic refs such as refs/remotes/origin/HEAD.
                if !self.bufs[2].is_empty() {
                    continue;
                }
                let refname = self.bufs[1].as_str();
                let (name, is_remote) = if let Some(short) = refname.strip_prefix("refs/heads/") {
                    (short, false)
                } else if let Some(short) = refname.strip_prefix("refs/remotes/") {
                    (short, true)
                } else {
                    (refname, false)
                };
                let is_head = self.bufs[0] == "*";
                let commit_hash = self.bufs[3].as_str();
                let upstream = self
                    .bufs
                    .get(4)
                    .map(String::as_str)
                    .filter(|s| !s.is_empty());
                let track = self.bufs.get(5).map(String::as_str).unwrap_or("");
                let (ahead, behind, track_status) = parse_track_info(upstream.is_some(), track)?;

                for (&id, v) in self.ids.iter().zip(&mut *vectors) {
                    match id {
                        0 => v.insert(row, name),
                        1 => v.as_mut_slice::<bool>()[row] = is_remote,
                        2 => v.as_mut_slice::<bool>()[row] = is_head,
                        3 => v.insert(row, commit_hash),
                        4 => match upstream {
                            Some(s) => v.insert(row, s),
                            None => v.set_null(row),
                        },
                        5 => match ahead {
                            Some(n) => v.as_mut_slice::<i32>()[row] = n,
                            None => v.set_null(row),
                        },
                        6 => match behind {
                            Some(n) => v.as_mut_slice::<i32>()[row] = n,
                            None => v.set_null(row),
                        },
                        7 => match track_status {
                            Some(s) => v.insert(row, s),
                            None => v.set_null(row),
                        },
                        u64::MAX => v.as_mut_slice::<i64>()[row] = self.offset,
                        _ => anyhow::bail!("invalid branches projection"),
                    }
                }
                self.offset += 1;
                break;
            }
        }
        Ok(limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_projection_avoids_unneeded_object_lookups() {
        assert_eq!(ref_format(&[]), "%(refname)");
        assert_eq!(ref_format(&[1, 0]), "%(refname)%09%(objectname)");
        assert!(!ref_format(&[2]).contains('*'));
        assert!(ref_format(&[3]).contains("%(*objecttype)"));
    }

    #[test]
    fn tag_projection_avoids_unneeded_fields() {
        assert_eq!(tag_format(&[0]).1, 1);
        assert_eq!(tag_format(&[0, 2, 3]).1, 5);
        assert_eq!(tag_format(&[0, 4]).1, 8);
        assert_eq!(tag_format(&[7]).1, 9);
    }

    #[test]
    fn branch_tracking_parses_all_states() {
        assert_eq!(parse_track_info(false, "").unwrap(), (None, None, None));
        assert_eq!(
            parse_track_info(true, "").unwrap(),
            (Some(0), Some(0), Some("up-to-date"))
        );
        assert_eq!(
            parse_track_info(true, "ahead 3").unwrap(),
            (Some(3), Some(0), Some("ahead"))
        );
        assert_eq!(
            parse_track_info(true, "behind 2").unwrap(),
            (Some(0), Some(2), Some("behind"))
        );
        assert_eq!(
            parse_track_info(true, "ahead 4, behind 1").unwrap(),
            (Some(4), Some(1), Some("diverged"))
        );
        assert_eq!(
            parse_track_info(true, "gone").unwrap(),
            (None, None, Some("gone"))
        );
        assert_eq!(branch_format(&[0, 3]).1, 4);
        assert_eq!(branch_format(&[0, 4]).1, 5);
        assert_eq!(branch_format(&[0, 5]).1, 6);
    }
}
