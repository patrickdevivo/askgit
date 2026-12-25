//! One immutable revision selection per query and cancellable Git streams.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    thread::{self, JoinHandle},
};

const REPO_ENV_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_INDEX_FILE",
    "GIT_GRAFT_FILE",
    "GIT_SHALLOW_FILE",
    "GIT_PREFIX",
    "GIT_REPLACE_REF_BASE",
];

const STDERR_CAP: usize = 8192;

#[derive(Clone)]
pub struct History {
    pub repo: PathBuf,
    pub revision: Option<String>,
    pub all_refs: bool,
    pub mailmap: bool,
    pub renames: bool,
    pub since: Option<String>,
    pub until: Option<String>,
    pub author: Option<String>,
    pub first_parent: bool,
    pub paths: Vec<String>,
}

#[derive(Clone)]
pub struct NamedHistory {
    pub name: String,
    pub history: History,
}

pub fn discover_repos(dir: &Path) -> Result<Vec<PathBuf>> {
    let dir = dir
        .canonicalize()
        .context("cannot find --repos-dir directory")?;
    ensure!(dir.is_dir(), "--repos-dir path is not a directory");
    let mut candidates = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        if path.is_dir() {
            candidates.push(path);
        }
    }
    candidates.sort();
    let mut repos = Vec::new();
    for path in candidates {
        let out = git(&path).args(["rev-parse", "--git-dir"]).output()?;
        if out.status.success() {
            repos.push(path);
        }
    }
    ensure!(
        !repos.is_empty(),
        "no Git repositories found inside {}",
        dir.display()
    );
    Ok(repos)
}

pub fn name_repos(histories: Vec<History>) -> Vec<NamedHistory> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut named = Vec::with_capacity(histories.len());
    for history in histories {
        let raw = history
            .repo
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo");
        let base = raw
            .strip_suffix(".git")
            .filter(|s| !s.is_empty())
            .unwrap_or(raw);
        let count = counts.entry(base.to_owned()).or_insert(0);
        *count += 1;
        let name = if *count == 1 {
            base.to_owned()
        } else {
            format!("{base}#{count}")
        };
        named.push(NamedHistory { name, history });
    }
    named
}

pub(crate) fn git(repo: &PathBuf) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo)
        .args(["--no-pager", "--no-lazy-fetch", "--no-replace-objects"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null());
    for var in REPO_ENV_VARS {
        cmd.env_remove(var);
    }
    cmd
}

