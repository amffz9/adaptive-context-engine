//! Language registry and the `extract` entry point.

use std::cell::RefCell;
use std::rc::Rc;

use ace_core::extensions::C_FAMILY_EXTENSIONS;
use ace_core::{ImportInfo, ReferenceInfo, SymbolInfo};
use tree_sitter::{Language, Parser};

use crate::host::{self, HostFormat};
use crate::macros::{MacroRule, strip_macros};
use crate::preproc::blank_alternate_branches;
use crate::references::extract_imports_and_references;
use crate::signatures::cap_signature;
use crate::symbols::{attach_child_symbols, extract_symbols};
use crate::tree::{Ctx, KindTable};
use crate::{c_soft, kotlin_soft};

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
    Kotlin,
    Php,
    Python,
    Rust,
    Scss,
    /// A host format: its own grammar finds the regions written in other languages.
    Svelte,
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
            LanguageId::Kotlin => Some(tree_sitter_kotlin_ng::LANGUAGE.into()),
            LanguageId::Php => Some(tree_sitter_php::LANGUAGE_PHP.into()),
            LanguageId::Python => Some(tree_sitter_python::LANGUAGE.into()),
            LanguageId::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
            LanguageId::Scss => Some(tree_sitter_scss::language()),
            LanguageId::Svelte => Some(tree_sitter_svelte_ng::LANGUAGE.into()),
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
            LanguageId::Kotlin => 16,
            LanguageId::Svelte => 17,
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
        // `c` covers C (`.c`) and C++ (`.C`); see `extract_file`.
        "c" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "h" => LanguageId::Cpp,
        "json" => LanguageId::Json,
        "sh" | "bash" | "zsh" => LanguageId::Bash,
        "cs" => LanguageId::CSharp,
        "css" => LanguageId::Css,
        "go" => LanguageId::Go,
        "html" | "htm" => LanguageId::Html,
        "java" => LanguageId::Java,
        "kt" | "kts" => LanguageId::Kotlin,
        "php" | "phtml" => LanguageId::Php,
        "py" => LanguageId::Python,
        "rs" => LanguageId::Rust,
        "scss" => LanguageId::Scss,
        "svelte" => LanguageId::Svelte,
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
    static PARSERS: RefCell<[Option<Parser>; 18]> = const { RefCell::new([const { None }; 18]) };
    /// One kind table per language per thread, created on first use.
    static KIND_TABLES: RefCell<[Option<Rc<KindTable>>; 18]> = const { RefCell::new([const { None }; 18]) };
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
        parser.parse_utf16_le(units, None)
    })
}

/// Extracts one file. `None` for an extension with no language. `macro_rules` apply only to C-family
/// extensions and only when non-empty. Host formats (Svelte, HTML) go through [`host::extract`],
/// which extracts the code embedded in them with the other languages.
pub fn extract(extension: &str, text: &str, macro_rules: &[MacroRule]) -> Option<Extraction> {
    extract_dialect(extension, text, macro_rules, Dialect::Default)
}

/// How a language's text is read before parsing, beyond what the extension says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dialect {
    Default,
    /// C source on the C++ grammar: C++-only keywords are names (`c_soft`).
    C,
}

impl Dialect {
    /// [`Dialect::C`] for a path whose extension is exactly `c`. Upper-case `.C` is C++ (the GCC
    /// and Clang convention, on every file system since the name is read, not the disk), and a
    /// `.h` header may be either, so both stay C++.
    fn of_path(relative_path: &str) -> Dialect {
        match relative_path.rsplit_once('.') {
            Some((_, "c")) => Dialect::C,
            _ => Dialect::Default,
        }
    }
}

fn extract_dialect(
    extension: &str,
    text: &str,
    macro_rules: &[MacroRule],
    dialect: Dialect,
) -> Option<Extraction> {
    let language = language_for_extension(extension)?;
    Some(match language {
        LanguageId::Svelte => host::extract(HostFormat::Svelte, text),
        LanguageId::Html => host::extract(HostFormat::Html, text),
        _ => extract_plain(language, extension, text, macro_rules, dialect),
    })
}

/// [`extract`] for a file at `relative_path`, plus what only the file's name says: a Svelte
/// component defines a component named after its file (`Button.svelte` is `Button`), and a
/// lower-case `.c` file is C ([`Dialect::C`]) where `extension`, lower-cased, cannot tell it from
/// a C++ `.C` file.
pub fn extract_file(
    relative_path: &str,
    extension: &str,
    text: &str,
    macro_rules: &[MacroRule],
) -> Option<Extraction> {
    let dialect = match extension {
        "c" => Dialect::of_path(relative_path),
        _ => Dialect::Default,
    };
    let mut extraction = extract_dialect(extension, text, macro_rules, dialect)?;
    if language_for_extension(extension) == Some(LanguageId::Svelte) {
        host::add_component_symbol(&mut extraction, relative_path, text);
    }
    Some(extraction)
}

