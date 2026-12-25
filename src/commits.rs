use crate::{
    git::{GitStream, History},
    table::{Column, Scan, Schema, Type, set_i32, set_i64},
};
use anyhow::{Context, Result};
use duckdb::{
    core::{FlatVector, Inserter},
    vtab::BindInfo,
};

macro_rules! fields {
    ($(($name:literal, $fmt:literal, $ty:ident, $description:literal)),+ $(,)?) => {
        const FORMATS:&[&str]=&[$($fmt),+];
        const COLUMNS:&[Column]=&[$(Column{name:$name,ty:Type::$ty,nullable:false,description:$description}),+];
    }
}

fields![
    ("commit_hash", "%H", Text, "Full commit object ID (key)"),
    ("tree_hash", "%T", Text, "Full root tree object ID"),
    (
        "parent_count",
        "%P",
        Integer,
        "Zero for a root, two or more for a merge"
    ),
    ("author_name", "%an", Text, "Original author name"),
    ("author_email", "%ae", Text, "Original author email"),
    (
        "authored_at",
        "%at",
        Timestamp,
        "Author timestamp as a UTC instant"
    ),
    ("committer_name", "%cn", Text, "Original committer name"),
    ("committer_email", "%ce", Text, "Original committer email"),
    (
        "committed_at",
        "%ct",
        Timestamp,
        "Committer timestamp as a UTC instant"
    ),
    ("subject", "%s", Text, "Git subject"),
    (
        "message",
        "%B",
        Text,
        "Complete commit message including subject and line breaks"
    ),
];

pub struct Commits {
    columns: Vec<Type>,
    log: Option<GitStream>,
    offset: i64,
}

fn format_for(id: usize, mailmap: bool) -> Result<&'static str> {
    if mailmap {
        match id {
            3 => return Ok("%aN"),
            4 => return Ok("%aE"),
            6 => return Ok("%cN"),
            7 => return Ok("%cE"),
            _ => {}
        }
    }
    FORMATS.get(id).copied().context("invalid projection")
}

fn projection(ids: Vec<u64>, mailmap: bool) -> Result<(Vec<Type>, String)> {
    let mut types = Vec::new();
    let mut formats = Vec::new();
    for id in ids {
        if id == u64::MAX {
            types.push(Type::Bigint);
            formats.push("%m");
        } else {
            let idx = id as usize;
            types.push(COLUMNS.get(idx).context("invalid projection")?.ty);
            formats.push(format_for(idx, mailmap)?);
        }
    }
    if formats.is_empty() {
        formats.push("%m");
    }
    Ok((types, formats.join("%x00")))
}

impl Scan for Commits {
    const SCHEMA: &'static Schema = &Schema {
        name: "commits",
        signature: None,
        key: &["commit_hash"],
        columns: COLUMNS,
        scope: "One row per reachable commit, including merges. --rev A..B excludes commits reachable from A.",
    };
    type Args = ();
    fn bind(_: &BindInfo, _: &History) -> Result<()> {
        Ok(())
    }
    fn open(history: &History, _: &(), ids: Vec<u64>) -> Result<Self> {
        let (columns, format) = projection(ids, history.mailmap)?;
        let options: &[&str] = if history.mailmap {
            &["--no-patch", "--use-mailmap"]
        } else {
            &["--no-patch"]
        };
        Ok(Self {
            columns,
            log: history.scan(&format, options)?,
            offset: 0,
        })
    }
    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        let Some(log) = &mut self.log else {
            return Ok(0);
        };
        for row in 0..limit {
            if self.columns.is_empty() && log.next_field()?.is_none() {
                return Ok(row);
            }
            for (field, vector) in vectors.iter_mut().enumerate() {
                let Some(value) = log.next_field()? else {
                    anyhow::ensure!(field == 0, "incomplete commit record");
                    return Ok(row);
                };
                match self.columns[field] {
                    Type::Text => vector.insert(row, value),
                    Type::Integer => {
                        set_i32(
                            vector,
                            row,
                            value.split_ascii_whitespace().count().try_into()?,
                        );
                    }
                    Type::Timestamp => {
                        let ts = value
                            .parse::<i64>()?
                            .checked_mul(1_000_000)
                            .context("timestamp overflow")?;
                        set_i64(vector, row, ts);
                    }
                    Type::Bigint => set_i64(vector, row, self.offset),
                    Type::Boolean => unreachable!(),
                }
            }
            self.offset += 1;
        }
        Ok(limit)
    }
}

pub struct Parents {
    ids: Vec<u64>,
    need_commit: bool,
    log: Option<GitStream>,
    commit: String,
    parents_buf: String,
    parent_spans: Vec<(usize, usize)>,
    next_parent: usize,
    offset: i64,
}

