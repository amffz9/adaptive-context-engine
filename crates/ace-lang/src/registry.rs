//! Language registry and the `extract` entry point. Packet P3 (unit A).
//! Contract: `plans/rust-port/contracts/extraction.md`. Oracle: `parser.ts:2187-2220` (`parseFile`).

use std::cell::RefCell;
use std::rc::Rc;

use ace_core::deviation::{self, Deviation};
use ace_core::extensions::C_FAMILY_EXTENSIONS;
use ace_core::{ImportInfo, ReferenceInfo, SymbolInfo};
use tree_sitter::{Language, Parser};

use crate::macros::{MacroRule, strip_macros};
use crate::references::extract_imports_and_references;
use crate::signatures::cap_signature;
use crate::symbols::{attach_child_symbols, extract_symbols};
use crate::tree::{Ctx, KindTable};

/// The languages this build can extract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LanguageId {
    JavaScript,
    TypeScript,
    Tsx,
    Cpp,
    Json,
    Bash,
    CSharp,
    Css,
    Go,
    Html,
    Java,
    Php,
    Python,
    Rust,
    Scss,
    /// `sql`, `yaml`, `yml`: indexed as files, never any symbols.
    RawText,
}

impl LanguageId {
    fn grammar(self) -> Option<Language> {
        match self {
            LanguageId::JavaScript => Some(tree_sitter_javascript::LANGUAGE.into()),
            LanguageId::TypeScript => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
            LanguageId::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
            LanguageId::Cpp => Some(tree_sitter_cpp::LANGUAGE.into()),
            LanguageId::Json => Some(tree_sitter_json::LANGUAGE.into()),
            LanguageId::Bash => Some(tree_sitter_bash::LANGUAGE.into()),
            LanguageId::CSharp => Some(tree_sitter_c_sharp::LANGUAGE.into()),
            LanguageId::Css => Some(tree_sitter_css::LANGUAGE.into()),
            LanguageId::Go => Some(tree_sitter_go::LANGUAGE.into()),
            LanguageId::Html => Some(tree_sitter_html::LANGUAGE.into()),
            LanguageId::Java => Some(tree_sitter_java::LANGUAGE.into()),
            LanguageId::Php => Some(tree_sitter_php::LANGUAGE_PHP.into()),
            LanguageId::Python => Some(tree_sitter_python::LANGUAGE.into()),
            LanguageId::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
            LanguageId::Scss => Some(tree_sitter_scss::language()),
            LanguageId::RawText => None,
        }
    }

    fn slot(self) -> usize {
        match self {
            LanguageId::JavaScript => 0,
            LanguageId::TypeScript => 1,
            LanguageId::Tsx => 2,
            LanguageId::Cpp => 3,
            LanguageId::Json => 4,
            LanguageId::Bash => 5,
            LanguageId::CSharp => 6,
            LanguageId::Css => 7,
            LanguageId::Go => 8,
            LanguageId::Html => 9,
            LanguageId::Java => 10,
            LanguageId::Php => 11,
            LanguageId::Python => 12,
            LanguageId::Rust => 13,
            LanguageId::Scss => 14,
            LanguageId::RawText => 15,
        }
    }
}

/// What one file yields.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Extraction {
    pub symbols: Vec<SymbolInfo>,
    pub imports: Vec<ImportInfo>,
    pub references: Vec<ReferenceInfo>,
}

/// The language for a lower-case extension without the dot, or `None`.
pub fn language_for_extension(extension: &str) -> Option<LanguageId> {
    Some(match extension {
        "js" | "jsx" | "mjs" | "cjs" => LanguageId::JavaScript,
        "ts" => LanguageId::TypeScript,
        "tsx" => LanguageId::Tsx,
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "h" => LanguageId::Cpp,
        "json" => LanguageId::Json,
        "sh" | "bash" | "zsh" => LanguageId::Bash,
        "cs" => LanguageId::CSharp,
        "css" => LanguageId::Css,
        "go" => LanguageId::Go,
        "html" | "htm" => LanguageId::Html,
        "java" => LanguageId::Java,
        "php" | "phtml" => LanguageId::Php,
        "py" => LanguageId::Python,
        "rs" => LanguageId::Rust,
        "scss" => LanguageId::Scss,
        "sql" | "yaml" | "yml" => LanguageId::RawText,
        _ => return None,
    })
}

