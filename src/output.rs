use crate::{
    changes::{Changes, Diff, DiffHunks, DiffWorktree, SearchDiffs},
    commits::{Commits, Parents, Trailers},
    git::NamedHistory,
    inspect::{Blame, Grep, ReadFile},
    snapshot::{Branches, Files, Refs, Status, Tags, Tree},
    table::{Column, Scan, Schema, Type},
};
use anyhow::{Context, Result, bail};
use comfy_table::{Table, presets::UTF8_FULL_CONDENSED};
use duckdb::{
    Arrow,
    arrow::{
        array::{
            Array, BooleanArray, Int32Array, Int64Array, StringArray, TimestampMicrosecondArray,
        },
        datatypes::DataType,
        util::display::array_value_to_string,
    },
};
use serde_json::{Value, json};
use std::{collections::VecDeque, io::Write, sync::Arc};

const TTY_PREVIEW_EDGE: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Table,
    Expanded,
    Json,
    Jsonl,
    Tsv,
    Csv,
    Markdown,
}

const SKILL_MD: &str = include_str!("../skills/askgit/SKILL.md");

pub fn skill(out: &mut impl Write, format: Format) -> Result<()> {
    match format {
        Format::Json | Format::Jsonl => writeln!(out, "{}", json!({"skill": SKILL_MD}))?,
        _ => out.write_all(SKILL_MD.as_bytes())?,
    }
    Ok(())
}

pub fn version(out: &mut impl Write, format: Format, no_header: bool) -> Result<()> {
    let v = env!("CARGO_PKG_VERSION");
    match format {
        Format::Json | Format::Jsonl => writeln!(out, "{}", json!({"version": v}))?,
        Format::Tsv | Format::Csv => {
            if !no_header {
                writeln!(out, "version")?;
            }
            writeln!(out, "{v}")?;
        }
        Format::Markdown => {
            writeln!(out, "| version |\n| --- |\n| {v} |")?;
        }
        Format::Table | Format::Expanded => writeln!(out, "askgit {v}")?,
    }
    Ok(())
}

const REPOS_SCHEMA: &Schema = &Schema {
    name: "repos",
    signature: None,
    key: &["repo"],
    scope: "Resolved local repositories attached to the current query (one row in single-repo mode, N rows with repeated --repo or --repos-dir).",
    columns: &[
        Column {
            name: "repo",
            ty: Type::Text,
            nullable: false,
            description: "Repository display name (directory basename, disambiguated if repeated)",
        },
        Column {
            name: "path",
            ty: Type::Text,
            nullable: false,
            description: "Canonical repository directory path",
        },
        Column {
            name: "revision",
            ty: Type::Text,
            nullable: true,
            description: "Pinned revision or range, NULL for unborn HEAD",
        },
    ],
};

