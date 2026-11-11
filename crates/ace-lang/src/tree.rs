//! Tree adapter: the node-tree-sitter accessors the oracle uses (`children`, `namedChildren`,
//! `childForFieldName`, `childrenForFieldName`, `text`, positions), over the Rust bindings.
//! Packet P3. Contract: `plans/rust-port/contracts/extraction.md` (unit K).
//!
//! The oracle (node-tree-sitter) parses UTF-16, and tree-sitter's error-recovery costs count
//! bytes, so a UTF-8 parse recovers differently on malformed input. The Rust build therefore
//! parses the same UTF-16 code units: node byte offsets and columns are UTF-16 bytes (two per
//! code unit), mapped back to UTF-8 byte offsets for slicing the `&str` source.

use std::rc::Rc;

use tree_sitter::{Language, Node};

use crate::tables::{
    IMPORT_NODE_TYPES, NAMED_DECLARATION_TYPES, REFERENCE_IDENTIFIER_TYPES,
    REFERENCE_SKIP_PARENT_TYPES,
};

/// Kind-id keyed facts about one grammar: the kind names (`Node::kind` decodes a C string and
/// validates UTF-8 on every call; this is one array read) and the membership of each kind in the
/// tables the reference pass tests for every node.
#[derive(Debug)]
pub(crate) struct KindTable {
    names: Vec<&'static str>,
    flags: Vec<u8>,
    grammar: Grammar,
}

/// The grammars whose extraction has a registered deviation (`ace_core::deviation`, ids `X1-*`)
/// that must not apply to another grammar defining the same node kind (`record_declaration` in
/// Java and C#, `field_declaration`, `at_rule`, `declaration`). `Other` for every other grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Grammar {
    Java,
    CSharp,
    Rust,
    Go,
    Php,
    Python,
    Css,
    Scss,
    Other,
}

impl Grammar {
    /// Recognises a grammar by node kinds only it defines.
    fn detect(names: &[&str]) -> Grammar {
        let has = |kind: &str| names.contains(&kind);
        if has("annotation_type_declaration") {
            Grammar::Java
        } else if has("indexer_declaration") {
            Grammar::CSharp
        } else if has("impl_item") && has("macro_definition") {
            Grammar::Rust
        } else if has("var_spec") && has("package_clause") {
            Grammar::Go
        } else if has("php_tag") {
            Grammar::Php
        } else if has("type_alias_statement") && has("pattern_list") {
            Grammar::Python
        } else if has("stylesheet") && has("use_statement") {
            Grammar::Scss
        } else if has("stylesheet") {
            Grammar::Css
        } else {
            Grammar::Other
        }
    }
}

/// The kind is in `IMPORT_NODE_TYPES`.
pub(crate) const IS_IMPORT_NODE: u8 = 1;
/// The kind is in `REFERENCE_IDENTIFIER_TYPES`.
pub(crate) const IS_REFERENCE_IDENTIFIER: u8 = 2;
/// The kind is in `REFERENCE_SKIP_PARENT_TYPES`.
pub(crate) const IS_SKIP_PARENT: u8 = 4;
/// The kind is in `NAMED_DECLARATION_TYPES`.
pub(crate) const IS_NAMED_DECLARATION: u8 = 8;
/// The kind extends a C++ qualified name (`isPartOfDefinitionName`'s chain).
pub(crate) const IS_NAME_CHAIN: u8 = 16;

/// The `IS_*` flags of a kind name.
fn flags_of_name(name: &str) -> u8 {
    let mut bits = 0;
    if IMPORT_NODE_TYPES.contains(&name) {
        bits |= IS_IMPORT_NODE;
    }
    if REFERENCE_IDENTIFIER_TYPES.contains(&name) {
        bits |= IS_REFERENCE_IDENTIFIER;
    }
    if REFERENCE_SKIP_PARENT_TYPES.contains(&name) {
        bits |= IS_SKIP_PARENT;
    }
    if NAMED_DECLARATION_TYPES.contains(&name) {
        bits |= IS_NAMED_DECLARATION;
    }
    if matches!(
        name,
        "qualified_identifier" | "template_function" | "template_method" | "destructor_name"
    ) {
        bits |= IS_NAME_CHAIN;
    }
    bits
}

impl KindTable {
    pub(crate) fn new(language: &Language) -> KindTable {
        let count = language.node_kind_count();
        let mut names = Vec::with_capacity(count);
        let mut flags = Vec::with_capacity(count);
        for id in 0..count {
            let name = u16::try_from(id)
                .ok()
                .and_then(|id| language.node_kind_for_id(id))
                .unwrap_or("");
            names.push(name);
            flags.push(flags_of_name(name));
        }
        let grammar = Grammar::detect(&names);
        KindTable {
            names,
            flags,
            grammar,
        }
    }
}