/// True when [`language_for_extension`] is `Some`.
pub fn has_language(extension: &str) -> bool {
    language_for_extension(extension).is_some()
}

thread_local! {
    /// One parser per language per thread, created on first use.
    static PARSERS: RefCell<[Option<Parser>; 16]> = const { RefCell::new([const { None }; 16]) };
    /// One kind table per language per thread, created on first use.
    static KIND_TABLES: RefCell<[Option<Rc<KindTable>>; 16]> = const { RefCell::new([const { None }; 16]) };
}

fn kind_table(language: LanguageId) -> Option<Rc<KindTable>> {
    let grammar = language.grammar()?;
    KIND_TABLES.with(|cell| {
        let mut tables = cell.borrow_mut();
        let slot = &mut tables[language.slot()];
        Some(Rc::clone(
            slot.get_or_insert_with(|| Rc::new(KindTable::new(&grammar))),
        ))
    })
}

fn parse(language: LanguageId, units: &[u16]) -> Option<tree_sitter::Tree> {
    let grammar = language.grammar()?;
    PARSERS.with(|cell| {
        let mut parsers = cell.borrow_mut();
        let slot = &mut parsers[language.slot()];
        if slot.is_none() {
            let mut parser = Parser::new();
            parser.set_language(&grammar).ok()?;
            *slot = Some(parser);
        }
        let parser = slot.as_mut()?;
        parser.reset();
        if deviation::active(Deviation::X3Chunk) {
            if units.len() > ORACLE_CHUNK_UNITS && has_surrogate(units) {
                deviation::fired(Deviation::X3Chunk);
            }
            parser.parse_utf16_le(units, None)
        } else {
            parser.parse_utf16_le_with_options(&mut |i, _| oracle_chunk(units, i), None, None)
        }
    })
}

/// Whether `units` contain a surrogate (the fire test of deviation `X3-chunk`: over-approximates
/// "a pair lands on a chunk boundary").
fn has_surrogate(units: &[u16]) -> bool {
    units.iter().any(|&u| (0xD800..0xE000).contains(&u))
}

/// Deviation `X3-chunk` off (oracle behaviour; removed at cutover): the oracle's Node binding hands
/// tree-sitter the text in chunks of at most 32,767 UTF-16 units
/// (a 32,768-unit buffer filled by `napi_get_value_string_utf16`, which writes a NUL after the
/// copied units), each starting where tree-sitter asks.
const ORACLE_CHUNK_UNITS: usize = 32 * 1024 - 1;

/// One input chunk as the oracle's binding produces it. tree-sitter's UTF-16 decoder compares a
/// unit index with a byte length, so for a chunk that ends in a lead surrogate it reads one unit
/// past the chunk: the binding's NUL there, not the trail surrogate. Such a chunk is copied with a
/// trailing NUL so the pair splits the same way (oracle defect, reproduced; found on
/// `regex-syntax`'s `sentence_break.rs`, a pair at code unit 32,766).
enum Chunk<'a> {
    Borrowed(&'a [u16]),
    /// The chunk followed by one NUL unit that is not part of it.
    Terminated(Vec<u16>),
}

impl AsRef<[u16]> for Chunk<'_> {
    fn as_ref(&self) -> &[u16] {
        match self {
            Chunk::Borrowed(units) => units,
            Chunk::Terminated(units) => &units[..units.len().saturating_sub(1)],
        }
    }
}

fn oracle_chunk(units: &[u16], start: usize) -> Chunk<'_> {
    let Some(rest) = units.get(start..) else {
        return Chunk::Borrowed(&[]);
    };
    let chunk = &rest[..rest.len().min(ORACLE_CHUNK_UNITS)];
    match chunk.last() {
        Some(&last) if chunk.len() < rest.len() && (0xD800..0xDC00).contains(&last) => {
            let mut copy = Vec::with_capacity(chunk.len() + 1);
            copy.extend_from_slice(chunk);
            copy.push(0);
            Chunk::Terminated(copy)
        }
        _ => Chunk::Borrowed(chunk),
    }
}