pub fn schema(
    out: &mut impl Write,
    format: Format,
    filter: Option<&str>,
    no_header: bool,
) -> Result<()> {
    let all_tables = [
        Commits::SCHEMA,
        Changes::SCHEMA,
        Files::SCHEMA,
        Refs::SCHEMA,
        Branches::SCHEMA,
        Parents::SCHEMA,
        Trailers::SCHEMA,
        Tags::SCHEMA,
        Status::SCHEMA,
        REPOS_SCHEMA,
    ];
    let all_functions = [
        Tree::SCHEMA,
        Diff::SCHEMA,
        DiffHunks::SCHEMA,
        DiffWorktree::SCHEMA,
        Blame::SCHEMA,
        ReadFile::SCHEMA,
        Grep::SCHEMA,
        SearchDiffs::SCHEMA,
    ];
    let (tables, functions): (Vec<&Schema>, Vec<&Schema>) = if let Some(raw) = filter {
        let target = raw.trim_end_matches("()");
        let matched_tables: Vec<_> = all_tables
            .into_iter()
            .filter(|s| s.name.eq_ignore_ascii_case(target))
            .collect();
        let matched_functions: Vec<_> = all_functions
            .into_iter()
            .filter(|s| s.name.eq_ignore_ascii_case(target))
            .collect();
        if matched_tables.is_empty() && matched_functions.is_empty() {
            bail!(
                "unknown table or function {raw:?}; run `askgit schema` to list available relations"
            );
        }
        (matched_tables, matched_functions)
    } else {
        (all_tables.to_vec(), all_functions.to_vec())
    };
    match format {
        Format::Json => {
            let table_json: Vec<_> = tables.iter().copied().map(schema_json).collect();
            let func_json: Vec<_> = functions.iter().copied().map(schema_json).collect();
            writeln!(
                out,
                "{}",
                json!({
                    "version": 1,
                    "tables": table_json,
                    "table_functions": func_json,
                })
            )?;
        }
        Format::Jsonl => {
            for (kind, list) in [
                ("table", tables.as_slice()),
                ("table_function", functions.as_slice()),
            ] {
                for s in list {
                    let mut entry = schema_json(s);
                    entry["kind"] = json!(kind);
                    writeln!(out, "{entry}")?;
                }
            }
        }
        Format::Tsv => {
            if !no_header {
                writeln!(out, "kind\trelation\tcolumn\ttype\tnullable\tdescription")?;
            }
            for (kind, list) in [
                ("table", tables.as_slice()),
                ("table_function", functions.as_slice()),
            ] {
                for s in list {
                    let relation = s.signature.unwrap_or(s.name);
                    for c in s.columns {
                        write!(out, "{kind}\t")?;
                        write_tsv_escaped(out, relation)?;
                        write!(out, "\t")?;
                        write_tsv_escaped(out, c.name)?;
                        write!(out, "\t{}\t{}\t", c.sql_type(), c.nullable)?;
                        write_tsv_escaped(out, c.description)?;
                        writeln!(out)?;
                    }
                }
            }
        }
        Format::Csv => {
            if !no_header {
                writeln!(out, "kind,relation,column,type,nullable,description")?;
            }
            for (kind, list) in [
                ("table", tables.as_slice()),
                ("table_function", functions.as_slice()),
            ] {
                for s in list {
                    let relation = s.signature.unwrap_or(s.name);
                    for c in s.columns {
                        write!(out, "{kind},")?;
                        write_csv_escaped(out, relation)?;
                        write!(out, ",")?;
                        write_csv_escaped(out, c.name)?;
                        write!(out, ",{},{},", c.sql_type(), c.nullable)?;
                        write_csv_escaped(out, c.description)?;
                        writeln!(out)?;
                    }
                }
            }
        }
        Format::Markdown => {
            writeln!(
                out,
                "| kind | relation | column | type | nullable | description |"
            )?;
            writeln!(out, "| --- | --- | --- | --- | --- | --- |")?;
            for (kind, list) in [
                ("table", tables.as_slice()),
                ("table_function", functions.as_slice()),
            ] {
                for s in list {
                    let relation = s.signature.unwrap_or(s.name);
                    for c in s.columns {
                        write!(out, "| {kind} | ")?;
                        write_markdown_escaped(out, relation)?;
                        write!(out, " | ")?;
                        write_markdown_escaped(out, c.name)?;
                        write!(out, " | {} | {} | ", c.sql_type(), c.nullable)?;
                        write_markdown_escaped(out, c.description)?;
                        writeln!(out, " |")?;
                    }
                }
            }
        }
        Format::Table | Format::Expanded => {
            for table in tables {
                print_schema(out, table)?;
            }
            for func in functions {
                print_schema(out, func)?;
            }
        }
    }
    Ok(())
}

fn schema_json(table: &Schema) -> Value {
    let columns: Vec<_> = table.columns.iter().map(|c|
        json!({"name":c.name,"type":c.sql_type(),"nullable":c.nullable,"description":c.description})
    ).collect();
    let mut entry = json!({
        "name": table.name,
        "primary_key": table.key,
        "scope": table.scope,
        "columns": columns,
    });
    if let Some(sig) = table.signature {
        entry["signature"] = json!(sig);
    }
    entry
}

fn print_schema(out: &mut impl Write, table: &Schema) -> Result<()> {
    let label = table.signature.unwrap_or(table.name);
    writeln!(out, "{}   {}\n", label, table.scope)?;
    for c in table.columns {
        writeln!(out, "{:<18} {:<13} {}", c.name, c.sql_type(), c.description)?;
    }
    writeln!(out)?;
    Ok(())
}

// Prevent repository-controlled terminal escape sequences in human-readable output.
fn visible(s: &str) -> String {
    let mut text = String::new();
    for c in s.chars() {
        if c.is_control() {
            text.extend(c.escape_default())
        } else {
            text.push(c)
        }
    }
    text
}

fn visible_multiline(s: &str) -> String {
    let trimmed = s.strip_suffix('\n').unwrap_or(s);
    let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
    let mut text = String::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' && chars.peek() == Some(&'\n') {
            continue;
        }
        if c == '\n' {
            text.push('\n');
        } else if c.is_control() {
            text.extend(c.escape_default());
        } else {
            text.push(c);
        }
    }
    text
}

fn char_width(c: char) -> usize {
    let cp = c as u32;
    if cp == 0 {
        return 0;
    }
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x2FFFD
    ) {
        2
    } else {
        1
    }
}

fn display_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

