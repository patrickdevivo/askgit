mod changes;
mod commits;
mod completions;
mod git;
mod inspect;
mod output;
mod repl;
mod snapshot;
mod table;

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use duckdb::{Config, Connection};
use git::{History, NamedHistory};
use output::Format;
use std::{
    fs,
    io::{self, BufWriter, IsTerminal, Read, Write},
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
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
  repos(repo, path, revision)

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
  askgit skill                # LLM / agent usage guide (SKILL.md)
  askgit schema commits
  askgit 'SELECT count(*) FROM commits'
  askgit --tsv -f examples/hot_files.sql
  askgit --rev main..HEAD --jsonl 'SELECT commit_hash, subject FROM commits LIMIT 10'
  askgit repl";

const LOCK_SQL: &str = "\
SET temp_directory='';
SET enable_external_access=false;
SET lock_configuration=true;";

const REPL_HELP: &str = "\
Commands:
  .schema [name]        Show all tables/functions or one by name
  .expanded | .x        Toggle vertical record format
  .format <fmt>         Set output format: table, expanded, json, jsonl, tsv, csv, markdown
  .timer [on|off]       Toggle query timing display
  .history              Show recent REPL history
  .help                 Show this help
  .quit | .exit         Exit the REPL
End SQL statements with ';'.";

#[derive(Parser)]
#[command(version, about, after_help = AFTER_HELP)]
struct Cli {
    /// Local working tree or bare repository (repeatable for multi-repo queries)
    #[arg(short = 'r', long = "repo", value_name = "PATH", action = clap::ArgAction::Append)]
    repos: Vec<PathBuf>,
    /// Discover all immediate Git repositories inside DIR for multi-repo queries
    #[arg(long, value_name = "DIR")]
    repos_dir: Option<PathBuf>,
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
    /// SQL query, "-" for stdin, "schema [name]", "skill", "completions <shell>", "version", or "repl"
    #[arg(value_name = "SQL", num_args = 0..=2)]
    args: Vec<String>,
}

impl Cli {
    fn resolve_repos(&self) -> Result<Vec<NamedHistory>> {
        let mut paths = self.repos.clone();
        if let Some(dir) = &self.repos_dir {
            paths.extend(git::discover_repos(dir)?);
        }
        if paths.is_empty() {
            paths.push(PathBuf::from("."));
        }
        let mut histories = Vec::with_capacity(paths.len());
        for path in paths {
            let mut history = if self.all {
                History::resolve_all(path)?
            } else {
                History::resolve(path, self.rev.as_deref().unwrap_or("HEAD"))?
            };
            history.mailmap = self.mailmap;
            history.renames = self.renames;
            history.since = self.since.clone();
            history.until = self.until.clone();
            history.author = self.author.clone();
            history.first_parent = self.first_parent;
            history.paths = self.paths.clone();
            histories.push(history);
        }
        Ok(git::name_repos(histories))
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

fn sql_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn register_repo_tables(db: &Connection, history: &History, suffix: &str) -> Result<()> {
    let name = |base: &str| format!("git_{base}{suffix}");
    table::register_as::<commits::Commits>(db, &name("commits"), history)?;
    table::register_as::<commits::Parents>(db, &name("parents"), history)?;
    table::register_as::<commits::Trailers>(db, &name("trailers"), history)?;
    table::register_as::<changes::Changes>(db, &name("changes"), history)?;
    table::register_as::<snapshot::Files>(db, &name("files"), history)?;
    table::register_as::<snapshot::Tree>(db, &name("tree"), history)?;
    table::register_as::<snapshot::Refs>(db, &name("refs"), history)?;
    table::register_as::<snapshot::Branches>(db, &name("branches"), history)?;
    table::register_as::<snapshot::Tags>(db, &name("tags"), history)?;
    table::register_as::<snapshot::Status>(db, &name("status"), history)?;
    table::register_as::<changes::Diff>(db, &name("diff"), history)?;
    table::register_as::<changes::DiffHunks>(db, &name("diff_hunks"), history)?;
    table::register_as::<changes::DiffWorktree>(db, &name("diff_worktree"), history)?;
    table::register_as::<changes::SearchDiffs>(db, &name("search_diffs"), history)?;
    table::register_as::<inspect::Blame>(db, &name("blame"), history)?;
    table::register_as::<inspect::ReadFile>(db, &name("read_file"), history)?;
    table::register_as::<inspect::Grep>(db, &name("grep"), history)?;
    Ok(())
}

fn build_setup_sql(repos: &[NamedHistory]) -> String {
    use std::fmt::Write as _;
    let mut sql = String::new();

    // Always expose repos(repo, path, revision).
    sql.push_str("CREATE VIEW repos AS ");
    for (i, r) in repos.iter().enumerate() {
        if i > 0 {
            sql.push_str(" UNION ALL ");
        }
        let rev_expr = r
            .history
            .revision
            .as_deref()
            .map_or_else(|| "NULL::VARCHAR".to_owned(), sql_quote);
        let _ = write!(
            sql,
            "SELECT {}::VARCHAR AS repo, {}::VARCHAR AS path, {} AS revision",
            sql_quote(&r.name),
            sql_quote(&r.history.repo.to_string_lossy()),
            rev_expr
        );
    }
    sql.push_str(";\n");

    let view_names = [
        "commits", "parents", "trailers", "changes", "files", "refs", "branches", "tags", "status",
    ];
    let single = repos.len() == 1;
    for view in view_names {
        if single {
            let _ = writeln!(sql, "CREATE VIEW {view} AS SELECT * FROM git_{view}();");
        } else {
            let _ = write!(sql, "CREATE VIEW {view} AS ");
            for (i, r) in repos.iter().enumerate() {
                if i > 0 {
                    sql.push_str(" UNION ALL ");
                }
                let _ = write!(
                    sql,
                    "SELECT {}::VARCHAR AS repo, * FROM git_{view}_{i}()",
                    sql_quote(&r.name)
                );
            }
            sql.push_str(";\n");
        }
    }

    let macro_defs: &[(&str, &str, &str)] = &[
        ("tree", "rev := NULL", "coalesce(rev::VARCHAR, '')"),
        (
            "diff",
            "base, head, renames := false",
            "coalesce(base::VARCHAR, ''), coalesce(head::VARCHAR, ''), CASE WHEN coalesce(renames::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END",
        ),
        (
            "diff_hunks",
            "base, head, path := NULL, renames := false",
            "coalesce(base::VARCHAR, ''), coalesce(head::VARCHAR, ''), coalesce(path::VARCHAR, ''), CASE WHEN coalesce(renames::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END",
        ),
        (
            "diff_worktree",
            "scope := 'unstaged', path := NULL, renames := false",
            "coalesce(scope::VARCHAR, 'unstaged'), coalesce(path::VARCHAR, ''), CASE WHEN coalesce(renames::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END",
        ),
        (
            "blame",
            "path, rev := NULL",
            "coalesce(path::VARCHAR, ''), coalesce(rev::VARCHAR, '')",
        ),
        (
            "read_file",
            "path, rev := NULL, max_bytes := 1048576",
            "coalesce(path::VARCHAR, ''), coalesce(rev::VARCHAR, ''), coalesce(max_bytes::BIGINT, 1048576)",
        ),
        (
            "grep",
            "pattern, rev := NULL, pathspec := NULL, fixed := false, ignore_case := false",
            "coalesce(pattern::VARCHAR, ''), coalesce(rev::VARCHAR, ''), coalesce(pathspec::VARCHAR, ''), CASE WHEN coalesce(fixed::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END, CASE WHEN coalesce(ignore_case::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END",
        ),
        (
            "search_diffs",
            "pattern, regex := false, ignore_case := false",
            "coalesce(pattern::VARCHAR, ''), CASE WHEN coalesce(regex::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END, CASE WHEN coalesce(ignore_case::BOOLEAN, false) THEN 1::BIGINT ELSE 0::BIGINT END",
        ),
    ];

    for (name, params, args) in macro_defs {
        if single {
            let _ = writeln!(
                sql,
                "CREATE MACRO {name}({params}) AS TABLE SELECT * FROM git_{name}({args});"
            );
        } else {
            let _ = write!(sql, "CREATE MACRO {name}({params}) AS TABLE ");
            for (i, r) in repos.iter().enumerate() {
                if i > 0 {
                    sql.push_str(" UNION ALL ");
                }
                let _ = write!(
                    sql,
                    "SELECT {}::VARCHAR AS repo, * FROM git_{name}_{i}({args})",
                    sql_quote(&r.name)
                );
            }
            sql.push_str(";\n");
        }
    }

    sql.push_str(LOCK_SQL);
    sql
}

fn open_db(repos: &[NamedHistory]) -> Result<Connection> {
    let config = Config::default().enable_autoload_extension(false)?;
    let db = Connection::open_in_memory_with_flags(config).context("opening in-memory DuckDB")?;
    if repos.len() == 1 {
        register_repo_tables(&db, &repos[0].history, "")?;
    } else {
        for (i, r) in repos.iter().enumerate() {
            register_repo_tables(&db, &r.history, &format!("_{i}"))?;
        }
    }
    db.execute_batch(&build_setup_sql(repos))?;
    Ok(db)
}

fn run_query(
    db: &Connection,
    repos: &[NamedHistory],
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
    output::render(out, result, repos, format, no_header)?;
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

fn format_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if secs < 1.0 {
        format!("{:.1} ms", secs * 1000.0)
    } else {
        format!("{secs:.3} s")
    }
}

fn run_repl(cli: &Cli, out: &mut impl Write) -> Result<()> {
    let repos = cli.resolve_repos()?;
    let db = open_db(&repos)?;
    let mut format = cli.format();
    let mut show_timer = false;
    let mut hist = repl::HistoryStore::load();
    let interactive = io::stdin().is_terminal();
    if interactive {
        let label = if repos.len() == 1 {
            repos[0]
                .history
                .revision
                .as_deref()
                .map_or("unborn HEAD", |r| {
                    if r.len() > 12 && !r.contains("..") {
                        &r[..12]
                    } else {
                        r
                    }
                })
                .to_owned()
        } else {
            format!("{} repos", repos.len())
        };
        writeln!(
            out,
            "askgit {} ({label}): type SQL ending with ';', or .help / .quit",
            env!("CARGO_PKG_VERSION")
        )?;
        out.flush()?;
    }

    let mut buf = String::new();
    loop {
        let prompt = if buf.is_empty() {
            "askgit> "
        } else {
            "     -> "
        };
        let line = match repl::read_line(prompt, hist.entries(), out)? {
            repl::ReadOutcome::Line(l) => l,
            repl::ReadOutcome::Interrupted => {
                buf.clear();
                continue;
            }
            repl::ReadOutcome::Eof => {
                if !buf.trim().is_empty() {
                    hist.push(&buf);
                    let start = Instant::now();
                    if let Err(err) =
                        run_query(&db, &repos, &buf, format, cli.no_header, cli.timeout, out)
                    {
                        eprintln!("askgit: {}", format_error(&err));
                    } else if show_timer {
                        writeln!(out, "Time: {}", format_elapsed(start.elapsed()))?;
                    }
                    out.flush()?;
                }
                break;
            }
        };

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
                    "timer" => match parts.next() {
                        Some("on") => {
                            show_timer = true;
                            writeln!(out, "Timer is on.")?;
                        }
                        Some("off") => {
                            show_timer = false;
                            writeln!(out, "Timer is off.")?;
                        }
                        None => {
                            show_timer = !show_timer;
                            let label = if show_timer { "on" } else { "off" };
                            writeln!(out, "Timer is {label}.")?;
                        }
                        Some(other) => {
                            eprintln!(
                                "askgit: unknown timer setting {other:?} (expected on or off)"
                            )
                        }
                    },
                    "history" => {
                        for (i, entry) in hist.entries().iter().enumerate() {
                            writeln!(out, "{:>4}  {}", i + 1, entry.replace('\n', " "))?;
                        }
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
            hist.push(&buf);
            let start = Instant::now();
            if let Err(err) = run_query(&db, &repos, &buf, format, cli.no_header, cli.timeout, out)
            {
                eprintln!("askgit: {}", format_error(&err));
            } else if show_timer {
                writeln!(out, "Time: {}", format_elapsed(start.elapsed()))?;
            }
            out.flush()?;
            buf.clear();
        }
    }
    hist.save();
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
            [cmd] if cmd == "skill" => output::skill(&mut out, format)?,
            [cmd] if cmd == "completions" => {
                bail!("missing shell name (usage: askgit completions <bash|zsh|fish>)")
            }
            [cmd, shell] if cmd == "completions" => completions::write(&mut out, shell)?,
            [cmd] if cmd == "repl" => run_repl(cli, &mut out)?,
            _ => {
                let sql = cli.load_sql()?;
                let repos = cli.resolve_repos()?;
                let db = open_db(&repos)?;
                run_query(
                    &db,
                    &repos,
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
        let repos = cli.resolve_repos()?;
        let db = open_db(&repos)?;
        run_query(
            &db,
            &repos,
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
