mod changes;
mod commits;
mod completions;
mod git;
mod inspect;
mod output;
mod snapshot;
mod table;

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use duckdb::{Config, Connection};
use git::History;
use output::Format;
use std::{
    fs,
    io::{self, BufRead, BufWriter, IsTerminal, Read, Write},
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

const AFTER_HELP: &str = "\
Tables (run `askgit schema [name]` or `askgit schema --json` for full details):
  commits(commit_hash, tree_hash, parent_count, author_name, author_email, authored_at, committer_name, committer_email, committed_at, subject, message)
  parents(commit_hash, parent_number, parent_hash)
  trailers(commit_hash, trailer_number, key, value)
  changes(commit_hash, parent_hash, path, status, old_hash, new_hash, old_mode, new_mode, additions, deletions, old_path)
  files(path, object_hash, object_type, mode)
  refs(ref_name, object_hash, object_type, commit_hash)
  branches(name, is_remote, is_head, commit_hash, upstream, ahead, behind, track_status)
  tags(tag_name, tag_hash, target_hash, target_type, tagger_name, tagger_email, tagged_at, message)
  status(path, index_status, worktree_status, staged, old_path)

Table functions:
  tree(rev := NULL) -> (path, object_hash, object_type, mode)
  diff(base, head, renames := false) -> (path, status, old_hash, new_hash, old_mode, new_mode, additions, deletions, old_path)
  diff_hunks(base, head, path := NULL, renames := false) -> (path, old_line_no, new_line_no, kind, hunk_header, line)
  diff_worktree(scope := 'unstaged', path := NULL, renames := false) -> (path, old_line_no, new_line_no, kind, hunk_header, line)
  blame(path, rev := NULL) -> (line_no, commit_hash, original_line_no, original_path, line)
  read_file(path, rev := NULL, max_bytes := 1048576) -> (path, object_hash, size, content)
  grep(pattern, rev := NULL, pathspec := NULL, fixed := false, ignore_case := false) -> (path, line_no, line)
  search_diffs(pattern, regex := false, ignore_case := false) -> (commit_hash, parent_hash, path, status, old_hash, new_hash, old_mode, new_mode, additions, deletions, old_path)

Examples:
  askgit schema commits
  askgit 'SELECT count(*) FROM commits'
  askgit --tsv -f examples/hot_files.sql
  askgit --rev main..HEAD --jsonl 'SELECT commit_hash, subject FROM commits LIMIT 10'
  askgit repl";

const SETUP_SQL: &str = "\
CREATE VIEW commits AS SELECT * FROM git_commits();
CREATE VIEW parents AS SELECT * FROM git_parents();
CREATE VIEW trailers AS SELECT * FROM git_trailers();
CREATE VIEW changes AS SELECT * FROM git_changes();
CREATE VIEW files AS SELECT * FROM git_files();
CREATE VIEW refs AS SELECT * FROM git_refs();
CREATE VIEW branches AS SELECT * FROM git_branches();
CREATE VIEW tags AS SELECT * FROM git_tags();
CREATE VIEW status AS SELECT * FROM git_status();
CREATE MACRO tree(rev := NULL) AS TABLE
  SELECT * FROM git_tree(coalesce(rev::VARCHAR, ''));
CREATE MACRO diff(base, head, renames := false) AS TABLE
  SELECT * FROM git_diff(
    coalesce(base::VARCHAR, ''),
    coalesce(head::VARCHAR, ''),
    CASE WHEN coalesce(renames::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END
  );
CREATE MACRO diff_hunks(base, head, path := NULL, renames := false) AS TABLE
  SELECT * FROM git_diff_hunks(
    coalesce(base::VARCHAR, ''),
    coalesce(head::VARCHAR, ''),
    coalesce(path::VARCHAR, ''),
    CASE WHEN coalesce(renames::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END
  );
CREATE MACRO diff_worktree(scope := 'unstaged', path := NULL, renames := false) AS TABLE
  SELECT * FROM git_diff_worktree(
    coalesce(scope::VARCHAR, 'unstaged'),
    coalesce(path::VARCHAR, ''),
    CASE WHEN coalesce(renames::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END
  );
CREATE MACRO blame(path, rev := NULL) AS TABLE
  SELECT * FROM git_blame(coalesce(path::VARCHAR, ''), coalesce(rev::VARCHAR, ''));
CREATE MACRO read_file(path, rev := NULL, max_bytes := 1048576) AS TABLE
  SELECT * FROM git_read_file(coalesce(path::VARCHAR, ''), coalesce(rev::VARCHAR, ''), coalesce(max_bytes::BIGINT, 1048576));
CREATE MACRO grep(pattern, rev := NULL, pathspec := NULL, fixed := false, ignore_case := false) AS TABLE
  SELECT * FROM git_grep(
    coalesce(pattern::VARCHAR, ''),
    coalesce(rev::VARCHAR, ''),
    coalesce(pathspec::VARCHAR, ''),
    CASE WHEN coalesce(fixed::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END,
    CASE WHEN coalesce(ignore_case::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END
  );
CREATE MACRO search_diffs(pattern, regex := false, ignore_case := false) AS TABLE
  SELECT * FROM git_search_diffs(
    coalesce(pattern::VARCHAR, ''),
    CASE WHEN coalesce(regex::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END,
    CASE WHEN coalesce(ignore_case::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END
  );
SET temp_directory='';
SET enable_external_access=false;
SET lock_configuration=true;";

const REPL_HELP: &str = "\
Commands:
  .schema [name]        Show all tables/functions or one by name
  .expanded | .x        Toggle vertical record format
  .format <fmt>         Set output format: table, expanded, json, jsonl, tsv, csv, markdown
  .help                 Show this help
  .quit | .exit         Exit the REPL
End SQL statements with ';'.";

#[derive(Parser)]
#[command(version, about, after_help = AFTER_HELP)]
struct Cli {
    /// Local working tree or bare repository
    #[arg(short = 'r', long, default_value = ".")]
    repo: PathBuf,
    /// A commit, branch, tag or two-dot range A..B (default: HEAD)
    #[arg(long, conflicts_with = "all")]
    rev: Option<String>,
    /// Walk commits across all local branches and tags
    #[arg(long, conflicts_with = "rev")]
    all: bool,
    /// Limit commits more recent than DATE (passed to git log --since)
    #[arg(long, visible_alias = "after", value_name = "DATE")]
    since: Option<String>,
    /// Limit commits older than DATE (passed to git log --until)
    #[arg(long, visible_alias = "before", value_name = "DATE")]
    until: Option<String>,
    /// Limit commits whose author matches PATTERN (passed to git log --author)
    #[arg(long, value_name = "PATTERN")]
    author: Option<String>,
    /// Follow only the first parent commit upon seeing a merge commit
    #[arg(long)]
    first_parent: bool,
    /// Limit history scans to commits touching PATHSPEC (repeatable)
    #[arg(long = "path", value_name = "PATHSPEC", action = clap::ArgAction::Append)]
    paths: Vec<String>,
    /// Canonicalize author and committer identities using .mailmap
    #[arg(long)]
    mailmap: bool,
    /// Detect file renames (-M) in changes, diff, and search_diffs
    #[arg(long)]
    renames: bool,
    /// Emit a JSON result with column metadata and full object IDs
    #[arg(long, conflicts_with_all = ["jsonl", "tsv", "csv", "markdown", "expanded"])]
    json: bool,
    /// Emit one compact JSON object per row (NDJSON)
    #[arg(long, conflicts_with_all = ["json", "tsv", "csv", "markdown", "expanded"])]
    jsonl: bool,
    /// Emit tab-separated values with a header row
    #[arg(long, conflicts_with_all = ["json", "jsonl", "csv", "markdown", "expanded"])]
    tsv: bool,
    /// Emit RFC 4180 comma-separated values with a header row
    #[arg(long, conflicts_with_all = ["json", "jsonl", "tsv", "markdown", "expanded"])]
    csv: bool,
    /// Emit a GitHub-flavored Markdown pipe table
    #[arg(
        long,
        visible_alias = "md",
        conflicts_with_all = ["json", "jsonl", "tsv", "csv", "expanded"]
    )]
    markdown: bool,
    /// Omit the header row in --tsv and --csv output
    #[arg(long)]
    no_header: bool,
    /// Emit one field per line in vertical record format
    #[arg(short = 'x', long, conflicts_with_all = ["json", "jsonl", "tsv", "csv", "markdown"])]
    expanded: bool,
    /// Abort the query if it runs longer than this many seconds
    #[arg(long, value_name = "SECONDS")]
    timeout: Option<f64>,
    /// Read the SQL query from a file, or "-" for stdin
    #[arg(short = 'f', long, value_name = "PATH", conflicts_with = "args")]
    file: Option<PathBuf>,
    /// SQL query, "-" for stdin, "schema [name]", "completions <shell>", "version", or "repl"
    #[arg(value_name = "SQL", num_args = 0..=2)]
    args: Vec<String>,
}

impl Cli {
    fn resolve_history(&self) -> Result<History> {
        let mut history = if self.all {
            History::resolve_all(self.repo.clone())?
        } else {
            History::resolve(self.repo.clone(), self.rev.as_deref().unwrap_or("HEAD"))?
        };
        history.mailmap = self.mailmap;
        history.renames = self.renames;
        history.since = self.since.clone();
        history.until = self.until.clone();
        history.author = self.author.clone();
        history.first_parent = self.first_parent;
        history.paths = self.paths.clone();
        Ok(history)
    }

    fn format(&self) -> Format {
        if self.json {
            Format::Json
        } else if self.jsonl {
            Format::Jsonl
        } else if self.tsv {
            Format::Tsv
        } else if self.csv {
            Format::Csv
        } else if self.markdown {
            Format::Markdown
        } else if self.expanded {
            Format::Expanded
        } else {
            Format::Table
        }
    }

    fn load_sql(&self) -> Result<String> {
        if let Some(path) = &self.file {
            if path.as_os_str() == "-" {
                let mut sql = String::new();
                io::stdin()
                    .read_to_string(&mut sql)
                    .context("reading SQL from stdin")?;
                return Ok(sql);
            }
            return fs::read_to_string(path)
                .with_context(|| format!("reading SQL from {}", path.display()));
        }
        ensure!(
            self.args.len() <= 1,
            "unexpected extra argument: {:?}",
            self.args[1]
        );
        let query = self
            .args
            .first()
            .map(String::as_str)
            .context("missing SQL query")?;
        if query == "-" {
            let mut sql = String::new();
            io::stdin()
                .read_to_string(&mut sql)
                .context("reading SQL from stdin")?;
            return Ok(sql);
        }
        Ok(query.to_owned())
    }
}

struct QueryTimeout {
    tx: Option<mpsc::Sender<()>>,
    handle: Option<thread::JoinHandle<()>>,
    timed_out: Arc<AtomicBool>,
    secs: f64,
}

impl QueryTimeout {
    fn start(db: &Connection, timeout: Option<f64>) -> Result<Option<Self>> {
        let Some(secs) = timeout else {
            return Ok(None);
        };
        ensure!(
            secs.is_finite() && secs > 0.0,
            "--timeout must be a positive number of seconds"
        );
        let interrupt = db.interrupt_handle();
        let (tx, rx) = mpsc::channel();
        let timed_out = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&timed_out);
        let duration = Duration::from_secs_f64(secs);
        let handle = thread::spawn(move || {
            if matches!(
                rx.recv_timeout(duration),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                flag.store(true, Ordering::SeqCst);
                interrupt.interrupt();
            }
        });
        Ok(Some(Self {
            tx: Some(tx),
            handle: Some(handle),
            timed_out,
            secs,
        }))
    }

    fn wrap_error(&self, err: duckdb::Error) -> anyhow::Error {
        if self.timed_out.load(Ordering::SeqCst) {
            anyhow::anyhow!("query timed out after {}s", self.secs)
        } else {
            err.into()
        }
    }
}

impl Drop for QueryTimeout {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn open_db(history: &History) -> Result<Connection> {
    let config = Config::default().enable_autoload_extension(false)?;
    let db = Connection::open_in_memory_with_flags(config).context("opening in-memory DuckDB")?;
    table::register::<commits::Commits>(&db, history)?;
    table::register::<commits::Parents>(&db, history)?;
    table::register::<commits::Trailers>(&db, history)?;
    table::register::<changes::Changes>(&db, history)?;
    table::register::<snapshot::Files>(&db, history)?;
    table::register::<snapshot::Tree>(&db, history)?;
    table::register::<snapshot::Refs>(&db, history)?;
    table::register::<snapshot::Branches>(&db, history)?;
    table::register::<snapshot::Tags>(&db, history)?;
    table::register::<snapshot::Status>(&db, history)?;
    table::register::<changes::Diff>(&db, history)?;
    table::register::<changes::DiffHunks>(&db, history)?;
    table::register::<changes::DiffWorktree>(&db, history)?;
    table::register::<changes::SearchDiffs>(&db, history)?;
    table::register::<inspect::Blame>(&db, history)?;
    table::register::<inspect::ReadFile>(&db, history)?;
    table::register::<inspect::Grep>(&db, history)?;
    db.execute_batch(SETUP_SQL)?;
    Ok(db)
}

fn run_query(
    db: &Connection,
    history: &History,
    sql: &str,
    format: Format,
    no_header: bool,
    timeout: Option<f64>,
    out: &mut impl Write,
) -> Result<()> {
    ensure!(!sql.contains('\0'), "SQL contains a NUL byte");
    let timer = QueryTimeout::start(db, timeout)?;
    // query() parses a single SELECT. Never execute a SQL preamble supplied by the caller.
    let mut stmt = db.prepare("SELECT * FROM query(?)")?;
    let result = match stmt.query_arrow([sql]) {
        Ok(res) => res,
        Err(err) => {
            if let Some(t) = &timer {
                return Err(t.wrap_error(err));
            }
            return Err(err.into());
        }
    };
    drop(timer);
    output::render(out, result, history, format, no_header)?;
    Ok(())
}

fn parse_format(name: &str) -> Result<Format> {
    match name {
        "table" => Ok(Format::Table),
        "expanded" | "x" => Ok(Format::Expanded),
        "json" => Ok(Format::Json),
        "jsonl" => Ok(Format::Jsonl),
        "tsv" => Ok(Format::Tsv),
        "csv" => Ok(Format::Csv),
        "markdown" | "md" => Ok(Format::Markdown),
        _ => bail!(
            "unknown format {name:?} (expected table, expanded, json, jsonl, tsv, csv, markdown)"
        ),
    }
}

fn run_repl(cli: &Cli, out: &mut impl Write) -> Result<()> {
    let history = cli.resolve_history()?;
    let db = open_db(&history)?;
    let mut format = cli.format();
    let interactive = io::stdin().is_terminal();
    if interactive {
        let rev_label = history.revision.as_deref().map_or("unborn HEAD", |r| {
            if r.len() > 12 && !r.contains("..") {
                &r[..12]
            } else {
                r
            }
        });
        writeln!(
            out,
            "askgit {} ({rev_label}): type SQL ending with ';', or .help / .quit",
            env!("CARGO_PKG_VERSION")
        )?;
        out.flush()?;
    }

    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut buf = String::new();
    let mut line = String::new();
    loop {
        if interactive {
            if buf.is_empty() {
                write!(out, "askgit> ")?;
            } else {
                write!(out, "     -> ")?;
            }
            out.flush()?;
        }
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            if !buf.trim().is_empty() {
                if let Err(err) =
                    run_query(&db, &history, &buf, format, cli.no_header, cli.timeout, out)
                {
                    eprintln!("askgit: {}", format_error(&err));
                }
                out.flush()?;
            }
            if interactive {
                writeln!(out)?;
            }
            break;
        }

        let trimmed = line.trim();
        if buf.is_empty() {
            if trimmed.is_empty() {
                continue;
            }
            if let Some(cmd) = trimmed.strip_prefix('.') {
                let mut parts = cmd.split_whitespace();
                match parts.next().unwrap_or("") {
                    "quit" | "exit" | "q" => break,
                    "help" | "h" => writeln!(out, "{REPL_HELP}")?,
                    "schema" => {
                        let filter = parts.next();
                        if let Err(err) = output::schema(out, format, filter, cli.no_header) {
                            eprintln!("askgit: {}", format_error(&err));
                        }
                    }
                    "expanded" | "x" => {
                        format = if format == Format::Expanded {
                            Format::Table
                        } else {
                            Format::Expanded
                        };
                        let label = if format == Format::Expanded {
                            "on"
                        } else {
                            "off"
                        };
                        writeln!(out, "Expanded display is {label}.")?;
                    }
                    "format" => match parts.next() {
                        Some(name) => match parse_format(name) {
                            Ok(f) => {
                                format = f;
                                writeln!(out, "Output format set to {name}.")?;
                            }
                            Err(err) => eprintln!("askgit: {}", format_error(&err)),
                        },
                        None => {
                            eprintln!(
                                "askgit: usage: .format <table|expanded|json|jsonl|tsv|csv|markdown>"
                            )
                        }
                    },
                    other => eprintln!("askgit: unknown command .{other} (try .help)"),
                }
                out.flush()?;
                continue;
            }
        }

        buf.push_str(&line);
        if trimmed.ends_with(';') {
            if let Err(err) =
                run_query(&db, &history, &buf, format, cli.no_header, cli.timeout, out)
            {
                eprintln!("askgit: {}", format_error(&err));
            }
            out.flush()?;
            buf.clear();
        }
    }
    Ok(())
}

fn run(cli: &Cli) -> Result<()> {
    let format = cli.format();
    let mut out = BufWriter::new(io::stdout().lock());
    if cli.file.is_none() {
        match cli.args.as_slice() {
            [] => {
                if io::stdin().is_terminal() {
                    run_repl(cli, &mut out)?;
                } else {
                    bail!(
                        "missing SQL query (pass a query, -f FILE, or run interactively in a terminal)"
                    );
                }
            }
            [cmd] if cmd == "schema" => output::schema(&mut out, format, None, cli.no_header)?,
            [cmd, name] if cmd == "schema" => {
                output::schema(&mut out, format, Some(name), cli.no_header)?
            }
            [cmd] if cmd == "version" => output::version(&mut out, format, cli.no_header)?,
            [cmd] if cmd == "completions" => {
                bail!("missing shell name (usage: askgit completions <bash|zsh|fish>)")
            }
            [cmd, shell] if cmd == "completions" => completions::write(&mut out, shell)?,
            [cmd] if cmd == "repl" => run_repl(cli, &mut out)?,
            _ => {
                let sql = cli.load_sql()?;
                let history = cli.resolve_history()?;
                let db = open_db(&history)?;
                run_query(
                    &db,
                    &history,
                    &sql,
                    format,
                    cli.no_header,
                    cli.timeout,
                    &mut out,
                )?;
            }
        }
    } else {
        let sql = cli.load_sql()?;
        let history = cli.resolve_history()?;
        let db = open_db(&history)?;
        run_query(
            &db,
            &history,
            &sql,
            format,
            cli.no_header,
            cli.timeout,
            &mut out,
        )?;
    }
    out.flush()?;
    Ok(())
}

fn is_broken_pipe(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
            || cause
                .downcast_ref::<serde_json::Error>()
                .is_some_and(|e| e.io_error_kind() == Some(io::ErrorKind::BrokenPipe))
    })
}

fn format_error(err: &anyhow::Error) -> String {
    let mut msg = format!("{err:#}");
    if let Some(trimmed) = msg.strip_suffix(": Error code 1: Unknown error code") {
        msg.truncate(trimmed.len());
    }
    if let Some(pos) = msg.find("\n\nLINE 1: SELECT * FROM query(?)") {
        msg.truncate(pos);
    }
    msg.trim_end().to_owned()
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(err) = run(&cli) {
        if is_broken_pipe(&err) {
            return ExitCode::SUCCESS;
        }
        let message = format_error(&err);
        if cli.json || cli.jsonl {
            eprintln!("{}", serde_json::json!({"error": message}));
        } else {
            eprintln!("askgit: {message}");
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
