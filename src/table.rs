//! Shared registration, projection and streaming for local Git scans.
use crate::git::History;
use anyhow::{Context, Result};
use duckdb::{
    Connection,
    core::{DataChunkHandle, FlatVector, LogicalTypeHandle, LogicalTypeId},
    vtab::{BindInfo, InitInfo, TableFunctionInfo, VTab},
};
use std::{marker::PhantomData, sync::Mutex};

#[derive(Clone, Copy)]
pub enum Type {
    Text,
    Integer,
    Bigint,
    Timestamp,
    Boolean,
}
impl Type {
    fn logical(self) -> LogicalTypeId {
        match self {
            Type::Text => LogicalTypeId::Varchar,
            Type::Integer => LogicalTypeId::Integer,
            Type::Bigint => LogicalTypeId::Bigint,
            Type::Timestamp => LogicalTypeId::Timestamp,
            Type::Boolean => LogicalTypeId::Boolean,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Column {
    pub name: &'static str,
    pub ty: Type,
    pub nullable: bool,
    pub description: &'static str,
}
impl Column {
    pub fn sql_type(&self) -> &'static str {
        match self.ty {
            Type::Text => "VARCHAR",
            Type::Integer => "INTEGER",
            Type::Bigint => "BIGINT",
            Type::Timestamp => "TIMESTAMP",
            Type::Boolean => "BOOLEAN",
        }
    }
}

pub struct Schema {
    pub name: &'static str,
    pub signature: Option<&'static str>,
    pub scope: &'static str,
    pub key: &'static [&'static str],
    pub columns: &'static [Column],
}

pub trait Scan: Send + Sized + 'static {
    const SCHEMA: &'static Schema;
    type Args: Send + Sync + 'static;
    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        None
    }
    fn bind(_info: &BindInfo, _history: &History) -> Result<Self::Args>;
    fn open(history: &History, args: &Self::Args, columns: Vec<u64>) -> Result<Self>;
    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize>;
}

struct State<S> {
    scan: S,
    width: usize,
    first: bool,
}

struct Source<S>(PhantomData<S>);
type Callback<T> = Result<T, Box<dyn std::error::Error>>;
impl<S: Scan> VTab for Source<S> {
    type BindData = S::Args;
    type InitData = Mutex<State<S>>;

    fn supports_pushdown() -> bool {
        true
    }
    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        S::parameters()
    }
    fn bind(info: &BindInfo) -> Callback<Self::BindData> {
        for col in S::SCHEMA.columns {
            info.add_result_column(col.name, col.ty.logical().into());
        }
        // SAFETY: register() / register_fn() are the only registration sites.
        // DuckDB owns a cloned History for the lifetime of this function.
        let history =
            unsafe { info.get_extra_info::<History>().as_ref() }.context("missing history")?;
        Ok(S::bind(info, history)?)
    }
    fn init(info: &InitInfo) -> Callback<Self::InitData> {
        let columns = info.get_column_indices();
        // SAFETY: register() / register_fn() own History, and bind() produced S::Args
        // owned by DuckDB for the lifetime of the query. Borrows end in init.
        let history =
            unsafe { info.get_extra_info::<History>().as_ref() }.context("missing history")?;
        let args = unsafe { info.get_bind_data::<S::Args>().as_ref() }.context("missing args")?;
        Ok(Mutex::new(State {
            width: columns.len(),
            scan: S::open(history, args, columns)?,
            first: true,
        }))
    }
    fn func(info: &TableFunctionInfo<Self>, out: &mut DataChunkHandle) -> Callback<()> {
        let mut state = info
            .get_init_data()
            .lock()
            .map_err(|_| "scan lock poisoned")?;
        if out.num_columns() != state.width {
            return Err("unexpected DuckDB vector count".into());
        }
        let mut vectors: Vec<_> = (0..out.num_columns()).map(|i| out.flat_vector(i)).collect();
        let max = if state.first { 64 } else { 1024 };
        let limit = vectors.first().map_or(max, |v| v.capacity().min(max));
        let n = state.scan.fill(&mut vectors, limit)?;
        state.first = false;
        out.set_len(n);
        Ok(())
    }
}

pub fn set_i32(v: &mut FlatVector, row: usize, value: i32) {
    // SAFETY: callers bind the column with Type::Integer and row < vector capacity.
    unsafe {
        v.as_mut_slice::<i32>()[row] = value;
    }
}

pub fn set_i64(v: &mut FlatVector, row: usize, value: i64) {
    // SAFETY: callers bind the column with Type::Bigint/Timestamp (or rowid) and row < capacity.
    unsafe {
        v.as_mut_slice::<i64>()[row] = value;
    }
}

pub fn set_bool(v: &mut FlatVector, row: usize, value: bool) {
    // SAFETY: callers bind the column with Type::Boolean and row < vector capacity.
    unsafe {
        v.as_mut_slice::<bool>()[row] = value;
    }
}

pub fn register_as<S: Scan>(db: &Connection, name: &str, history: &History) -> Result<()> {
    db.register_table_function_with_extra_info::<Source<S>, _>(name, history)?;
    Ok(())
}
