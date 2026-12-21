mod changes;
mod commits;
mod git;
mod inspect;
mod output;
mod snapshot;
mod table;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use duckdb::{Config, Connection};
use git::History;
use output::Format;
use std::{
    fs,
    io::{self, BufWriter, Read, Write},
    path::PathBuf,
    process::ExitCode,
};

const AFTER_HELP: &str = "\
Tables (run `askgit schema --json` for full types and descriptions):
  commits(commit_hash, tree_hash, parent_count, author_name, author_email, authored_at, committer_name, committer_email, committed_at, subject, message)
  parents(commit_hash, parent_number, parent_hash)
  changes(commit_hash, parent_hash, path, status, old_hash, new_hash, old_mode, new_mode, additions, deletions)
  files(path, object_hash, object_type, mode)
  refs(ref_name, object_hash, object_type, commit_hash)
  tags(tag_name, tag_hash, target_hash, target_type, tagger_name, tagger_email, tagged_at, message)

Table functions:
  diff(base, head) -> (path, status, old_hash, new_hash, old_mode, new_mode, additions, deletions)
  blame(path, rev := NULL) -> (line_no, commit_hash, original_line_no, original_path, line)
  read_file(path, rev := NULL, max_bytes := 1048576) -> (path, object_hash, size, content)

Examples:
  askgit schema --json
  askgit 'SELECT count(*) FROM commits'
  askgit --tsv -f examples/hot_files.sql
  askgit --rev main..HEAD --jsonl 'SELECT commit_hash, subject FROM commits LIMIT 10'";

const SETUP_SQL: &str = "\
CREATE VIEW commits AS SELECT * FROM git_commits();
CREATE VIEW parents AS SELECT * FROM git_parents();
CREATE VIEW changes AS SELECT * FROM git_changes();
CREATE VIEW files AS SELECT * FROM git_files();
CREATE VIEW refs AS SELECT * FROM git_refs();
CREATE VIEW tags AS SELECT * FROM git_tags();
CREATE MACRO diff(base, head) AS TABLE
  SELECT * FROM git_diff(coalesce(base::VARCHAR, ''), coalesce(head::VARCHAR, ''));
CREATE MACRO blame(path, rev := NULL) AS TABLE
  SELECT * FROM git_blame(coalesce(path::VARCHAR, ''), coalesce(rev::VARCHAR, ''));
CREATE MACRO read_file(path, rev := NULL, max_bytes := 1048576) AS TABLE
  SELECT * FROM git_read_file(coalesce(path::VARCHAR, ''), coalesce(rev::VARCHAR, ''), coalesce(max_bytes::BIGINT, 1048576));
SET temp_directory='';
SET enable_external_access=false;
SET lock_configuration=true;";

#[derive(Parser)]
#[command(version, about, after_help = AFTER_HELP)]
struct Cli {
    /// Local working tree or bare repository
    #[arg(short = 'r', long, default_value = ".")]
    repo: PathBuf,
    /// A commit, branch, tag or two-dot range A..B
    #[arg(long, default_value = "HEAD")]
    rev: String,
    /// Emit a JSON result with column metadata and full object IDs
    #[arg(long, conflicts_with_all = ["jsonl", "tsv", "csv", "expanded"])]
    json: bool,
    /// Emit one compact JSON object per row (NDJSON)
    #[arg(long, conflicts_with_all = ["json", "tsv", "csv", "expanded"])]
    jsonl: bool,
    /// Emit tab-separated values with a header row
    #[arg(long, conflicts_with_all = ["json", "jsonl", "csv", "expanded"])]
    tsv: bool,
    /// Emit RFC 4180 comma-separated values with a header row
    #[arg(long, conflicts_with_all = ["json", "jsonl", "tsv", "expanded"])]
    csv: bool,
    /// Emit one field per line in vertical record format
    #[arg(short = 'x', long, conflicts_with_all = ["json", "jsonl", "tsv", "csv"])]
    expanded: bool,
    /// Read the SQL query from a file, or "-" for stdin
    #[arg(short = 'f', long, value_name = "PATH", conflicts_with = "query")]
    file: Option<PathBuf>,
    /// A single DuckDB SELECT query, "-" for stdin, "schema", or "version"
    #[arg(value_name = "SQL", required_unless_present = "file")]
    query: Option<String>,
}

impl Cli {
    fn format(&self) -> Format {
        if self.json {
            Format::Json
        } else if self.jsonl {
            Format::Jsonl
        } else if self.tsv {
            Format::Tsv
        } else if self.csv {
            Format::Csv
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
        let query = self.query.as_deref().context("missing SQL query")?;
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

fn run(cli: &Cli) -> Result<()> {
    let format = cli.format();
    let mut out = BufWriter::new(io::stdout().lock());
    if cli.file.is_none() && cli.query.as_deref() == Some("schema") {
        output::schema(&mut out, format)?;
    } else if cli.file.is_none() && cli.query.as_deref() == Some("version") {
        output::version(&mut out, format)?;
    } else {
        let sql = cli.load_sql()?;
        ensure!(!sql.contains('\0'), "SQL contains a NUL byte");
        let history = History::resolve(cli.repo.clone(), &cli.rev)?;
        let config = Config::default().enable_autoload_extension(false)?;
        let db =
            Connection::open_in_memory_with_flags(config).context("opening in-memory DuckDB")?;
        table::register::<commits::Commits>(&db, &history)?;
        table::register::<commits::Parents>(&db, &history)?;
        table::register::<changes::Changes>(&db, &history)?;
        table::register::<snapshot::Files>(&db, &history)?;
        table::register::<snapshot::Refs>(&db, &history)?;
        table::register::<snapshot::Tags>(&db, &history)?;
        table::register::<changes::Diff>(&db, &history)?;
        table::register::<inspect::Blame>(&db, &history)?;
        table::register::<inspect::ReadFile>(&db, &history)?;
        db.execute_batch(SETUP_SQL)?;
        // query() parses a single SELECT. Never execute a SQL preamble supplied by the caller.
        let mut stmt = db.prepare("SELECT * FROM query(?)")?;
        let result = stmt.query_arrow([&sql])?;
        output::render(&mut out, result, &history, format)?;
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
