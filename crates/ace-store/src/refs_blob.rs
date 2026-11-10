//! References: one row per file holding a compact blob, plus name and source dictionaries
//! (`schema.rs` has the DDL). One row per reference with four secondary indexes made references
//! nearly 90% of the index file and of its build time.
//!
//! - `ref_names(id, name UNIQUE, baseName)`: every distinct reference name once. The name
//!   predicates of `refs` (`= ? COLLATE NOCASE`, `LIKE ? ESCAPE '\' COLLATE NOCASE`) run in SQL
//!   on this table, so their semantics are SQLite's, exactly as on the row schema.
//! - `ref_sources(id, source UNIQUE)`: the same for the `source` column.
//! - `file_refs(fileId PRIMARY KEY, n, data)`: the file's references in extraction order.
//!
//! Row identity and order: the identity of a reference is `(fileId << 32) | position`, so sorting
//! by it gives (file id, extraction order): the order of the oracle's `ORDER BY r.id`, whose
//! reference rows are inserted back to back right after their file row with both ids growing.
//! Dictionary rows left behind by deleted files are never referenced and so never seen; the next
//! bulk build starts the dictionaries afresh.
//!
//! Blob: `varint nameCount`, the file's distinct name ids ascending as `varint` deltas (lets a
//! `refs` scan skip a file without decoding it), `varint contextCount`, then each context symbol
//! (`varint len`, UTF-8 bytes), then per reference: one byte `kind | hasSource << 2 | hasContext << 3`, `varint nameId`,
//! `varint zigzag(line - previousLine)`, `varint column`, `[varint sourceId]`,
//! `[varint contextIndex]`.

use crate::{ReferenceCandidates, ReferenceHit, Store, StoreError, StoreResult, SymbolHit};
use ace_core::relevance::last_qualified_segment;
use ace_core::{ReferenceInfo, ReferenceKind};
use rusqlite::{OptionalExtension, params};
use std::collections::{HashMap, HashSet};

pub(crate) const DELETE_ALL: &str = "
DELETE FROM file_refs;
DELETE FROM ref_sources;
DELETE FROM ref_names;
";

const NAME_ID: &str = "SELECT id FROM ref_names WHERE name = ?1";
const INSERT_NAME: &str = "INSERT INTO ref_names (name, baseName) VALUES (?1, ?2)";
const SOURCE_ID: &str = "SELECT id FROM ref_sources WHERE source = ?1";
const INSERT_SOURCE: &str = "INSERT INTO ref_sources (source) VALUES (?1)";
const INSERT_FILE_REFS: &str = "INSERT INTO file_refs (fileId, n, data) VALUES (?1, ?2, ?3)";
const FILE_REFS: &str = "SELECT data FROM file_refs WHERE fileId = ?1";
const ALL_FILE_REFS: &str = "SELECT r.fileId, f.relativePath, r.data FROM file_refs r JOIN files f ON f.id = r.fileId ORDER BY r.fileId";
const ALL_NAMES: &str = "SELECT id, name FROM ref_names";
const ALL_SOURCES: &str = "SELECT id, source FROM ref_sources";
const NAME_BY_ID: &str = "SELECT name FROM ref_names WHERE id = ?1";
const SOURCE_BY_ID: &str = "SELECT source FROM ref_sources WHERE id = ?1";
const NAMES_EXACT: &str =
    "SELECT id, name FROM ref_names WHERE name = ?1 COLLATE NOCASE OR baseName = ?1 COLLATE NOCASE";
const NAMES_FUZZY: &str =
    "SELECT id, name FROM ref_names WHERE name LIKE ?1 ESCAPE '\\' COLLATE NOCASE";
const SOURCES_EXACT: &str = "SELECT id, source FROM ref_sources WHERE source = ?1 COLLATE NOCASE";
const SOURCES_FUZZY: &str =
    "SELECT id, source FROM ref_sources WHERE source LIKE ?1 ESCAPE '\\' COLLATE NOCASE";

/// Names and sources interned by one writer (a bulk build, or one `replace_file`).
#[derive(Debug, Default)]
pub(crate) struct Interner {
    names: HashMap<String, i64>,
    sources: HashMap<String, i64>,
    /// The dictionary tables held nothing when this interner was made (a bulk build): a miss
    /// needs no lookup.
    pub fresh: bool,
}