impl Scan for Parents {
    const SCHEMA: &'static Schema = &Schema {
        name: "parents",
        signature: None,
        key: &["commit_hash", "parent_number"],
        scope: "One ordered parent edge per reachable commit in --rev. Root commits have zero rows; parents may fall outside A..B.",
        columns: &[
            Column {
                name: "commit_hash",
                ty: Type::Text,
                nullable: false,
                description: "Full child commit object ID",
            },
            Column {
                name: "parent_number",
                ty: Type::Integer,
                nullable: false,
                description: "1-based parent order (1 is first parent)",
            },
            Column {
                name: "parent_hash",
                ty: Type::Text,
                nullable: false,
                description: "Full parent commit object ID",
            },
        ],
    };
    type Args = ();
    fn bind(_: &BindInfo, _: &History) -> Result<()> {
        Ok(())
    }
    fn open(history: &History, _: &(), ids: Vec<u64>) -> Result<Self> {
        for &id in &ids {
            anyhow::ensure!(id == u64::MAX || id < 3, "invalid parents projection");
        }
        let need_commit = ids.contains(&0);
        let format = if need_commit { "%H%x00%P" } else { "%P" };
        Ok(Self {
            ids,
            need_commit,
            log: history.scan(format, &["--no-patch"])?,
            commit: String::new(),
            parents_buf: String::new(),
            parent_spans: Vec::new(),
            next_parent: 0,
            offset: 0,
        })
    }
    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        let Some(log) = &mut self.log else {
            return Ok(0);
        };
        for row in 0..limit {
            while self.next_parent >= self.parent_spans.len() {
                if self.need_commit {
                    let Some(hash) = log.next_field()? else {
                        return Ok(row);
                    };
                    hash.clone_into(&mut self.commit);
                }
                let Some(plist) = log.next_field()? else {
                    anyhow::ensure!(!self.need_commit, "incomplete parents record");
                    return Ok(row);
                };
                plist.clone_into(&mut self.parents_buf);
                self.parent_spans.clear();
                let base = self.parents_buf.as_ptr() as usize;
                for token in self.parents_buf.split_ascii_whitespace() {
                    let start = token.as_ptr() as usize - base;
                    self.parent_spans.push((start, start + token.len()));
                }
                self.next_parent = 0;
            }
            let parent_num: i32 = (self.next_parent + 1).try_into()?;
            let (start, end) = self.parent_spans[self.next_parent];
            let parent_hash = &self.parents_buf[start..end];
            for (&id, v) in self.ids.iter().zip(&mut *vectors) {
                match id {
                    0 => v.insert(row, self.commit.as_str()),
                    1 => set_i32(v, row, parent_num),
                    2 => v.insert(row, parent_hash),
                    u64::MAX => set_i64(v, row, self.offset),
                    _ => anyhow::bail!("invalid parents projection"),
                }
            }
            self.next_parent += 1;
            self.offset += 1;
        }
        Ok(limit)
    }
}

pub struct Trailers {
    ids: Vec<u64>,
    need_commit: bool,
    log: Option<GitStream>,
    commit: String,
    entries: Vec<(String, String)>,
    next_entry: usize,
    offset: i64,
}

impl Scan for Trailers {
    const SCHEMA: &'static Schema = &Schema {
        name: "trailers",
        signature: None,
        key: &["commit_hash", "trailer_number"],
        scope: "One row per commit trailer (such as Co-authored-by or Signed-off-by) across reachable commits in --rev.",
        columns: &[
            Column {
                name: "commit_hash",
                ty: Type::Text,
                nullable: false,
                description: "Full commit object ID",
            },
            Column {
                name: "trailer_number",
                ty: Type::Integer,
                nullable: false,
                description: "1-based trailer order within the commit",
            },
            Column {
                name: "key",
                ty: Type::Text,
                nullable: false,
                description: "Trailer key (for example Co-authored-by)",
            },
            Column {
                name: "value",
                ty: Type::Text,
                nullable: false,
                description: "Unfolded trailer value",
            },
        ],
    };
    type Args = ();

    fn bind(_: &BindInfo, _: &History) -> Result<()> {
        Ok(())
    }

    fn open(history: &History, _: &(), ids: Vec<u64>) -> Result<Self> {
        for &id in &ids {
            anyhow::ensure!(id == u64::MAX || id < 4, "invalid trailers projection");
        }
        let need_commit = ids.contains(&0);
        let format = if need_commit {
            "%H%x00%(trailers:only,unfold,separator=%x1f,key_value_separator=%x1e)"
        } else {
            "%(trailers:only,unfold,separator=%x1f,key_value_separator=%x1e)"
        };
        Ok(Self {
            ids,
            need_commit,
            log: history.scan(format, &["--no-patch"])?,
            commit: String::new(),
            entries: Vec::new(),
            next_entry: 0,
            offset: 0,
        })
    }

    fn fill(&mut self, vectors: &mut [FlatVector], limit: usize) -> Result<usize> {
        let Some(log) = &mut self.log else {
            return Ok(0);
        };
        for row in 0..limit {
            while self.next_entry >= self.entries.len() {
                if self.need_commit {
                    let Some(hash) = log.next_field()? else {
                        return Ok(row);
                    };
                    hash.clone_into(&mut self.commit);
                }
                let Some(raw) = log.next_field()? else {
                    anyhow::ensure!(!self.need_commit, "incomplete trailers record");
                    return Ok(row);
                };
                self.entries.clear();
                self.next_entry = 0;
                if !raw.is_empty() {
                    for pair in raw.split('\x1f') {
                        if let Some((k, v)) = pair.split_once('\x1e') {
                            self.entries.push((k.to_owned(), v.to_owned()));
                        }
                    }
                }
            }
            let num: i32 = (self.next_entry + 1).try_into()?;
            let (key, val) = &self.entries[self.next_entry];
            for (&id, v) in self.ids.iter().zip(&mut *vectors) {
                match id {
                    0 => v.insert(row, self.commit.as_str()),
                    1 => set_i32(v, row, num),
                    2 => v.insert(row, key.as_str()),
                    3 => v.insert(row, val.as_str()),
                    u64::MAX => set_i64(v, row, self.offset),
                    _ => anyhow::bail!("invalid trailers projection"),
                }
            }
            self.next_entry += 1;
            self.offset += 1;
        }
        Ok(limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_request_fields_used_by_query() {
        assert_eq!(projection(vec![4], false).unwrap().1, "%ae");
        assert_eq!(projection(vec![3, 4], true).unwrap().1, "%aN%x00%aE");
        assert_eq!(projection(vec![8, 0], false).unwrap().1, "%ct%x00%H");
        assert_eq!(projection(vec![], false).unwrap().1, "%m");
        assert!(projection(vec![50], false).is_err());
    }
}