/// The source text, its UTF-16 code units (what is parsed), and its lines split the way the
/// oracle splits them (`/\r?\n/`).
#[derive(Debug)]
pub(crate) struct Ctx<'s> {
    pub src: &'s str,
    pub lines: Vec<&'s str>,
    /// The source as UTF-16 code units, the parser's input.
    pub units: Vec<u16>,
    /// UTF-8 byte offset of each UTF-16 code-unit index (plus one past the end). The second unit
    /// of a surrogate pair maps to the end of the character; node bounds never fall there.
    offsets: Vec<u32>,
    /// The grammar's kind table, set once the language is known.
    kinds: Option<Rc<KindTable>>,
}

impl<'s> Ctx<'s> {
    pub fn new(src: &'s str) -> Self {
        let mut units = Vec::with_capacity(src.len());
        let mut offsets = Vec::with_capacity(src.len() + 1);
        let mut buffer = [0u16; 2];
        for (byte, ch) in src.char_indices() {
            let encoded = ch.encode_utf16(&mut buffer);
            offsets.push(byte as u32);
            if encoded.len() == 2 {
                offsets.push((byte + ch.len_utf8()) as u32);
            }
            units.extend_from_slice(encoded);
        }
        offsets.push(src.len() as u32);
        Ctx {
            src,
            lines: split_lines(src),
            units,
            offsets,
            kinds: None,
        }
    }

    /// Attaches the grammar's kind table (`kind` and `kind_flags` use it; they work without it).
    pub fn with_kinds(mut self, kinds: Rc<KindTable>) -> Self {
        self.kinds = Some(kinds);
        self
    }

    /// The grammar being extracted (`Other` without a kind table).
    pub fn grammar(&self) -> Grammar {
        self.kinds
            .as_ref()
            .map(|table| table.grammar)
            .unwrap_or(Grammar::Other)
    }

    /// `node.type`, without decoding the name.
    pub fn kind(&self, node: Node) -> &'static str {
        match &self.kinds {
            Some(table) => table
                .names
                .get(usize::from(node.kind_id()))
                .copied()
                .unwrap_or_else(|| node.kind()),
            None => node.kind(),
        }
    }

    /// The `IS_*` flags of a node's kind.
    pub fn kind_flags(&self, node: Node) -> u8 {
        match &self.kinds {
            Some(table) => match table.flags.get(usize::from(node.kind_id())) {
                Some(bits) => *bits,
                None => flags_of_name(node.kind()),
            },
            None => flags_of_name(node.kind()),
        }
    }

    /// UTF-8 byte offset for a tree byte offset (UTF-16 bytes).
    fn byte(&self, tree_byte: usize) -> usize {
        self.offsets
            .get(tree_byte / 2)
            .copied()
            .unwrap_or(self.src.len() as u32) as usize
    }

    /// `node.text`.
    pub fn text(&self, node: Node) -> &'s str {
        self.slice(node.start_byte(), node.end_byte())
    }

    /// `source.slice(a.startIndex, b.startIndex)`, given tree byte offsets.
    pub fn slice(&self, start: usize, end: usize) -> &'s str {
        let (start, end) = (self.byte(start), self.byte(end));
        if end <= start {
            return "";
        }
        self.src.get(start..end).unwrap_or("")
    }

    /// `node.startPosition.column + 1`, in UTF-16 code units.
    pub fn column(&self, node: Node) -> u32 {
        (node.start_position().column / 2) as u32 + 1
    }
}

/// `text.split(/\r?\n/)`.
pub(crate) fn split_lines(text: &str) -> Vec<&str> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

/// `node.startPosition.row + 1`.
pub(crate) fn start_line(node: Node) -> u32 {
    node.start_position().row as u32 + 1
}

/// `node.endPosition.row + 1`.
pub(crate) fn end_line(node: Node) -> u32 {
    node.end_position().row as u32 + 1
}

/// `node.children` (anonymous nodes and extras included).
pub(crate) fn children<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}

/// `node.namedChildren`.
pub(crate) fn named_children<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

/// `node.childForFieldName(name)`.
pub(crate) fn field<'t>(node: Node<'t>, name: &str) -> Option<Node<'t>> {
    node.child_by_field_name(name)
}

/// `node.childrenForFieldName(name)`.
pub(crate) fn fields<'t>(node: Node<'t>, name: &str) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.children_by_field_name(name, &mut cursor).collect()
}

/// First child (in `children` order) whose type is one of `types`.
pub(crate) fn find_child<'t>(node: Node<'t>, types: &[&str]) -> Option<Node<'t>> {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .find(|c| types.contains(&c.kind()))
}

/// `findDescendants(node, types)`: every descendant (not the node itself) in pre-order whose
/// type is in `types`. Iterative, so deep trees cannot overflow the stack.
pub(crate) fn find_descendants<'t>(node: Node<'t>, types: &[&str]) -> Vec<Node<'t>> {
    let mut matches = Vec::new();
    let mut stack: Vec<Node<'t>> = children(node).into_iter().rev().collect();
    while let Some(current) = stack.pop() {
        if types.contains(&current.kind()) {
            matches.push(current);
        }
        let mut kids = children(current);
        kids.reverse();
        stack.extend(kids);
    }
    matches
}