impl Interner {
    /// For a bulk build, whose dictionary tables start empty.
    pub(crate) fn fresh() -> Interner {
        Interner {
            fresh: true,
            ..Interner::default()
        }
    }
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn corrupt() -> StoreError {
    StoreError::Other("corrupt reference blob".into())
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> StoreResult<u8> {
        let byte = *self.data.get(self.at).ok_or_else(corrupt)?;
        self.at += 1;
        Ok(byte)
    }

    fn varint(&mut self) -> StoreResult<u64> {
        let mut value = 0u64;
        let mut shift = 0;
        loop {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
            if shift > 63 {
                return Err(corrupt());
            }
        }
    }
}

fn kind_code(kind: ReferenceKind) -> u8 {
    match kind {
        ReferenceKind::Import => 0,
        ReferenceKind::Export => 1,
        ReferenceKind::Usage => 2,
        ReferenceKind::Member => 3,
    }
}

fn kind_of(code: u8) -> ReferenceKind {
    match code & 3 {
        0 => ReferenceKind::Import,
        1 => ReferenceKind::Export,
        2 => ReferenceKind::Usage,
        _ => ReferenceKind::Member,
    }
}

/// One decoded reference before its name and source are resolved.
struct Raw<'a> {
    kind: ReferenceKind,
    name_id: i64,
    line: u32,
    column: u32,
    source_id: Option<i64>,
    context: Option<&'a str>,
}

/// Calls `visit(position, raw)` for each reference of a blob, in extraction order.
fn decode<'a>(
    data: &'a [u8],
    mut visit: impl FnMut(usize, Raw<'a>) -> StoreResult<()>,
) -> StoreResult<()> {
    let mut reader = Reader { data, at: 0 };
    let name_count = reader.varint()?;
    for _ in 0..name_count {
        reader.varint()?;
    }
    let context_count = usize::try_from(reader.varint()?).map_err(|_| corrupt())?;
    let mut contexts: Vec<&'a str> = Vec::with_capacity(context_count.min(1 << 16));
    for _ in 0..context_count {
        // The borrow of `reader` ends with each call; the text borrows `data`.
        let len = usize::try_from(reader.varint()?).map_err(|_| corrupt())?;
        let end = reader.at.checked_add(len).ok_or_else(corrupt)?;
        let bytes = data.get(reader.at..end).ok_or_else(corrupt)?;
        reader.at = end;
        contexts.push(std::str::from_utf8(bytes).map_err(|_| corrupt())?);
    }
    let mut line = 0i64;
    let mut position = 0usize;
    while reader.at < data.len() {
        let head = reader.byte()?;
        let name_id = i64::try_from(reader.varint()?).map_err(|_| corrupt())?;
        let delta = reader.varint()?;
        line += ((delta >> 1) as i64) ^ -((delta & 1) as i64);
        let column = u32::try_from(reader.varint()?).map_err(|_| corrupt())?;
        let source_id = if head & 4 != 0 {
            Some(i64::try_from(reader.varint()?).map_err(|_| corrupt())?)
        } else {
            None
        };
        let context = if head & 8 != 0 {
            let index = usize::try_from(reader.varint()?).map_err(|_| corrupt())?;
            Some(*contexts.get(index).ok_or_else(corrupt)?)
        } else {
            None
        };
        visit(
            position,
            Raw {
                kind: kind_of(head),
                name_id,
                line: u32::try_from(line).map_err(|_| corrupt())?,
                column,
                source_id,
                context,
            },
        )?;
        position += 1;
    }
    Ok(())
}

/// Whether a blob's distinct-name header holds an id marked in `name_hit`.
fn mentions_any(data: &[u8], name_hit: &[bool]) -> StoreResult<bool> {
    let mut reader = Reader { data, at: 0 };
    let count = reader.varint()?;
    let mut id = 0u64;
    for _ in 0..count {
        id += reader.varint()?;
        match usize::try_from(id).ok().and_then(|id| name_hit.get(id)) {
            Some(true) => return Ok(true),
            Some(false) => {}
            // Ids ascend: nothing later can be inside the table.
            None => return Ok(false),
        }
    }
    Ok(false)
}

/// Id-to-text lookups with a cache (names and sources of the references a read returns).
struct Resolver<'s> {
    store: &'s Store,
    names: HashMap<i64, String>,
    sources: HashMap<i64, String>,
}