fn truncate_cell(s: &str, max_w: usize) -> String {
    if display_width(s) <= max_w {
        return s.to_owned();
    }
    if max_w == 0 {
        return String::new();
    }
    if max_w == 1 {
        return "…".to_owned();
    }
    let mut out = String::new();
    let mut width = 0;
    for c in s.chars() {
        let cw = char_width(c);
        if width + cw > max_w - 1 {
            break;
        }
        out.push(c);
        width += cw;
    }
    out.push('…');
    out
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
))]
fn ioctl_width() -> Option<usize> {
    use std::os::fd::AsRawFd;

    #[repr(C)]
    struct Winsize {
        _ws_row: u16,
        ws_col: u16,
        _ws_xpixel: u16,
        _ws_ypixel: u16,
    }

    #[cfg(target_os = "linux")]
    const TIOCGWINSZ: std::ffi::c_ulong = 0x5413;
    #[cfg(not(target_os = "linux"))]
    const TIOCGWINSZ: std::ffi::c_ulong = 0x4008_7468;

    unsafe extern "C" {
        fn ioctl(fd: std::ffi::c_int, request: std::ffi::c_ulong, ...) -> std::ffi::c_int;
    }

    let mut ws = Winsize {
        _ws_row: 0,
        ws_col: 0,
        _ws_xpixel: 0,
        _ws_ypixel: 0,
    };
    let fd = std::io::stdout().as_raw_fd();
    // SAFETY: TIOCGWINSZ writes a Winsize struct for the given terminal file descriptor.
    let ok = unsafe { ioctl(fd, TIOCGWINSZ, &mut ws) == 0 };
    (ok && ws.ws_col > 0).then_some(ws.ws_col as usize)
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
)))]
fn ioctl_width() -> Option<usize> {
    None
}

fn terminal_width() -> Option<usize> {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() {
        return None;
    }
    ioctl_width()
        .or_else(|| {
            std::env::var("COLUMNS")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|&w| w > 0)
        })
        .or(Some(80))
}

fn table_width(widths: &[usize]) -> usize {
    widths.iter().sum::<usize>() + 3 * widths.len() + 1
}

fn fit_widths(natural: &[usize], floors: &[usize], budget: usize) -> Vec<usize> {
    let mut widths = natural.to_vec();
    let mut total: usize = widths.iter().sum();
    while total > budget {
        let Some(max_w) = widths
            .iter()
            .zip(floors)
            .filter_map(|(&w, &f)| (w > f).then_some(w))
            .max()
        else {
            break;
        };
        let mut shrunk = false;
        for (w, &f) in widths.iter_mut().zip(floors) {
            if *w == max_w && *w > f && total > budget {
                *w -= 1;
                total -= 1;
                shrunk = true;
            }
        }
        if !shrunk {
            break;
        }
    }
    widths
}

struct TableRows {
    head: Vec<Vec<String>>,
    tail: VecDeque<Vec<String>>,
    total: usize,
    cap: Option<usize>,
}

impl TableRows {
    fn new(cap: Option<usize>) -> Self {
        Self {
            head: Vec::new(),
            tail: VecDeque::new(),
            total: 0,
            cap,
        }
    }

    fn push(&mut self, row: Vec<String>) {
        self.total += 1;
        let Some(edge) = self.cap else {
            self.head.push(row);
            return;
        };
        if self.head.len() < edge {
            self.head.push(row);
        } else {
            if self.tail.len() == edge {
                self.tail.pop_front();
            }
            self.tail.push_back(row);
        }
    }

    fn elided(&self) -> bool {
        self.cap.is_some_and(|edge| self.total > edge * 2)
    }

    fn iter(&self) -> impl Iterator<Item = &Vec<String>> {
        self.head.iter().chain(self.tail.iter())
    }
}

fn use_color() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

fn is_border_char(c: char) -> bool {
    matches!(
        c,
        '┌' | '─' | '┬' | '┐' | '│' | '┆' | '╞' | '═' | '╪' | '╡' | '└' | '┴' | '┘'
    )
}