impl History {
    pub fn resolve(repo: PathBuf, spec: &str) -> Result<Self> {
        let repo = repo
            .canonicalize()
            .context("cannot find repository directory")?;
        ensure!(repo.is_dir(), "repository path is not a directory");
        let resolve = |rev: &str| -> Result<Option<String>> {
            ensure!(
                !rev.is_empty() && !rev.starts_with('-') && !rev.contains(".."),
                "expected a commit or a two-dot revision range"
            );
            let output = git(&repo)
                .args([
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{rev}^{{commit}}"),
                ])
                .output()
                .context("cannot execute git")?;
            if !output.status.success() {
                // An unborn branch is a valid empty input. A missing object is an error.
                if rev == "HEAD" && spec == "HEAD" {
                    let branch = git(&repo).args(["symbolic-ref", "-q", "HEAD"]).output()?;
                    if branch.status.success() {
                        let name = std::str::from_utf8(&branch.stdout)?.trim_end();
                        let status = git(&repo)
                            .args(["show-ref", "--verify", "--quiet", name])
                            .status()?;
                        if status.code() == Some(1) {
                            return Ok(None);
                        }
                    }
                }
                bail!(
                    "cannot resolve {rev:?}: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            let id = std::str::from_utf8(&output.stdout)?.trim();
            ensure!(
                matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit()),
                "expected a single Git commit ID"
            );
            Ok(Some(id.to_owned()))
        };
        let revision = match spec.split_once("..") {
            Some((a, b)) => {
                ensure!(
                    !b.starts_with('.'),
                    "three-dot ranges are unsupported, use A..B"
                );
                let base = resolve(a)?.context("missing base")?;
                let head = if a == b {
                    base.clone()
                } else {
                    resolve(b)?.context("missing tip")?
                };
                Some(format!("{base}..{head}"))
            }
            None => resolve(spec)?,
        };
        Ok(Self {
            repo,
            revision,
            all_refs: false,
            mailmap: false,
            renames: false,
            since: None,
            until: None,
            author: None,
            first_parent: false,
            paths: Vec::new(),
        })
    }

    pub fn resolve_all(repo: PathBuf) -> Result<Self> {
        let mut history = Self::resolve(repo, "HEAD")?;
        history.all_refs = true;
        Ok(history)
    }

    pub fn check_complete(&self) -> Result<()> {
        let output = git(&self.repo)
            .args(["rev-parse", "--is-shallow-repository"])
            .output()?;
        ensure!(
            output.status.success(),
            "could not determine whether repository is shallow"
        );
        ensure!(
            output.stdout == b"false\n",
            "changes requires a full clone. A shallow boundary would look like a root commit"
        );
        Ok(())
    }

    pub fn scan(&self, format: &str, options: &[&str]) -> Result<Option<GitStream>> {
        if !self.all_refs && self.revision.is_none() {
            return Ok(None);
        }
        let dir = if self.paths.is_empty() {
            self.repo.clone()
        } else {
            self.work_root()?
        };
        let mut cmd = git(&dir);
        cmd.args([
            "log",
            "--no-color",
            "--no-notes",
            "--no-decorate",
            "--no-show-signature",
            "--encoding=UTF-8",
            "-z",
        ])
        .args(options);
        if self.first_parent {
            cmd.arg("--first-parent");
        }
        if let Some(since) = &self.since {
            ensure!(!since.contains('\0'), "--since contains a NUL byte");
            cmd.arg(format!("--since={since}"));
        }
        if let Some(until) = &self.until {
            ensure!(!until.contains('\0'), "--until contains a NUL byte");
            cmd.arg(format!("--until={until}"));
        }
        if let Some(author) = &self.author {
            ensure!(!author.contains('\0'), "--author contains a NUL byte");
            cmd.arg(format!("--author={author}"));
        }
        cmd.arg(format!("--format={format}"));
        if self.all_refs {
            cmd.arg("--all");
        } else if let Some(revision) = &self.revision {
            cmd.arg(revision.as_str());
        }
        cmd.arg("--");
        for path in &self.paths {
            ensure!(
                !path.is_empty() && !path.contains('\0'),
                "--path must be a non-empty pathspec without NUL bytes"
            );
            cmd.arg(path);
        }
        Ok(Some(GitStream::start(&mut cmd, "log", 0)?))
    }

    pub fn tip(&self) -> Option<&str> {
        self.revision.as_deref()?.rsplit("..").next()
    }

    pub fn resolve_commit(&self, rev: &str) -> Result<String> {
        resolve_object(&self.repo, rev, "commit")
    }

    pub fn resolve_tree(&self, rev: &str) -> Result<String> {
        resolve_object(&self.repo, rev, "tree")
    }

    pub fn is_bare(&self) -> Result<bool> {
        let bare = git(&self.repo)
            .args(["rev-parse", "--is-bare-repository"])
            .output()?;
        ensure!(bare.status.success(), "could not inspect repository layout");
        Ok(bare.stdout == b"true\n")
    }

    pub fn work_root(&self) -> Result<PathBuf> {
        if self.is_bare()? {
            return Ok(self.repo.clone());
        }
        let top = git(&self.repo)
            .args(["rev-parse", "--show-toplevel"])
            .output()?;
        ensure!(top.status.success(), "could not find repository root");
        let root = std::str::from_utf8(&top.stdout)?.trim_end_matches(['\r', '\n']);
        Ok(PathBuf::from(root))
    }
}

fn resolve_object(repo: &PathBuf, rev: &str, kind: &str) -> Result<String> {
    ensure!(
        !rev.is_empty() && !rev.starts_with('-') && !rev.contains(".."),
        "expected a single revision"
    );
    let output = git(repo)
        .args([
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{{kind}}}"),
        ])
        .output()
        .context("cannot execute git")?;
    if !output.status.success() {
        bail!(
            "cannot resolve {rev:?}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let id = std::str::from_utf8(&output.stdout)?.trim();
    ensure!(
        matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected a single Git object ID"
    );
    Ok(id.to_owned())
}

pub struct GitStream {
    child: Child,
    reader: BufReader<ChildStdout>,
    stderr: Option<JoinHandle<Vec<u8>>>,
    field: Vec<u8>,
    finished: bool,
    name: &'static str,
    delimiter: u8,
    allow_exit_one: bool,
}

impl GitStream {
    pub fn start(cmd: &mut Command, name: &'static str, delimiter: u8) -> Result<Self> {
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting git {name}"))?;
        let reader = BufReader::with_capacity(65536, child.stdout.take().context("git stdout")?);
        let mut err = child.stderr.take().context("git stderr")?;
        // Drain stderr concurrently into a bounded buffer to avoid pipe deadlocks and
        // keep machine-readable stderr clean until an error is surfaced.
        let stderr = thread::spawn(move || {
            let mut captured = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let remaining = STDERR_CAP.saturating_sub(captured.len());
                captured.extend_from_slice(&buf[..n.min(remaining)]);
            }
            captured
        });
        Ok(Self {
            child,
            reader,
            stderr: Some(stderr),
            field: Vec::new(),
            finished: false,
            name,
            delimiter,
            allow_exit_one: false,
        })
    }

    pub fn allow_exit_code_one(mut self) -> Self {
        self.allow_exit_one = true;
        self
    }

    // A reusable field buffer handles multiline messages and fields crossing pipe reads.
    pub fn next_field(&mut self) -> Result<Option<&str>> {
        self.next_field_delim(self.delimiter)
    }

    pub fn next_field_delim(&mut self, delimiter: u8) -> Result<Option<&str>> {
        if self.finished {
            return Ok(None);
        }
        self.field.clear();
        if self.reader.read_until(delimiter, &mut self.field)? == 0 {
            let status = self.child.wait()?;
            self.finished = true;
            let err = self
                .stderr
                .take()
                .and_then(|h| h.join().ok())
                .unwrap_or_default();
            let ok = status.success() || (self.allow_exit_one && status.code() == Some(1));
            if !ok {
                let detail = String::from_utf8_lossy(&err);
                let detail = detail.trim();
                if detail.is_empty() {
                    bail!("git {} exited with {status}", self.name);
                }
                bail!("git {} exited with {status}: {detail}", self.name);
            }
            return Ok(None);
        }
        ensure!(self.field.pop() == Some(delimiter), "truncated git field");
        Ok(Some(
            std::str::from_utf8(&self.field).context("Git returned invalid UTF-8")?,
        ))
    }

    pub fn consume_lf(&mut self) -> Result<()> {
        let mut byte = [0u8; 1];
        self.reader
            .read_exact(&mut byte)
            .context("missing record newline")?;
        ensure!(byte[0] == b'\n', "expected record newline");
        Ok(())
    }
}

impl Drop for GitStream {
    fn drop(&mut self) {
        // LIMIT and aborted queries can drop the scan while Git is writing to a full pipe.
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(handle) = self.stderr.take() {
            let _ = handle.join();
        }
    }
}
