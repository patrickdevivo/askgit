//! Point-in-time file inspection: blame(path) and read_file(path).
use crate::{
    git::{GitStream, History, git},
    table::{Column, Scan, Schema, Type},
};
use anyhow::{Context, Result, bail, ensure};
use duckdb::{
    core::{FlatVector, Inserter, LogicalTypeHandle, LogicalTypeId},
    vtab::BindInfo,
};

use std::collections::HashMap;

const HARD_MAX_BYTES: u64 = 16 * 1_048_576;

fn check_path(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty() && !path.contains('\0'),
        "expected a non-empty repository-relative path"
    );
    Ok(())
}

fn resolve_optional_rev(rev: &str, history: &History) -> Result<Option<String>> {
    if rev.is_empty() {
        Ok(history.tip().map(str::to_owned))
    } else {
        Ok(Some(history.resolve_commit(rev)?))
    }
}

pub(crate) fn unquote_git_path(raw: &str) -> Result<String> {
    let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return Ok(raw.to_owned());
    };
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        ensure!(i < bytes.len(), "truncated escape in Git path");
        match bytes[i] {
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'v' => out.push(0x0b),
            b'\\' => out.push(b'\\'),
            b'"' => out.push(b'"'),
            b'0'..=b'7' => {
                ensure!(i + 2 < bytes.len(), "truncated octal escape in Git path");
                let oct = std::str::from_utf8(&bytes[i..i + 3])?;
                out.push(u8::from_str_radix(oct, 8).context("invalid octal escape in Git path")?);
                i += 2;
            }
            other => out.push(other),
        }
        i += 1;
    }
    String::from_utf8(out).context("Git path is not valid UTF-8")
}

pub struct BlameArgs {
    path: String,
    rev: Option<String>,
}

pub struct Blame {
    ids: Vec<u64>,
    need_path: bool,
    stream: Option<GitStream>,
    paths: HashMap<String, String>,
    commit: String,
    offset: i64,
}

impl Scan for Blame {
    const SCHEMA: &'static Schema = &Schema {
        name: "blame",
        signature: Some("blame(path, rev := NULL)"),
        key: &["line_no"],
        scope: "One row per line of path at rev (defaulting to the pinned tip). Boundary commits apply in shallow clones.",
        columns: &[
            Column {
                name: "line_no",
                ty: Type::Integer,
                nullable: false,
                description: "1-based line number in target revision",
            },
            Column {
                name: "commit_hash",
                ty: Type::Text,
                nullable: false,
                description: "Full originating commit ID",
            },
            Column {
                name: "original_line_no",
                ty: Type::Integer,
                nullable: false,
                description: "1-based line number in originating commit",
            },
            Column {
                name: "original_path",
                ty: Type::Text,
                nullable: false,
                description: "Path in originating commit",
            },
            Column {
                name: "line",
                ty: Type::Text,
                nullable: false,
                description: "Line text without trailing LF",
            },
        ],
    };
    type Args = BlameArgs;

    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Varchar.into(),
        ])
    }
    fn bind(info: &BindInfo, history: &History) -> Result<Self::Args> {
        let path = info.get_parameter(0).to_string();
        check_path(&path)?;
        let rev = resolve_optional_rev(&info.get_parameter(1).to_string(), history)?;
        Ok(BlameArgs { path, rev })
    }
    fn open(history: &History, args: &Self::Args, ids: Vec<u64>) -> Result<Self> {
        for &id in &ids {
            ensure!(id == u64::MAX || id < 5, "invalid blame projection");
        }
        let need_path = ids.contains(&3);
        let stream = if let Some(rev) = &args.rev {
            let root = history.work_root()?;
            let mut cmd = git(&root);
            cmd.args([
                "-c",
                "core.quotePath=false",
                "blame",
                "--porcelain",
                rev,
                "--",
                &args.path,
            ]);
            Some(GitStream::start(&mut cmd, "blame", b'\n')?)
        } else {
            None
        };
        Ok(Self {
            ids,
            need_path,
            stream,
            paths: HashMap::new(),
            commit: String::new(),
            offset: 0,
        })
    }
    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        let Some(stream) = &mut self.stream else {
            return Ok(0);
        };
        for row in 0..limit {
            let Some(header) = stream.next_field()? else {
                return Ok(row);
            };
            let mut parts = header.split_ascii_whitespace();
            let hash = parts.next().context("missing blame commit")?;
            let orig_line: i32 = parts.next().context("missing original line")?.parse()?;
            let final_line: i32 = parts.next().context("missing final line")?.parse()?;
            hash.clone_into(&mut self.commit);
            let line_text = loop {
                let entry = stream.next_field()?.context("incomplete blame entry")?;
                if let Some(content) = entry.strip_prefix('\t') {
                    break content;
                }
                if self.need_path
                    && let Some(name) = entry.strip_prefix("filename ")
                {
                    let unquoted = unquote_git_path(name)?;
                    self.paths.insert(self.commit.clone(), unquoted);
                }
            };
            let orig_path = if self.need_path {
                self.paths
                    .get(&self.commit)
                    .map(String::as_str)
                    .context("missing blame filename")?
            } else {
                ""
            };
            for (&id, v) in self.ids.iter().zip(&mut *vectors) {
                match id {
                    0 => v.as_mut_slice::<i32>()[row] = final_line,
                    1 => v.insert(row, self.commit.as_str()),
                    2 => v.as_mut_slice::<i32>()[row] = orig_line,
                    3 => v.insert(row, orig_path),
                    4 => v.insert(row, line_text),
                    u64::MAX => v.as_mut_slice::<i64>()[row] = self.offset,
                    _ => bail!("invalid blame projection"),
                }
            }
            self.offset += 1;
        }
        Ok(limit)
    }
}

