//! Lean loaders for `search` and `ls`: the same rows, read with fewer statements and without the
//! columns the command never looks at.
//!
//! - `search` ranks on a symbol's name, kind, signature, doc comment, parent and lines; it never
//!   reads `children` (a JSON column) or a file's imports. The lean loaders leave both empty and
//!   read candidate files in batches (`IN (...)`) instead of three statements per file.
//! - `ls` prints `kind name (exported)` per symbol: three columns, one pass.
//!
//! Order is what the full loaders give: files in the order asked for, a file's symbols in
//! row-id order (or `lineStart` then row id for the every-file form).

use crate::rows::FileRow;
use crate::{Store, StoreResult};
use ace_core::{FileIndex, ImportInfo, SymbolInfo, SymbolKind};
use std::collections::HashMap;

const LEAN_SYMBOL_COLUMNS: &str = "s.id, s.name, s.kind, s.lineStart, s.lineEnd, s.docComment, s.signature, s.tokens, s.signatureTokens, s.exported, s.parent, s.fileId";
const LEAN_ALL_SYMBOLS: &str = "SELECT s.id, s.name, s.kind, s.lineStart, s.lineEnd, s.docComment, s.signature, s.tokens, s.signatureTokens, s.exported, s.parent, s.fileId FROM symbols s ORDER BY s.id";
const LS_ALL_SYMBOLS: &str = "SELECT fileId, kind, name, exported FROM symbols ORDER BY id";
const LS_FILE_SYMBOLS: &str =
    "SELECT fileId, kind, name, exported FROM symbols WHERE fileId = ?1 ORDER BY id";
const FILE_COUNT: &str = "SELECT COUNT(*) FROM files";

fn kind_of(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<SymbolKind> {
    let text = row.get_ref(column)?.as_str()?;
    SymbolKind::parse(text).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            format!("unknown symbol kind {text:?}").into(),
        )
    })
}

/// A symbol row without `children` (left empty), and its file id.
fn lean_symbol(row: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, SymbolInfo)> {
    Ok((
        row.get(11)?,
        SymbolInfo {
            id: Some(row.get(0)?),
            name: row.get(1)?,
            kind: kind_of(row, 2)?,
            line_start: row.get(3)?,
            line_end: row.get(4)?,
            doc_comment: row.get(5)?,
            signature: row.get(6)?,
            tokens: row.get(7)?,
            signature_tokens: row.get(8)?,
            children: Vec::new(),
            exported: row.get::<_, i64>(9)? == 1,
            parent: row.get(10)?,
        },
    ))
}

/// A symbol with only what `ls` prints.
fn ls_symbol(row: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, SymbolInfo)> {
    Ok((
        row.get(0)?,
        SymbolInfo {
            id: None,
            name: row.get(2)?,
            kind: kind_of(row, 1)?,
            line_start: 0,
            line_end: 0,
            doc_comment: None,
            signature: String::new(),
            tokens: 0,
            signature_tokens: 0,
            children: Vec::new(),
            exported: row.get::<_, i64>(3)? == 1,
            parent: None,
        },
    ))
}

fn id_list(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

impl Store {
    /// The files with these ids in the given order (missing ids skipped), symbols in row-id
    /// order without `children`, no imports.
    pub(crate) fn lean_files_by_ids(&self, ids: &[i64]) -> StoreResult<Vec<FileIndex>> {
        let mut rows: HashMap<i64, FileRow> = HashMap::with_capacity(ids.len());
        let mut symbols: HashMap<i64, Vec<SymbolInfo>> = HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(500) {
            let list = id_list(chunk);
            {
                let mut statement = self.conn.prepare(&format!(
                    "SELECT f.id, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed, f.parsed FROM files f WHERE f.id IN ({list})"
                ))?;
                for row in statement.query_map([], FileRow::from_row)? {
                    let row = row?;
                    rows.insert(row.id, row);
                }
            }
            let mut statement = self.conn.prepare(&format!(
                "SELECT {LEAN_SYMBOL_COLUMNS} FROM symbols s WHERE s.fileId IN ({list}) ORDER BY s.fileId, s.id"
            ))?;
            for row in statement.query_map([], lean_symbol)? {
                let (file_id, symbol) = row?;
                symbols.entry(file_id).or_default().push(symbol);
            }
        }
        Ok(ids
            .iter()
            .filter_map(|id| {
                rows.remove(id).map(|row| {
                    let symbols = symbols.remove(id).unwrap_or_default();
                    row.into_index(symbols, Vec::<ImportInfo>::new(), Vec::new())
                })
            })
            .collect())
    }

    /// Every file in id order, symbols by `lineStart` then row id, without `children` or imports.
    pub(crate) fn lean_all_files(&self) -> StoreResult<Vec<FileIndex>> {
        let files: Vec<FileRow> = {
            let mut statement = self.stmt(crate::sql::ALL_FILES_BY_ID)?;
            let rows = statement.query_map([], FileRow::from_row)?;
            rows.collect::<Result<_, _>>()?
        };
        let mut symbols: HashMap<i64, Vec<SymbolInfo>> = HashMap::with_capacity(files.len());
        {
            let mut statement = self.stmt(LEAN_ALL_SYMBOLS)?;
            for row in statement.query_map([], lean_symbol)? {
                let (file_id, symbol) = row?;
                symbols.entry(file_id).or_default().push(symbol);
            }
        }
        Ok(files
            .into_iter()
            .map(|row| {
                // Read in row-id order; the stable sort gives `ORDER BY lineStart, id`.
                let mut symbols = symbols.remove(&row.id).unwrap_or_default();
                symbols.sort_by_key(|symbol| symbol.line_start);
                row.into_index(symbols, Vec::new(), Vec::new())
            })
            .collect())
    }

    /// For each of `rows`, its symbols as `ls` prints them (kind, name, exported), in row-id order.
    pub(crate) fn ls_symbols(
        &self,
        rows: &[FileRow],
    ) -> StoreResult<HashMap<i64, Vec<SymbolInfo>>> {
        let mut found: HashMap<i64, Vec<SymbolInfo>> = HashMap::with_capacity(rows.len());
        if rows.is_empty() {
            return Ok(found);
        }
        let total: i64 = self.stmt(FILE_COUNT)?.query_row([], |row| row.get(0))?;
        if (rows.len() as i64) * 8 >= total {
            for row in rows {
                found.insert(row.id, Vec::new());
            }
            let mut statement = self.stmt(LS_ALL_SYMBOLS)?;
            for row in statement.query_map([], ls_symbol)? {
                let (file_id, symbol) = row?;
                if let Some(list) = found.get_mut(&file_id) {
                    list.push(symbol);
                }
            }
        } else {
            let mut statement = self.stmt(LS_FILE_SYMBOLS)?;
            for row in rows {
                let list = statement
                    .query_map([row.id], ls_symbol)?
                    .map(|row| row.map(|(_, symbol)| symbol))
                    .collect::<Result<Vec<_>, _>>()?;
                found.insert(row.id, list);
            }
        }
        Ok(found)
    }
}