fn write_styled_table(out: &mut impl Write, rendered: &str, color: bool) -> Result<()> {
    if !color {
        writeln!(out, "{rendered}")?;
        return Ok(());
    }
    for line in rendered.lines() {
        let mut in_dim = false;
        for c in line.chars() {
            let border = is_border_char(c);
            if border && !in_dim {
                out.write_all(b"\x1b[2m")?;
                in_dim = true;
            } else if !border && in_dim {
                out.write_all(b"\x1b[0m")?;
                in_dim = false;
            }
            let mut buf = [0u8; 4];
            out.write_all(c.encode_utf8(&mut buf).as_bytes())?;
        }
        if in_dim {
            out.write_all(b"\x1b[0m")?;
        }
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn write_table_footer(
    out: &mut impl Write,
    rows: &TableRows,
    col_count: usize,
    hidden_cols: usize,
    color: bool,
) -> Result<()> {
    let rows_elided = rows.elided();
    if !rows_elided && hidden_cols == 0 {
        return Ok(());
    }
    let row_word = if rows.total == 1 { "row" } else { "rows" };
    let msg = match (rows_elided, hidden_cols > 0) {
        (true, true) => {
            let edge = rows.cap.unwrap_or(TTY_PREVIEW_EDGE);
            format!(
                "({} {row_word} [showing first/last {edge}], {col_count} columns [{hidden_cols} hidden]; pass LIMIT, -x, or --json)",
                rows.total
            )
        }
        (true, false) => {
            let edge = rows.cap.unwrap_or(TTY_PREVIEW_EDGE);
            format!(
                "({} {row_word}; showing first {edge} and last {edge}; pass LIMIT or --tsv for all rows)",
                rows.total
            )
        }
        (false, true) => format!(
            "({} {row_word}, {col_count} columns: {hidden_cols} hidden; use -x for vertical view or --json for full output)",
            rows.total
        ),
        (false, false) => unreachable!(),
    };
    if color {
        writeln!(out, "\x1b[2m{msg}\x1b[0m")?;
    } else {
        writeln!(out, "{msg}")?;
    }
    Ok(())
}

fn add_preview_rows(
    table: &mut Table,
    rows: &TableRows,
    displayed_cols: usize,
    mut format_row: impl FnMut(&[String]) -> Vec<String>,
) {
    for row in &rows.head {
        table.add_row(format_row(row));
    }
    if rows.elided() {
        table.add_row(vec!["…".to_owned(); displayed_cols]);
    }
    for row in &rows.tail {
        table.add_row(format_row(row));
    }
}

fn render_table(
    out: &mut impl Write,
    headers: &[String],
    rows: &TableRows,
    max_width: Option<usize>,
    color: bool,
) -> Result<()> {
    if headers.is_empty() {
        return Ok(());
    }
    let header_w: Vec<usize> = headers.iter().map(|h| display_width(h)).collect();
    let mut natural_w = header_w.clone();
    for row in rows.iter() {
        for (w, cell) in natural_w.iter_mut().zip(row) {
            *w = (*w).max(display_width(cell));
        }
    }

    let mut table = Table::new();
    table.load_preset(UTF8_FULL_CONDENSED);

    let Some(limit) = max_width.filter(|&w| table_width(&natural_w) > w) else {
        table.set_header(headers);
        add_preview_rows(&mut table, rows, headers.len(), |row| row.to_vec());
        write_styled_table(out, &table.to_string(), color)?;
        write_table_footer(out, rows, headers.len(), 0, color)?;
        return Ok(());
    };

    let floors: Vec<usize> = natural_w
        .iter()
        .zip(&header_w)
        .map(|(&nat, &hdr)| nat.min(hdr.max(10)))
        .collect();

    if headers.len() == 1 || table_width(&floors) <= limit {
        let budget = limit.saturating_sub(3 * headers.len() + 1).max(1);
        let floor_sum: usize = floors.iter().sum();
        let active_floors = if floor_sum <= budget {
            floors
        } else {
            vec![1; headers.len()]
        };
        let widths = fit_widths(&natural_w, &active_floors, budget);
        table.set_header(
            headers
                .iter()
                .zip(&widths)
                .map(|(h, &w)| truncate_cell(h, w)),
        );
        add_preview_rows(&mut table, rows, headers.len(), |row| {
            row.iter()
                .zip(&widths)
                .map(|(c, &w)| truncate_cell(c, w))
                .collect()
        });
        write_styled_table(out, &table.to_string(), color)?;
        write_table_footer(out, rows, headers.len(), 0, color)?;
        return Ok(());
    }

    // Too many columns to fit cleanly: keep outer columns and elide the middle with "…".
    let slot_cost = |c: usize| natural_w[c].min(header_w[c].max(14)) + 3;
    let avail = limit.saturating_sub(5);
    let mut left = vec![0usize];
    let mut right = Vec::new();
    let mut used = slot_cost(0);
    let mut l = 1usize;
    let mut r = headers.len() - 1;
    let mut pick_right = true;
    while l <= r && left.len() + right.len() + 1 < headers.len() {
        let mut progressed = false;
        for _ in 0..2 {
            let candidate = if pick_right { r } else { l };
            let cost = slot_cost(candidate);
            if used + cost <= avail {
                used += cost;
                if pick_right {
                    right.push(r);
                    r = r.saturating_sub(1);
                } else {
                    left.push(l);
                    l += 1;
                }
                pick_right = !pick_right;
                progressed = true;
                break;
            }
            pick_right = !pick_right;
        }
        if !progressed {
            break;
        }
    }
    right.reverse();

    let kept_count = left.len() + right.len();
    let hidden = headers.len() - kept_count;
    let displayed = kept_count + 1;
    let budget = limit.saturating_sub(3 * displayed + 2).max(kept_count);

    let kept: Vec<usize> = left.iter().chain(&right).copied().collect();
    let kept_nat: Vec<usize> = kept.iter().map(|&c| natural_w[c]).collect();
    let kept_hdr: Vec<usize> = kept.iter().map(|&c| header_w[c]).collect();
    let kept_floors = if kept_hdr.iter().sum::<usize>() <= budget {
        kept_hdr
    } else {
        vec![1; kept_count]
    };
    let kept_widths = fit_widths(&kept_nat, &kept_floors, budget);
    let (left_w, right_w) = kept_widths.split_at(left.len());

    let mut hdr_cells = Vec::with_capacity(displayed);
    for (&c, &w) in left.iter().zip(left_w) {
        hdr_cells.push(truncate_cell(&headers[c], w));
    }
    hdr_cells.push("…".to_owned());
    for (&c, &w) in right.iter().zip(right_w) {
        hdr_cells.push(truncate_cell(&headers[c], w));
    }
    table.set_header(hdr_cells);

    add_preview_rows(&mut table, rows, displayed, |row| {
        let mut cells = Vec::with_capacity(displayed);
        for (&c, &w) in left.iter().zip(left_w) {
            cells.push(truncate_cell(&row[c], w));
        }
        cells.push("…".to_owned());
        for (&c, &w) in right.iter().zip(right_w) {
            cells.push(truncate_cell(&row[c], w));
        }
        cells
    });

    write_styled_table(out, &table.to_string(), color)?;
    write_table_footer(out, rows, headers.len(), hidden, color)?;
    Ok(())
}

fn render_expanded(
    out: &mut impl Write,
    result: Arrow<'_>,
    headers: &[String],
    term_width: Option<usize>,
    color: bool,
) -> Result<()> {
    let label_width = headers.iter().map(|h| display_width(h)).max().unwrap_or(0);
    let rule_width = term_width.unwrap_or(72).clamp(40, 100);
    let blank = " ".repeat(label_width);
    let sep = if color { "\x1b[2m│\x1b[0m" } else { "│" };
    let mut record = 0usize;
    for batch in result {
        for row in 0..batch.num_rows() {
            record += 1;
            let title = format!("─[ RECORD {record} ]");
            let dashes = "─".repeat(rule_width.saturating_sub(display_width(&title)).max(3));
            if color {
                writeln!(out, "\x1b[2m{title}{dashes}\x1b[0m")?;
            } else {
                writeln!(out, "{title}{dashes}")?;
            }
            for (header, col) in headers.iter().zip(batch.columns()) {
                let (text, is_null) = match value(col.as_ref(), row)? {
                    Value::String(s) => (visible_multiline(&s), false),
                    Value::Null => ("NULL".into(), true),
                    v => (v.to_string(), false),
                };
                let pad = " ".repeat(label_width.saturating_sub(display_width(header)));
                let mut lines = text.split('\n');
                let first_line = lines.next().unwrap_or("");
                if color {
                    if is_null {
                        writeln!(out, "\x1b[1m{header}\x1b[0m{pad} {sep} \x1b[2mNULL\x1b[0m")?;
                    } else {
                        writeln!(out, "\x1b[1m{header}\x1b[0m{pad} {sep} {first_line}")?;
                    }
                } else {
                    writeln!(out, "{header}{pad} {sep} {first_line}")?;
                }
                for line in lines {
                    writeln!(out, "{blank} {sep} {line}")?;
                }
            }
        }
    }
    if record == 0 {
        if color {
            writeln!(out, "\x1b[2m(0 rows)\x1b[0m")?;
        } else {
            writeln!(out, "(0 rows)")?;
        }
    }
    Ok(())
}

// Keep every TSV row single-line and unambiguous when values contain tabs, newlines or backslashes.
fn write_tsv_escaped(out: &mut impl Write, s: &str) -> Result<()> {
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'\\' => "\\\\",
            b'\t' => "\\t",
            b'\n' => "\\n",
            b'\r' => "\\r",
            _ => continue,
        };
        if start < i {
            out.write_all(&bytes[start..i])?;
        }
        out.write_all(esc.as_bytes())?;
        start = i + 1;
    }
    if start < bytes.len() {
        out.write_all(&bytes[start..])?;
    }
    Ok(())
}