/// Extracts one file. `None` for an extension with no language. `macro_rules` apply only to C-family
/// extensions and only when non-empty.
pub fn extract(extension: &str, text: &str, macro_rules: &[MacroRule]) -> Option<Extraction> {
    let language = language_for_extension(extension)?;
    if matches!(language, LanguageId::RawText | LanguageId::Json) {
        // Raw text has no grammar; no table entry matches a JSON node type.
        return Some(Extraction::default());
    }
    let stripped;
    let content = if !macro_rules.is_empty() && C_FAMILY_EXTENSIONS.contains(&extension) {
        stripped = strip_macros(text, macro_rules);
        stripped.as_str()
    } else {
        text
    };
    let mut ctx = Ctx::new(content);
    let Some(tree) = parse(language, &ctx.units) else {
        return Some(Extraction::default());
    };
    if let Some(table) = kind_table(language) {
        ctx = ctx.with_kinds(table);
    }
    let root = tree.root_node();
    let mut symbols = extract_symbols(&ctx, root, None, false, None);
    attach_child_symbols(&mut symbols);
    let symbols: Vec<SymbolInfo> = symbols.into_iter().map(cap_signature).collect();
    let (imports, references) = extract_imports_and_references(&ctx, root, &symbols);
    Some(Extraction {
        symbols,
        imports,
        references,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The oracle's tree-sitter core (node-tree-sitter 0.25.1's vendored C source) is the core of
    /// the `tree-sitter` 0.25.10 crate, not 0.25.1: error recovery differs (found on binary `.ts`
    /// files in WebCorpus; minimized). The oracle reads `[~x<F;` as `(~x) < F`.
    #[test]
    fn error_recovery_matches_the_oracle_core() {
        let ctx = Ctx::new("[~x<F;");
        let tree = parse(LanguageId::TypeScript, &ctx.units).map(|t| t.root_node().to_sexp());
        assert_eq!(
            tree.as_deref(),
            Some(
                "(program (expression_statement (array (binary_expression left: (unary_expression \
                 argument: (identifier)) right: (identifier)) (MISSING \"]\"))))"
            )
        );
    }

    /// Deviation `X3-chunk` (design item 48): a surrogate pair starting at code unit 32,766 sits
    /// on the oracle's chunk boundary. Parsed whole, the char literal lexes and the astral
    /// character is no usage; the oracle path keeps the bogus `usage:𝑥@2:18`.
    #[test]
    fn surrogate_pair_on_the_chunk_boundary_parses_whole() {
        use ace_core::deviation::{ALL, capture, scoped};
        let source = format!(
            "{}\nconst C: char = '\u{1D465}'; pub fn g() -> char {{ f(C) }}\n",
            "/".repeat(32748)
        );
        assert_eq!(source.encode_utf16().position(|u| u == 0xD835), Some(32766));
        let refs = |extraction: Extraction| -> Vec<(String, u32, u32)> {
            extraction
                .references
                .into_iter()
                .map(|r| (r.name, r.line, r.column))
                .collect()
        };
        let only_chunk = ALL & !Deviation::X3Chunk.bit();
        let (fixed, fires) = capture(|| scoped(only_chunk, || extract("rs", &source, &[])));
        assert_eq!(
            refs(fixed.unwrap()),
            [("f".to_owned(), 2, 44), ("C".to_owned(), 2, 46)]
        );
        assert_eq!(fires, [(Deviation::X3Chunk, "-".to_owned())]);
        let oracle = scoped(ALL, || extract("rs", &source, &[])).unwrap();
        assert_eq!(
            refs(oracle),
            [
                ("\u{1D465}".to_owned(), 2, 18),
                ("f".to_owned(), 2, 44),
                ("C".to_owned(), 2, 46)
            ]
        );
    }

    /// Below the chunk size, or with no surrogate, `X3-chunk` changes nothing and does not fire.
    #[test]
    fn whole_text_parse_fires_only_for_long_text_with_surrogates() {
        use ace_core::deviation::{ALL, capture, scoped};
        let only_chunk = ALL & !Deviation::X3Chunk.bit();
        let short = "const S: &str = \"\u{1F600}\"; fn f() {}\n".to_owned();
        let long = format!("{}\nfn f() {{}}\n", "/".repeat(40000));
        for source in [short, long] {
            let (fixed, fires) = capture(|| scoped(only_chunk, || extract("rs", &source, &[])));
            assert!(fires.is_empty(), "{fires:?}");
            assert_eq!(fixed, scoped(ALL, || extract("rs", &source, &[])));
        }
    }

    #[test]
    fn columns_after_astral_characters_count_utf16_units() {
        let extraction = extract("ts", "const s = \"\u{1F600}\u{E9}\"; f(s);\n", &[]).unwrap();
        let usage = extraction
            .references
            .iter()
            .find(|r| r.name == "f")
            .unwrap();
        assert_eq!(usage.column, 18);
    }
}

#[cfg(test)]
mod probe_tmp {
    #[test]
    #[ignore]
    fn blast() {
        use ace_core::deviation::{ALL, scoped, Deviation};
        let root = std::env::var("BLAST_ROOT").unwrap();
        let d = match std::env::var("BLAST_DEV").unwrap().as_str() {
            "doc" => Deviation::X3Doc, "decl" => Deviation::X2Decl, "php" => Deviation::X2Php,
            "scss" => Deviation::X2Scss, _ => Deviation::X3Chunk };
        let mask = ALL & !d.bit();
        let mut stack = vec![std::path::PathBuf::from(&root)];
        let mut stats: std::collections::BTreeMap<String,(usize,usize,usize)> = Default::default();
        let mut samples = 0;
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let name = p.file_name().unwrap().to_string_lossy().to_string();
                if name.starts_with('.') || name == "node_modules" || name == "target" { continue; }
                if p.is_dir() { stack.push(p); continue; }
                let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                if !super::has_language(&ext) { continue; }
                let Ok(bytes) = std::fs::read(&p) else { continue };
                if bytes.iter().take(8000).any(|&b| b == 0) { continue; }
                let src = String::from_utf8_lossy(&bytes).to_string();
                let a = scoped(ALL, || super::extract(&ext, &src, &[])).unwrap();
                let b = scoped(mask, || super::extract(&ext, &src, &[])).unwrap();
                let st = stats.entry(ext.clone()).or_default();
                st.0 += 1;
                if d == Deviation::X3Doc {
                    for (x, y) in a.symbols.iter().zip(&b.symbols) {
                        if x.doc_comment != y.doc_comment {
                            st.1 += 1;
                            if samples < 100000 && std::env::var("BLAST_SHOW").is_ok() {
                                samples += 1;
                                println!("DOC {}:{} {} => {:?}", p.display(), y.line_start, y.name, y.doc_comment.as_deref().unwrap_or("").chars().take(100).collect::<String>());
                            }
                        }
                    }
                } else {
                    let ra: std::collections::HashSet<_> = a.references.iter().map(|r| format!("{:?}", r)).collect();
                    let rb: std::collections::HashSet<_> = b.references.iter().map(|r| format!("{:?}", r)).collect();
                    for r in ra.difference(&rb) { st.1 += 1; if samples < 60 && std::env::var("BLAST_SHOW").is_ok() { samples += 1; println!("DROP {} {r}", p.display()); } }
                    for r in rb.difference(&ra) { st.2 += 1; if samples < 60 && std::env::var("BLAST_SHOW").is_ok() { samples += 1; println!("ADD {} {r}", p.display()); } }
                    if a.imports != b.imports { st.2 += 1000000; }
                }
            }
        }
        for (k, v) in stats { println!("STAT {k} files={} changed/dropped={} added={}", v.0, v.1, v.2); }
    }

    #[test]
    #[ignore]
    fn probe() {
        let ext = std::env::var("PROBE_EXT").unwrap();
        let src = std::fs::read_to_string(std::env::var("PROBE_SRC").unwrap()).unwrap();
        let mask: u64 = std::env::var("PROBE_MASK").map(|m| m.parse().unwrap()).unwrap_or(ace_core::deviation::ALL);
        let (out, fires) = ace_core::deviation::capture(|| ace_core::deviation::scoped(mask, || super::extract(&ext, &src, &[]).unwrap()));
        for s in &out.symbols { println!("S {}", serde_json::to_string(s).unwrap()); }
        for s in &out.imports { println!("I {}", serde_json::to_string(s).unwrap()); }
        for s in &out.references { println!("R {}", serde_json::to_string(s).unwrap()); }
        println!("FIRES {fires:?}");
        if std::env::var("PROBE_SEXP").is_ok() {
            let ctx = super::Ctx::new(&src);
            let t = super::parse(super::language_for_extension(&ext).unwrap(), &ctx.units).unwrap();
            println!("S {}", t.root_node().to_sexp());
        }
    }
}