pub struct ReadFileArgs {
    path: String,
    rev: Option<String>,
    max_bytes: u64,
}

struct FileRow {
    path: String,
    object_hash: String,
    size: i64,
    content: Option<String>,
}

pub struct ReadFile {
    ids: Vec<u64>,
    row: Option<FileRow>,
}

impl Scan for ReadFile {
    const SCHEMA: &'static Schema = &Schema {
        name: "read_file",
        signature: Some("read_file(path, rev := NULL, max_bytes := 1048576)"),
        key: &["path"],
        scope: "One row for the requested tracked UTF-8 blob at rev (defaulting to the pinned tip). Rejects directories, submodules, binaries and blobs exceeding max_bytes.",
        columns: &[
            Column {
                name: "path",
                ty: Type::Text,
                nullable: false,
                description: "Requested repository-relative path",
            },
            Column {
                name: "object_hash",
                ty: Type::Text,
                nullable: false,
                description: "Full blob object ID",
            },
            Column {
                name: "size",
                ty: Type::Bigint,
                nullable: false,
                description: "Blob size in bytes",
            },
            Column {
                name: "content",
                ty: Type::Text,
                nullable: false,
                description: "UTF-8 blob contents",
            },
        ],
    };
    type Args = ReadFileArgs;

    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Bigint.into(),
        ])
    }
    fn bind(info: &BindInfo, history: &History) -> Result<Self::Args> {
        let path = info.get_parameter(0).to_string();
        check_path(&path)?;
        let rev = resolve_optional_rev(&info.get_parameter(1).to_string(), history)?;
        let n = info.get_parameter(2).to_int64();
        ensure!(
            n >= 0 && (n as u64) <= HARD_MAX_BYTES,
            "max_bytes must be between 0 and {HARD_MAX_BYTES}"
        );
        Ok(ReadFileArgs {
            path,
            rev,
            max_bytes: n as u64,
        })
    }
    fn open(history: &History, args: &Self::Args, ids: Vec<u64>) -> Result<Self> {
        for &id in &ids {
            ensure!(id == u64::MAX || id < 4, "invalid read_file projection");
        }
        let Some(rev) = &args.rev else {
            return Ok(Self { ids, row: None });
        };
        let ls = git(&history.repo)
            .args([
                "--literal-pathspecs",
                "ls-tree",
                "-z",
                "--full-tree",
                "-l",
                rev,
                "--",
                &args.path,
            ])
            .output()
            .context("cannot execute git ls-tree")?;
        ensure!(
            ls.status.success(),
            "git ls-tree failed: {}",
            String::from_utf8_lossy(&ls.stderr).trim()
        );
        let raw = std::str::from_utf8(&ls.stdout).context("Git returned invalid UTF-8")?;
        let entry = raw
            .strip_suffix('\0')
            .filter(|s| !s.is_empty() && !s.contains('\0'))
            .with_context(|| format!("path {:?} not found at {rev}", args.path))?;
        let (header, matched_path) = entry.split_once('\t').context("invalid ls-tree entry")?;
        ensure!(
            matched_path == args.path,
            "path {:?} not found at {rev}",
            args.path
        );
        let mut parts = header.split_ascii_whitespace();
        let _mode = parts.next().context("missing mode")?;
        let kind = parts.next().context("missing object type")?;
        let object_hash = parts.next().context("missing object ID")?.to_owned();
        let size_str = parts.next().context("missing object size")?;
        ensure!(
            parts.next().is_none(),
            "unexpected trailing ls-tree metadata"
        );
        ensure!(
            kind == "blob",
            "path {:?} is a {kind}, not a blob",
            args.path
        );
        let size: u64 = size_str.parse().context("invalid blob size")?;

        let content = if ids.contains(&3) {
            ensure!(
                size <= args.max_bytes,
                "file {:?} is {size} bytes, exceeding max_bytes ({})",
                args.path,
                args.max_bytes
            );
            let blob = git(&history.repo)
                .args(["cat-file", "blob", &object_hash])
                .output()
                .context("cannot execute git cat-file")?;
            ensure!(
                blob.status.success(),
                "git cat-file failed: {}",
                String::from_utf8_lossy(&blob.stderr).trim()
            );
            ensure!(
                blob.stdout.len() as u64 <= args.max_bytes,
                "file {:?} exceeds max_bytes ({})",
                args.path,
                args.max_bytes
            );
            Some(String::from_utf8(blob.stdout).context("file is not valid UTF-8")?)
        } else {
            None
        };

        Ok(Self {
            ids,
            row: Some(FileRow {
                path: args.path.clone(),
                object_hash,
                size: i64::try_from(size).context("blob size overflow")?,
                content,
            }),
        })
    }
    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        if limit == 0 {
            return Ok(0);
        }
        let Some(file) = self.row.take() else {
            return Ok(0);
        };
        for (&id, v) in self.ids.iter().zip(vectors) {
            match id {
                0 => v.insert(0, file.path.as_str()),
                1 => v.insert(0, file.object_hash.as_str()),
                2 => v.as_mut_slice::<i64>()[0] = file.size,
                3 => v.insert(0, file.content.as_deref().context("missing file content")?),
                u64::MAX => v.as_mut_slice::<i64>()[0] = 0,
                _ => bail!("invalid read_file projection"),
            }
        }
        Ok(1)
    }
}