fn write_csv_escaped(out: &mut impl Write, s: &str) -> Result<()> {
    if !s.contains([',', '"', '\n', '\r']) {
        out.write_all(s.as_bytes())?;
        return Ok(());
    }
    out.write_all(b"\"")?;
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'"' {
            if start < i {
                out.write_all(&bytes[start..i])?;
            }
            out.write_all(b"\"\"")?;
            start = i + 1;
        }
    }
    if start < bytes.len() {
        out.write_all(&bytes[start..])?;
    }
    out.write_all(b"\"")?;
    Ok(())
}

fn write_markdown_escaped(out: &mut impl Write, s: &str) -> Result<()> {
    let clean = visible_multiline(s);
    for c in clean.chars() {
        match c {
            '|' => out.write_all(b"\\|")?,
            '\n' => out.write_all(b"<br>")?,
            _ => write!(out, "{c}")?,
        }
    }
    Ok(())
}

fn is_cell_null(col: &dyn Array, row: usize) -> bool {
    matches!(col.data_type(), DataType::Null) || col.is_null(row)
}

fn write_markdown_cell(out: &mut impl Write, col: &dyn Array, row: usize) -> Result<()> {
    if is_cell_null(col, row) {
        return Ok(());
    }
    match value(col, row)? {
        Value::Null => Ok(()),
        Value::String(s) => write_markdown_escaped(out, &s),
        v => {
            write!(out, "{v}")?;
            Ok(())
        }
    }
}