/// Parses `text` as one language with the input parser, for the host path's tree.
pub(crate) fn parse_text(language: LanguageId, ctx: &Ctx) -> Option<tree_sitter::Tree> {
    parse(language, &ctx.units)
}

/// A context for `text` with `language`'s kind table, for walking a tree from [`parse_text`].
pub(crate) fn ctx_for(language: LanguageId, text: &str) -> Ctx<'_> {
    let ctx = Ctx::new(text);
    match kind_table(language) {
        Some(table) => ctx.with_kinds(table),
        None => ctx,
    }
}

/// Extracts `text` as one language: every language's own path, and the host path's per-region
/// passes. `extension` matters only for C-family macro handling.
pub(crate) fn extract_plain(
    language: LanguageId,
    extension: &str,
    text: &str,
    macro_rules: &[MacroRule],
    dialect: Dialect,
) -> Extraction {
    if matches!(
        language,
        LanguageId::RawText | LanguageId::Json | LanguageId::Svelte
    ) {
        // Raw text has no grammar; no table entry matches a JSON node type; Svelte is only a host.
        return Extraction::default();
    }
    let stripped;
    let content = if !macro_rules.is_empty() && C_FAMILY_EXTENSIONS.contains(&extension) {
        stripped = strip_macros(text, macro_rules);
        stripped.as_str()
    } else {
        text
    };
    let unbranched;
    let content = match C_FAMILY_EXTENSIONS.contains(&extension) {
        true => match blank_alternate_branches(content) {
            Some(blanked) => {
                unbranched = blanked;
                unbranched.as_str()
            }
            None => content,
        },
        false => content,
    };
    let kotlin_rewritten;
    let mut kotlin_restore = false;
    let content = match language == LanguageId::Kotlin {
        true => match kotlin_soft::rewrite(content) {
            Some(rewritten) => {
                kotlin_restore = true;
                kotlin_rewritten = rewritten;
                kotlin_rewritten.as_str()
            }
            None => content,
        },
        false => content,
    };
    let c_rewritten;
    let mut c_restore = false;
    let content = match dialect == Dialect::C && language == LanguageId::Cpp {
        true => match c_soft::rewrite(content) {
            Some(rewritten) => {
                c_restore = true;
                c_rewritten = rewritten;
                c_rewritten.as_str()
            }
            None => content,
        },
        false => content,
    };
    let mut ctx = Ctx::new(content);
    let Some(tree) = parse(language, &ctx.units) else {
        return Extraction::default();
    };
    if let Some(table) = kind_table(language) {
        ctx = ctx.with_kinds(table);
    }
    let mut extraction = extract_tree(&ctx, tree.root_node());
    if kotlin_restore {
        kotlin_soft::restore(
            &mut extraction.symbols,
            &mut extraction.imports,
            &mut extraction.references,
        );
    }
    if c_restore {
        c_soft::restore(
            &mut extraction.symbols,
            &mut extraction.imports,
            &mut extraction.references,
        );
    }
    extraction
}

/// Symbols, imports and references of a parsed tree.
pub(crate) fn extract_tree(ctx: &Ctx, root: tree_sitter::Node) -> Extraction {
    let mut symbols = extract_symbols(ctx, root, None, false, None);
    attach_child_symbols(&mut symbols);
    let symbols: Vec<SymbolInfo> = symbols.into_iter().map(cap_signature).collect();
    let (imports, references) = extract_imports_and_references(ctx, root, &symbols);
    Extraction {
        symbols,
        imports,
        references,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Error recovery of the `tree-sitter` 0.25.10 crate's core on `[~x<F;` (minimized from binary
    /// `.ts` files in WebCorpus): it reads the text as `(~x) < F` in an array with a missing `]`.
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

    /// A long text is parsed whole, so a surrogate pair far into it (here at code unit 32,766) is
    /// one character: the char literal lexes and the astral character is no usage.
    #[test]
    fn surrogate_pair_deep_in_a_long_text_parses_whole() {
        let source = format!(
            "{}\nconst C: char = '\u{1D465}'; pub fn g() -> char {{ f(C) }}\n",
            "/".repeat(32748)
        );
        assert_eq!(source.encode_utf16().position(|u| u == 0xD835), Some(32766));
        let refs: Vec<(String, u32, u32)> = extract("rs", &source, &[])
            .unwrap()
            .references
            .into_iter()
            .map(|r| (r.name, r.line, r.column))
            .collect();
        assert_eq!(refs, [("f".to_owned(), 2, 44), ("C".to_owned(), 2, 46)]);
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
