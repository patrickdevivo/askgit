use crate::{
    changes::{Changes, Diff},
    commits::{Commits, Parents},
    git::History,
    inspect::{Blame, ReadFile},
    snapshot::{Files, Refs, Tags},
    table::{Scan, Schema},
};
use anyhow::{Context, Result};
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
use std::{io::Write, sync::Arc};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Table,
    Json,
    Jsonl,
    Tsv,
    Csv,
}

pub fn schema(out: &mut impl Write, format: Format) -> Result<()> {
    let tables = [
        Commits::SCHEMA,
        Changes::SCHEMA,
        Files::SCHEMA,
        Refs::SCHEMA,
        Parents::SCHEMA,
        Tags::SCHEMA,
    ];
    let functions = [Diff::SCHEMA, Blame::SCHEMA, ReadFile::SCHEMA];
    match format {
        Format::Json => {
            writeln!(
                out,
                "{}",
                json!({
                    "version": 1,
                    "tables": tables.map(schema_json),
                    "table_functions": functions.map(schema_json),
                })
            )?;
        }
        Format::Jsonl => {
            for (kind, list) in [("table", tables.as_slice()), ("table_function", &functions)] {
                for s in list {
                    let mut entry = schema_json(s);
                    entry["kind"] = json!(kind);
                    writeln!(out, "{entry}")?;
                }
            }
        }
        Format::Tsv => {
            writeln!(out, "kind\trelation\tcolumn\ttype\tnullable\tdescription")?;
            for (kind, list) in [("table", tables.as_slice()), ("table_function", &functions)] {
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
            writeln!(out, "kind,relation,column,type,nullable,description")?;
            for (kind, list) in [("table", tables.as_slice()), ("table_function", &functions)] {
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
        Format::Table => {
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

fn write_timestamp(out: &mut impl Write, ts: &TimestampMicrosecondArray, row: usize) -> Result<()> {
    let dt = ts
        .value_as_datetime(row)
        .context("timestamp out of range")?;
    write!(out, "{}Z", dt.format("%Y-%m-%dT%H:%M:%S%.f"))?;
    Ok(())
}

fn write_json_cell(out: &mut impl Write, col: &dyn Array, row: usize) -> Result<()> {
    if col.is_null(row) {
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
    if col.is_null(row) {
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
    if col.is_null(row) {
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
    history: &History,
    format: Format,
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
    let mut table = Table::new();
    match format {
        Format::Json => {
            let columns: Vec<_> = fields
                .iter()
                .map(|f| json!({"name":f.name(),"type":f.data_type().to_string()}))
                .collect();
            write!(
                out,
                "{{\"version\":1,\"repo\":{},\"revision\":{},\"columns\":{},\"rows\":[",
                json!(history.repo.to_string_lossy()),
                json!(history.revision),
                json!(columns)
            )?;
        }
        Format::Jsonl => {}
        Format::Tsv => {
            for (i, field) in fields.iter().enumerate() {
                if i != 0 {
                    out.write_all(b"\t")?;
                }
                write_tsv_escaped(out, field.name())?;
            }
            out.write_all(b"\n")?;
        }
        Format::Csv => {
            for (i, field) in fields.iter().enumerate() {
                if i != 0 {
                    out.write_all(b",")?;
                }
                write_csv_escaped(out, field.name())?;
            }
            out.write_all(b"\n")?;
        }
        Format::Table => {
            table
                .load_preset(UTF8_FULL_CONDENSED)
                .set_header(fields.iter().map(|f| visible(f.name())));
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
                    table.add_row(cells);
                }
            }
        }
    }
    match format {
        Format::Json => writeln!(out, "]}}")?,
        Format::Jsonl | Format::Tsv | Format::Csv => {}
        Format::Table => writeln!(out, "{table}")?,
    }
    Ok(())
}