fn write_timestamp(out: &mut impl Write, ts: &TimestampMicrosecondArray, row: usize) -> Result<()> {
    let dt = ts
        .value_as_datetime(row)
        .context("timestamp out of range")?;
    write!(out, "{}Z", dt.format("%Y-%m-%dT%H:%M:%S%.f"))?;
    Ok(())
}

fn write_json_cell(out: &mut impl Write, col: &dyn Array, row: usize) -> Result<()> {
    if is_cell_null(col, row) {
        out.write_all(b"null")?;
        return Ok(());
    }
    let any = col.as_any();
    if let Some(a) = any.downcast_ref::<StringArray>() {
        serde_json::to_writer(&mut *out, a.value(row))?;
        return Ok(());
    }
    if let Some(a) = any.downcast_ref::<Int64Array>() {
        write!(out, "{}", a.value(row))?;
        return Ok(());
    }
    if let Some(a) = any.downcast_ref::<Int32Array>() {
        write!(out, "{}", a.value(row))?;
        return Ok(());
    }
    if let Some(a) = any.downcast_ref::<BooleanArray>() {
        out.write_all(if a.value(row) { b"true" } else { b"false" })?;
        return Ok(());
    }
    if let Some(ts) = any.downcast_ref::<TimestampMicrosecondArray>() {
        out.write_all(b"\"")?;
        write_timestamp(out, ts, row)?;
        out.write_all(b"\"")?;
        return Ok(());
    }
    serde_json::to_writer(&mut *out, &value(col, row)?)?;
    Ok(())
}

fn write_delimited_cell(
    out: &mut impl Write,
    col: &dyn Array,
    row: usize,
    csv: bool,
) -> Result<()> {
    if is_cell_null(col, row) {
        return Ok(());
    }
    let any = col.as_any();
    if let Some(a) = any.downcast_ref::<StringArray>() {
        return if csv {
            write_csv_escaped(out, a.value(row))
        } else {
            write_tsv_escaped(out, a.value(row))
        };
    }
    if let Some(a) = any.downcast_ref::<Int64Array>() {
        write!(out, "{}", a.value(row))?;
        return Ok(());
    }
    if let Some(a) = any.downcast_ref::<Int32Array>() {
        write!(out, "{}", a.value(row))?;
        return Ok(());
    }
    if let Some(a) = any.downcast_ref::<BooleanArray>() {
        out.write_all(if a.value(row) { b"true" } else { b"false" })?;
        return Ok(());
    }
    if let Some(ts) = any.downcast_ref::<TimestampMicrosecondArray>() {
        return write_timestamp(out, ts, row);
    }
    match value(col, row)? {
        Value::Null => Ok(()),
        Value::String(s) => {
            if csv {
                write_csv_escaped(out, &s)
            } else {
                write_tsv_escaped(out, &s)
            }
        }
        v => {
            write!(out, "{v}")?;
            Ok(())
        }
    }
}

fn write_json_row(
    out: &mut impl Write,
    encoded_keys: &[String],
    columns: &[Arc<dyn Array>],
    row: usize,
) -> Result<()> {
    out.write_all(b"{")?;
    for (i, (key, col)) in encoded_keys.iter().zip(columns).enumerate() {
        if i != 0 {
            out.write_all(b",")?;
        }
        out.write_all(key.as_bytes())?;
        write_json_cell(out, col.as_ref(), row)?;
    }
    out.write_all(b"}")?;
    Ok(())
}

fn value(col: &dyn Array, row: usize) -> Result<Value> {
    if is_cell_null(col, row) {
        return Ok(Value::Null);
    }
    // Arrow's default formatter requires a time zone database for named zones.
    // Git timestamps are already UTC instants in microseconds.
    if let Some(ts) = col.as_any().downcast_ref::<TimestampMicrosecondArray>() {
        let dt = ts
            .value_as_datetime(row)
            .context("timestamp out of range")?;

        return Ok(Value::String(format!(
            "{}Z",
            dt.format("%Y-%m-%dT%H:%M:%S%.f")
        )));
    }
    let s = array_value_to_string(col, row)?;
    let ty = col.data_type();
    let numeric = ty.is_integer()
        || ty.is_floating()
        || matches!(ty, DataType::Boolean | DataType::Decimal128(_, 0));
    // Preserve exact text for integers too large to fit in a JSON integer.
    if numeric
        && let Ok(val) = serde_json::from_str::<Value>(&s)
        && (!val.is_f64() || ty.is_floating())
    {
        return Ok(val);
    }
    Ok(Value::String(s))
}