pub struct GrepArgs {
    pattern: String,
    rev: Option<String>,
    pathspec: Option<String>,
    fixed: bool,
    ignore_case: bool,
}

pub struct Grep {
    ids: Vec<u64>,
    stream: Option<GitStream>,
    prefix: String,
    path_buf: String,
    offset: i64,
}

impl Scan for Grep {
    const SCHEMA: &'static Schema = &Schema {
        name: "grep",
        signature: Some(
            "grep(pattern, rev := NULL, pathspec := NULL, fixed := false, ignore_case := false)",
        ),
        key: &["path", "line_no"],
        scope: "One row per matching text line in tracked files at rev (defaulting to the pinned tip). Skips binary files.",
        columns: &[
            Column {
                name: "path",
                ty: Type::Text,
                nullable: false,
                description: "Exact repository-relative path",
            },
            Column {
                name: "line_no",
                ty: Type::Integer,
                nullable: false,
                description: "1-based matching line number",
            },
            Column {
                name: "line",
                ty: Type::Text,
                nullable: false,
                description: "Matching line text without trailing LF",
            },
        ],
    };
    type Args = GrepArgs;

    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Varchar.into(),
            LogicalTypeId::Bigint.into(),
            LogicalTypeId::Bigint.into(),
        ])
    }

    fn bind(info: &BindInfo, history: &History) -> Result<Self::Args> {
        let pattern = info.get_parameter(0).to_string();
        ensure!(
            !pattern.is_empty() && !pattern.contains('\0'),
            "expected a non-empty search pattern"
        );
        let rev = resolve_optional_rev(&info.get_parameter(1).to_string(), history)?;
        let raw_pathspec = info.get_parameter(2).to_string();
        ensure!(!raw_pathspec.contains('\0'), "pathspec contains a NUL byte");
        let pathspec = (!raw_pathspec.is_empty()).then_some(raw_pathspec);
        let fixed = info.get_parameter(3).to_int64() != 0;
        let ignore_case = info.get_parameter(4).to_int64() != 0;
        Ok(GrepArgs {
            pattern,
            rev,
            pathspec,
            fixed,
            ignore_case,
        })
    }

    fn open(history: &History, args: &Self::Args, ids: Vec<u64>) -> Result<Self> {
        for &id in &ids {
            ensure!(id == u64::MAX || id < 3, "invalid grep projection");
        }
        let (stream, prefix) = if let Some(rev) = &args.rev {
            let root = history.work_root()?;
            let mut cmd = git(&root);
            cmd.args([
                "-c",
                "core.quotePath=false",
                "grep",
                "--no-color",
                "--no-column",
                "--no-heading",
                "--no-break",
                "--full-name",
                "-n",
                "-I",
                "-z",
            ]);
            if args.fixed {
                cmd.arg("-F");
            } else {
                cmd.arg("-E");
            }
            if args.ignore_case {
                cmd.arg("-i");
            }
            cmd.args(["-e", &args.pattern, rev, "--"]);
            if let Some(spec) = &args.pathspec {
                cmd.arg(spec);
            }
            (
                Some(GitStream::start(&mut cmd, "grep", 0)?.allow_exit_code_one()),
                format!("{rev}:"),
            )
        } else {
            (None, String::new())
        };
        Ok(Self {
            ids,
            stream,
            prefix,
            path_buf: String::new(),
            offset: 0,
        })
    }

    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        let Some(stream) = &mut self.stream else {
            return Ok(0);
        };
        for row in 0..limit {
            let Some(raw_path) = stream.next_field_delim(0)? else {
                return Ok(row);
            };
            let path = raw_path
                .strip_prefix(&self.prefix)
                .context("unexpected git grep path prefix")?;
            path.clone_into(&mut self.path_buf);
            let line_no: i32 = stream
                .next_field_delim(0)?
                .context("missing git grep line number")?
                .parse()
                .context("invalid git grep line number")?;
            let line = stream
                .next_field_delim(b'\n')?
                .context("missing git grep line text")?;
            for (&id, v) in self.ids.iter().zip(&mut *vectors) {
                match id {
                    0 => v.insert(row, self.path_buf.as_str()),
                    1 => v.as_mut_slice::<i32>()[row] = line_no,
                    2 => v.insert(row, line),
                    u64::MAX => v.as_mut_slice::<i64>()[row] = self.offset,
                    _ => bail!("invalid grep projection"),
                }
            }
            self.offset += 1;
        }
        Ok(limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquotes_git_paths() {
        assert_eq!(unquote_git_path("plain/path.rs").unwrap(), "plain/path.rs");
        assert_eq!(
            unquote_git_path(r#""a\tb\nc\"d\\e""#).unwrap(),
            "a\tb\nc\"d\\e"
        );
        assert_eq!(unquote_git_path(r#""\360\237\246\200""#).unwrap(), "🦀");
    }
}