/// `node.descendantsOfType(type)[0]`: the first descendant (or the node itself) of that type.
pub(crate) fn first_descendant_of_type<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        if current.kind() == kind {
            return Some(current);
        }
        let mut kids = children(current);
        kids.reverse();
        stack.extend(kids);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grammars_are_recognised_by_their_own_kinds() {
        let cases: Vec<(Language, Grammar)> = vec![
            (tree_sitter_java::LANGUAGE.into(), Grammar::Java),
            (tree_sitter_c_sharp::LANGUAGE.into(), Grammar::CSharp),
            (tree_sitter_rust::LANGUAGE.into(), Grammar::Rust),
            (tree_sitter_go::LANGUAGE.into(), Grammar::Go),
            (tree_sitter_php::LANGUAGE_PHP.into(), Grammar::Php),
            (tree_sitter_python::LANGUAGE.into(), Grammar::Python),
            (tree_sitter_css::LANGUAGE.into(), Grammar::Css),
            (tree_sitter_scss::language(), Grammar::Scss),
            (tree_sitter_javascript::LANGUAGE.into(), Grammar::Other),
            (tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(), Grammar::Other),
            (tree_sitter_typescript::LANGUAGE_TSX.into(), Grammar::Other),
            (tree_sitter_cpp::LANGUAGE.into(), Grammar::Other),
            (tree_sitter_bash::LANGUAGE.into(), Grammar::Other),
            (tree_sitter_html::LANGUAGE.into(), Grammar::Other),
            (tree_sitter_json::LANGUAGE.into(), Grammar::Other),
        ];
        for (language, expected) in cases {
            assert_eq!(KindTable::new(&language).grammar, expected);
        }
        assert_eq!(Ctx::new("x").grammar(), Grammar::Other);
    }
}

#[cfg(test)]
mod tmp_dump {
    fn dump(node: tree_sitter::Node, src: &str, depth: usize, field: Option<&str>, out: &mut String) {
        let text: String = src[node.start_byte() / 2..].chars().take(0).collect();
        let _ = text;
        out.push_str(&format!(
            "{}{}{}{} [{}-{}]\n",
            "  ".repeat(depth),
            field.map(|f| format!("{f}: ")).unwrap_or_default(),
            if node.is_named() { "" } else { "'" },
            node.kind(),
            node.start_position().row + 1,
            node.end_position().row + 1
        ));
        let mut cursor = node.walk();
        let kids: Vec<_> = node.children(&mut cursor).collect();
        for (i, kid) in kids.into_iter().enumerate() {
            let f = node.field_name_for_child(i as u32);
            dump(kid, src, depth + 1, f, out);
        }
    }

    #[test]
    fn tmp_dump_tree() {
        let Ok(file) = std::env::var("ACE_DUMP") else { return };
        let src = std::fs::read_to_string(&file).unwrap();
        let ext = file.rsplit('.').next().unwrap();
        let lang: tree_sitter::Language = match ext {
            "java" => tree_sitter_java::LANGUAGE.into(),
            "cs" => tree_sitter_c_sharp::LANGUAGE.into(),
            "rs" => tree_sitter_rust::LANGUAGE.into(),
            "go" => tree_sitter_go::LANGUAGE.into(),
            "php" => tree_sitter_php::LANGUAGE_PHP.into(),
            "py" => tree_sitter_python::LANGUAGE.into(),
            "css" => tree_sitter_css::LANGUAGE.into(),
            "scss" => tree_sitter_scss::language(),
            _ => panic!(),
        };
        let mut p = tree_sitter::Parser::new();
        p.set_language(&lang).unwrap();
        let tree = p.parse(&src, None).unwrap();
        let mut out = String::new();
        dump(tree.root_node(), &src, 0, None, &mut out);
        eprintln!("{out}");
        let mask = std::env::var("ACE_MASK").ok().map(|m| m.parse::<u64>().unwrap()).unwrap_or(ace_core::deviation::ALL);
        let e = ace_core::deviation::scoped(mask, || crate::registry::extract(ext, &src, &[])).unwrap();
        for s in &e.symbols {
            eprintln!("{:?} {} L{}-{} ^{:?} sig={:?} ch={:?}", s.kind, s.name, s.line_start, s.line_end, s.parent, s.signature, s.children);
        }
        if let Ok(out) = std::env::var("ACE_GOLDEN_OUT") {
            let ids: Vec<String> = std::env::var("ACE_GOLDEN_IDS").unwrap().split(',').map(str::to_owned).collect();
            let v = serde_json::json!({"path": format!("input.{ext}"), "source": src, "macroRules": [], "deviations": ids,
                "expected": {"symbols": e.symbols, "imports": e.imports, "references": e.references}});
            std::fs::write(out, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
        }
        for i in &e.imports { eprintln!("import {:?}", i); }
        for r in &e.references { eprintln!("ref {:?}", r); }
    }
}
