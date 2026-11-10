//! Row conversion between `ace-core` types and SQL rows (`index-store.ts:639-674`).

use ace_core::{
    FileIndex, ImportBinding, ImportInfo, ReferenceInfo, ReferenceKind, SymbolInfo, SymbolKind,
};
use rusqlite::Row;
use rusqlite::types::Type;

/// Number of columns in `symbol_columns!()`; joined columns start here.
pub(crate) const SYMBOL_WIDTH: usize = 12;
/// Number of columns in `reference_columns!()`; joined columns start here.
pub(crate) const REFERENCE_WIDTH: usize = 7;

/// Reads a non-negative integer column (rusqlite has no infallible `u64` conversion).
pub(crate) fn get_u64(row: &Row<'_>, column: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(column)?;
    u64::try_from(value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Integer, Box::new(error))
    })
}

/// A `u64` as a SQLite integer.
pub(crate) fn to_i64(value: u64) -> crate::StoreResult<i64> {
    i64::try_from(value)
        .map_err(|_| crate::StoreError::Other(format!("{value} does not fit a SQLite integer")))
}

fn bad_column(column: usize, message: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(column, Type::Text, message.into())
}

fn json_strings(row: &Row<'_>, column: usize) -> rusqlite::Result<Vec<String>> {
    let text: String = row.get(column)?;
    serde_json::from_str(&text)
        .map_err(|error| bad_column(column, format!("invalid JSON: {error}")))
}

fn json_bindings(row: &Row<'_>, column: usize) -> rusqlite::Result<Vec<ImportBinding>> {
    let text: String = row.get(column)?;
    // The oracle reads an empty bindings column as `[]` (`row.bindings || "[]"`).
    let text = if text.is_empty() { "[]" } else { text.as_str() };
    serde_json::from_str(text).map_err(|error| bad_column(column, format!("invalid JSON: {error}")))
}

pub(crate) fn symbol_from_row(row: &Row<'_>) -> rusqlite::Result<SymbolInfo> {
    let kind_text: String = row.get(2)?;
    let kind = SymbolKind::parse(&kind_text)
        .ok_or_else(|| bad_column(2, format!("unknown symbol kind {kind_text:?}")))?;
    Ok(SymbolInfo {
        id: Some(row.get(0)?),
        name: row.get(1)?,
        kind,
        line_start: row.get(3)?,
        line_end: row.get(4)?,
        doc_comment: row.get(5)?,
        signature: row.get(6)?,
        tokens: row.get(7)?,
        signature_tokens: row.get(8)?,
        children: json_strings(row, 9)?,
        exported: row.get::<_, i64>(10)? == 1,
        parent: row.get(11)?,
    })
}

/// Bindings always come back as a list (the oracle stores `bindings ?? []`).
pub(crate) fn import_from_row(row: &Row<'_>) -> rusqlite::Result<ImportInfo> {
    Ok(ImportInfo {
        source: row.get(0)?,
        names: json_strings(row, 1)?,
        line: row.get(3)?,
        bindings: Some(json_bindings(row, 2)?),
    })
}

/// The row id with the reference.
pub(crate) fn reference_from_row(row: &Row<'_>) -> rusqlite::Result<(i64, ReferenceInfo)> {
    let kind_text: String = row.get(1)?;
    let kind = match kind_text.as_str() {
        "import" => ReferenceKind::Import,
        "export" => ReferenceKind::Export,
        "usage" => ReferenceKind::Usage,
        "member" => ReferenceKind::Member,
        _ => {
            return Err(bad_column(
                1,
                format!("unknown reference kind {kind_text:?}"),
            ));
        }
    };
    Ok((
        row.get(0)?,
        ReferenceInfo {
            kind,
            name: row.get(2)?,
            line: row.get(3)?,
            column: row.get(4)?,
            source: row.get(5)?,
            context_symbol: row.get(6)?,
        },
    ))
}

pub(crate) fn reference_kind_str(kind: ReferenceKind) -> &'static str {
    match kind {
        ReferenceKind::Import => "import",
        ReferenceKind::Export => "export",
        ReferenceKind::Usage => "usage",
        ReferenceKind::Member => "member",
    }
}

/// One `files` row.
#[derive(Debug, Clone)]
pub(crate) struct FileRow {
    pub id: i64,
    pub file_path: String,
    pub relative_path: String,
    pub file_hash: String,
    pub total_tokens: u32,
    pub last_indexed: i64,
}

impl FileRow {
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<FileRow> {
        Ok(FileRow {
            id: row.get(0)?,
            file_path: row.get(1)?,
            relative_path: row.get(2)?,
            file_hash: row.get(3)?,
            total_tokens: row.get(4)?,
            last_indexed: row.get(5)?,
        })
    }

    pub(crate) fn into_index(
        self,
        symbols: Vec<SymbolInfo>,
        imports: Vec<ImportInfo>,
        references: Vec<ReferenceInfo>,
    ) -> FileIndex {
        FileIndex {
            file_path: self.file_path,
            relative_path: self.relative_path,
            file_hash: self.file_hash,
            total_tokens: self.total_tokens,
            symbols,
            imports,
            references,
            last_indexed: self.last_indexed,
        }
    }
}