impl Resolver<'_> {
    fn name(&mut self, id: i64) -> StoreResult<String> {
        if let Some(name) = self.names.get(&id) {
            return Ok(name.clone());
        }
        let name: String = self
            .store
            .stmt(NAME_BY_ID)?
            .query_row([id], |row| row.get(0))?;
        self.names.insert(id, name.clone());
        Ok(name)
    }

    fn source(&mut self, id: i64) -> StoreResult<String> {
        if let Some(source) = self.sources.get(&id) {
            return Ok(source.clone());
        }
        let source: String = self
            .store
            .stmt(SOURCE_BY_ID)?
            .query_row([id], |row| row.get(0))?;
        self.sources.insert(id, source.clone());
        Ok(source)
    }

    fn resolve(&mut self, raw: &Raw<'_>) -> StoreResult<ReferenceInfo> {
        Ok(ReferenceInfo {
            kind: raw.kind,
            name: self.name(raw.name_id)?,
            line: raw.line,
            column: raw.column,
            source: match raw.source_id {
                Some(id) => Some(self.source(id)?),
                None => None,
            },
            context_symbol: raw.context.map(str::to_owned),
        })
    }
}

impl Store {
    fn blob_intern(
        &self,
        cache: &mut HashMap<String, i64>,
        fresh: bool,
        text: &str,
        lookup: &'static str,
        insert_name: bool,
    ) -> StoreResult<i64> {
        if let Some(id) = cache.get(text) {
            return Ok(*id);
        }
        let existing = if fresh {
            None
        } else {
            self.stmt(lookup)?
                .query_row([text], |row| row.get::<_, i64>(0))
                .optional()?
        };
        let id = match existing {
            Some(id) => id,
            None => {
                if insert_name {
                    self.stmt(INSERT_NAME)?
                        .execute(params![text, last_qualified_segment(text)])?;
                } else {
                    self.stmt(INSERT_SOURCE)?.execute([text])?;
                }
                self.conn.last_insert_rowid()
            }
        };
        cache.insert(text.to_owned(), id);
        Ok(id)
    }

    /// Stores a file's references (extraction order kept). Nothing is stored for an empty list.
    pub(crate) fn blob_insert_references(
        &self,
        file_id: i64,
        references: &[ReferenceInfo],
        interner: &mut Interner,
    ) -> StoreResult<()> {
        if references.is_empty() {
            return Ok(());
        }
        let fresh = interner.fresh;
        let mut contexts: HashMap<&str, u64> = HashMap::new();
        let mut head: Vec<u8> = Vec::new();
        let mut body: Vec<u8> = Vec::with_capacity(references.len() * 6);
        let mut context_texts: Vec<&str> = Vec::new();
        let mut distinct: Vec<u64> = Vec::with_capacity(references.len());
        let mut line = 0i64;
        for reference in references {
            let name_id =
                self.blob_intern(&mut interner.names, fresh, &reference.name, NAME_ID, true)?;
            let source_id = match &reference.source {
                Some(source) => Some(self.blob_intern(
                    &mut interner.sources,
                    fresh,
                    source,
                    SOURCE_ID,
                    false,
                )?),
                None => None,
            };
            let context = reference.context_symbol.as_deref().map(|text| {
                let next = contexts.len() as u64;
                *contexts.entry(text).or_insert_with(|| {
                    context_texts.push(text);
                    next
                })
            });
            body.push(
                kind_code(reference.kind)
                    | (u8::from(source_id.is_some()) << 2)
                    | (u8::from(context.is_some()) << 3),
            );
            put_varint(&mut body, name_id as u64);
            distinct.push(name_id as u64);
            let delta = i64::from(reference.line) - line;
            line = i64::from(reference.line);
            put_varint(&mut body, ((delta << 1) ^ (delta >> 63)) as u64);
            put_varint(&mut body, u64::from(reference.column));
            if let Some(id) = source_id {
                put_varint(&mut body, id as u64);
            }
            if let Some(index) = context {
                put_varint(&mut body, index);
            }
        }
        distinct.sort_unstable();
        distinct.dedup();
        put_varint(&mut head, distinct.len() as u64);
        let mut previous = 0u64;
        for id in distinct {
            put_varint(&mut head, id - previous);
            previous = id;
        }
        put_varint(&mut head, context_texts.len() as u64);
        for text in context_texts {
            put_varint(&mut head, text.len() as u64);
            head.extend_from_slice(text.as_bytes());
        }
        head.extend_from_slice(&body);
        self.stmt(INSERT_FILE_REFS)?
            .execute(params![file_id, references.len() as i64, head])?;
        Ok(())
    }