pub fn render(
    out: &mut impl Write,
    result: Arrow<'_>,
    repos: &[NamedHistory],
    format: Format,
    no_header: bool,
) -> Result<()> {
    let schema = result.get_schema();
    let fields = schema.fields();
    let encoded_keys: Vec<String> = if matches!(format, Format::Json | Format::Jsonl) {
        fields
            .iter()
            .map(|f| {
                let mut key = serde_json::to_string(f.name())?;
                key.push(':');
                Ok(key)
            })
            .collect::<Result<_>>()?
    } else {
        Vec::new()
    };
    let headers: Vec<String> = if matches!(format, Format::Table | Format::Expanded) {
        fields.iter().map(|f| visible(f.name())).collect()
    } else {
        Vec::new()
    };
    let term_width = if matches!(format, Format::Table | Format::Expanded) {
        terminal_width()
    } else {
        None
    };
    let color = matches!(format, Format::Table | Format::Expanded) && use_color();
    if format == Format::Expanded {
        return render_expanded(out, result, &headers, term_width, color);
    }
    let mut table_rows = TableRows::new(term_width.map(|_| TTY_PREVIEW_EDGE));
    match format {
        Format::Json => {
            let columns: Vec<_> = fields
                .iter()
                .map(|f| json!({"name":f.name(),"type":f.data_type().to_string()}))
                .collect();
            if repos.len() == 1 {
                let history = &repos[0].history;
                write!(
                    out,
                    "{{\"version\":1,\"repo\":{},\"revision\":{},\"columns\":{},\"rows\":[",
                    json!(history.repo.to_string_lossy()),
                    json!(history.revision),
                    json!(columns)
                )?;
            } else {
                let repo_meta: Vec<_> = repos
                    .iter()
                    .map(|r| {
                        json!({
                            "repo": r.name,
                            "path": r.history.repo.to_string_lossy(),
                            "revision": r.history.revision,
                        })
                    })
                    .collect();
                write!(
                    out,
                    "{{\"version\":1,\"repo\":null,\"revision\":null,\"repos\":{},\"columns\":{},\"rows\":[",
                    json!(repo_meta),
                    json!(columns)
                )?;
            }
        }
        Format::Jsonl | Format::Table | Format::Expanded => {}
        Format::Tsv => {
            if !no_header {
                for (i, field) in fields.iter().enumerate() {
                    if i != 0 {
                        out.write_all(b"\t")?;
                    }
                    write_tsv_escaped(out, field.name())?;
                }
                out.write_all(b"\n")?;
            }
        }
        Format::Csv => {
            if !no_header {
                for (i, field) in fields.iter().enumerate() {
                    if i != 0 {
                        out.write_all(b",")?;
                    }
                    write_csv_escaped(out, field.name())?;
                }
                out.write_all(b"\n")?;
            }
        }
        Format::Markdown => {
            out.write_all(b"|")?;
            for field in fields {
                out.write_all(b" ")?;
                write_markdown_escaped(out, field.name())?;
                out.write_all(b" |")?;
            }
            out.write_all(b"\n|")?;
            for _ in fields {
                out.write_all(b" --- |")?;
            }
            out.write_all(b"\n")?;
        }
    }
    let mut first = true;
    for batch in result {
        for row in 0..batch.num_rows() {
            match format {
                Format::Json => {
                    if !first {
                        out.write_all(b",")?;
                    }
                    first = false;
                    write_json_row(out, &encoded_keys, batch.columns(), row)?;
                }
                Format::Jsonl => {
                    write_json_row(out, &encoded_keys, batch.columns(), row)?;
                    out.write_all(b"\n")?;
                }
                Format::Tsv => {
                    for (i, col) in batch.columns().iter().enumerate() {
                        if i != 0 {
                            out.write_all(b"\t")?;
                        }
                        write_delimited_cell(out, col.as_ref(), row, false)?;
                    }
                    out.write_all(b"\n")?;
                }
                Format::Csv => {
                    for (i, col) in batch.columns().iter().enumerate() {
                        if i != 0 {
                            out.write_all(b",")?;
                        }
                        write_delimited_cell(out, col.as_ref(), row, true)?;
                    }
                    out.write_all(b"\n")?;
                }
                Format::Markdown => {
                    out.write_all(b"|")?;
                    for col in batch.columns() {
                        out.write_all(b" ")?;
                        write_markdown_cell(out, col.as_ref(), row)?;
                        out.write_all(b" |")?;
                    }
                    out.write_all(b"\n")?;
                }
                Format::Table => {
                    let cells = batch
                        .columns()
                        .iter()
                        .map(|col| {
                            Ok(match value(col.as_ref(), row)? {
                                Value::String(s) => visible(&s),
                                Value::Null => "NULL".into(),
                                v => v.to_string(),
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    table_rows.push(cells);
                }
                Format::Expanded => unreachable!(),
            }
        }
    }
    match format {
        Format::Json => writeln!(out, "]}}")?,
        Format::Jsonl | Format::Tsv | Format::Csv | Format::Markdown | Format::Expanded => {}
        Format::Table => render_table(out, &headers, &table_rows, term_width, color)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn make_rows(rows: Vec<Vec<String>>, cap: Option<usize>) -> TableRows {
        let mut tr = TableRows::new(cap);
        for row in rows {
            tr.push(row);
        }
        tr
    }

    #[test]
    fn narrow_table_renders_without_elision() {
        let headers = to_strings(&["path", "commits"]);
        let rows = make_rows(vec![to_strings(&["src/main.rs", "42"])], Some(20));
        let mut buf = Vec::new();
        render_table(&mut buf, &headers, &rows, Some(80), false).unwrap();
        let out = String::from_utf8(buf).unwrap();
        assert!(out.contains("src/main.rs"));
        assert!(!out.contains('…'));
        assert!(!out.contains("hidden"));
    }

    #[test]
    fn wide_cells_truncate_to_fit_terminal_width() {
        let headers = to_strings(&["commit_hash", "subject", "message"]);
        let rows = make_rows(
            vec![to_strings(&[
                "23b323cf75455c3208fcb5b3880183437539b6df",
                "Release v1.1.0 with bundled DuckDB json support",
                &"x".repeat(200),
            ])],
            Some(20),
        );
        let mut buf = Vec::new();
        render_table(&mut buf, &headers, &rows, Some(90), false).unwrap();
        let out = String::from_utf8(buf).unwrap();
        for line in out.lines() {
            assert!(
                display_width(line) <= 90,
                "line exceeded 90 cols ({}): {line}",
                display_width(line)
            );
        }
        assert!(out.contains('…'));
        assert!(!out.contains("hidden"));
    }

    #[test]
    fn many_columns_elide_middle_with_footer_hint() {
        let headers = to_strings(&[
            "commit_hash",
            "tree_hash",
            "parent_count",
            "author_name",
            "author_email",
            "authored_at",
            "committer_name",
            "committer_email",
            "committed_at",
            "subject",
            "message",
        ]);
        let rows = make_rows(
            vec![to_strings(&[
                "23b323cf75455c3208fcb5b3880183437539b6df",
                "73c99355e00ea718ef52ea8e66030f543dd3fb5b",
                "1",
                "Patrick DeVivo",
                "patrick@example.org",
                "2026-12-21T03:49:23Z",
                "Patrick DeVivo",
                "patrick@example.org",
                "2026-12-21T03:49:23Z",
                "Release v1.1.0",
                "Release v1.1.0\\n\\nFull body here",
            ])],
            Some(20),
        );
        let mut buf = Vec::new();
        render_table(&mut buf, &headers, &rows, Some(100), false).unwrap();
        let out = String::from_utf8(buf).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        let footer = lines.last().unwrap();
        assert!(footer.contains("hidden"));
        assert!(footer.contains("-x"));
        for line in &lines[..lines.len() - 1] {
            assert!(
                display_width(line) <= 100,
                "table line exceeded 100 cols ({}): {line}",
                display_width(line)
            );
        }
        assert!(out.contains("commit_hash"));
        assert!(out.contains("message"));
        assert!(out.contains(" ┆ … ┆ "));
    }

    #[test]
    fn tty_row_preview_shows_first_and_last_edges() {
        let headers = to_strings(&["n"]);
        let raw: Vec<Vec<String>> = (1..=55).map(|i| vec![format!("row-{i}")]).collect();
        let rows = make_rows(raw, Some(20));
        assert_eq!(rows.total, 55);
        assert!(rows.elided());
        let mut buf = Vec::new();
        render_table(&mut buf, &headers, &rows, Some(80), true).unwrap();
        let out = String::from_utf8(buf).unwrap();
        assert!(out.contains("row-1"));
        assert!(out.contains("row-20"));
        assert!(!out.contains("row-25"));
        assert!(out.contains("row-36"));
        assert!(out.contains("row-55"));
        assert!(out.contains("55 rows; showing first 20 and last 20"));
        assert!(out.contains("\x1b[2m"));
    }

    #[test]
    fn multiline_sanitizer_preserves_newlines_and_escapes_controls() {
        assert_eq!(
            visible_multiline("line1\r\nline2\x1b[31m\n"),
            "line1\nline2\\u{1b}[31m"
        );
        assert_eq!(visible_multiline("safe\rfake"), "safe\\rfake");
    }
}