    fn blob_dictionary(&self, sql: &'static str) -> StoreResult<HashMap<i64, String>> {
        let mut statement = self.stmt(sql)?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Every file's references for `for_each_file`: a closure reading one file's list.
    pub(crate) fn blob_reference_reader(
        &self,
    ) -> StoreResult<impl FnMut(i64) -> StoreResult<Vec<ReferenceInfo>> + '_> {
        let mut resolver = Resolver {
            store: self,
            names: self.blob_dictionary(ALL_NAMES)?,
            sources: self.blob_dictionary(ALL_SOURCES)?,
        };
        let mut statement = self.stmt(FILE_REFS)?;
        Ok(move |file_id: i64| {
            let data: Option<Vec<u8>> = statement
                .query_row([file_id], |row| row.get(0))
                .optional()?;
            let mut out = Vec::new();
            if let Some(data) = data {
                decode(&data, |_, raw| {
                    out.push(resolver.resolve(&raw)?);
                    Ok(())
                })?;
            }
            Ok(out)
        })
    }

    /// `reference_candidates` on the blob schema: the same symbols; references matched by name
    /// in identity order, then those matched only by source in identity order.
    pub(crate) fn blob_reference_candidates(
        &self,
        parameter: &str,
        exact: bool,
        symbols: Vec<SymbolHit>,
    ) -> StoreResult<ReferenceCandidates> {
        let (names_sql, sources_sql) = if exact {
            (NAMES_EXACT, SOURCES_EXACT)
        } else {
            (NAMES_FUZZY, SOURCES_FUZZY)
        };
        let mut resolver = Resolver {
            store: self,
            names: HashMap::new(),
            sources: HashMap::new(),
        };
        let mut name_ids: HashSet<i64> = HashSet::new();
        {
            let mut statement = self.stmt(names_sql)?;
            let mut rows = statement.query([parameter])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                name_ids.insert(id);
                resolver.names.insert(id, row.get(1)?);
            }
        }
        let mut source_ids: HashSet<i64> = HashSet::new();
        {
            let mut statement = self.stmt(sources_sql)?;
            let mut rows = statement.query([parameter])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                source_ids.insert(id);
                resolver.sources.insert(id, row.get(1)?);
            }
        }
        // Name ids are small and dense: membership is an array read, not a hash per reference.
        let mut name_hit: Vec<bool> = Vec::new();
        for id in &name_ids {
            if let Ok(id) = usize::try_from(*id) {
                if name_hit.len() <= id {
                    name_hit.resize(id + 1, false);
                }
                name_hit[id] = true;
            }
        }
        let mut by_name: Vec<ReferenceHit> = Vec::new();
        let mut by_source: Vec<ReferenceHit> = Vec::new();
        if !name_ids.is_empty() || !source_ids.is_empty() {
            let mut statement = self.stmt(ALL_FILE_REFS)?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let file_id: i64 = row.get(0)?;
                let path = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
                let data = row.get_ref(2)?.as_blob().map_err(rusqlite::Error::from)?;
                if source_ids.is_empty() && !mentions_any(data, &name_hit)? {
                    continue;
                }
                decode(data, |position, raw| {
                    let named = usize::try_from(raw.name_id)
                        .ok()
                        .and_then(|id| name_hit.get(id))
                        .is_some_and(|hit| *hit);
                    if !named && !raw.source_id.is_some_and(|id| source_ids.contains(&id)) {
                        return Ok(());
                    }
                    let hit = ReferenceHit {
                        row_id: (file_id << 32) | position as i64,
                        relative_path: path.to_owned(),
                        reference: resolver.resolve(&raw)?,
                    };
                    if named {
                        by_name.push(hit);
                    } else {
                        by_source.push(hit);
                    }
                    Ok(())
                })?;
            }
        }
        by_name.append(&mut by_source);
        Ok(ReferenceCandidates {
            symbols,
            references: by_name,
        })
    }
}
