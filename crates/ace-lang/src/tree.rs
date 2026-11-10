//! Tree adapter: the node-tree-sitter accessors the oracle uses (`children`, `namedChildren`,
//! `childForFieldName`, `childrenForFieldName`, `text`, positions), over the Rust bindings.
//! Packet P3. Contract: `plans/rust-port/contracts/extraction.md` (unit K).
//!
//! The oracle parses UTF-16 and reports positions in UTF-16 code units. Rust tree-sitter reports
//! UTF-8 byte offsets, so text is sliced by byte (equivalent, since node bounds fall on character
//! boundaries) and every column is recomputed as `1 + UTF-16 length of the line prefix`.

use ace_core::text::utf16_len;
use tree_sitter::Node;

/// The source text plus its lines split the way the oracle splits them (`/\r?\n/`).
#[derive(Debug)]
pub(crate) struct Ctx<'s> {
    pub src: &'s str,
    pub lines: Vec<&'s str>,
}

impl<'s> Ctx<'s> {
    pub fn new(src: &'s str) -> Self {
        Ctx {
            src,
            lines: split_lines(src),
        }
    }

    /// `node.text`.
    pub fn text(&self, node: Node) -> &'s str {
        self.src.get(node.start_byte()..node.end_byte()).unwrap_or("")
    }

    /// `source.slice(a.startIndex, b.startIndex)` for byte offsets.
    pub fn slice(&self, start: usize, end: usize) -> &'s str {
        if end <= start {
            return "";
        }
        self.src.get(start..end).unwrap_or("")
    }

    /// `node.startPosition.column + 1`, in UTF-16 code units.
    pub fn column(&self, node: Node) -> u32 {
        let byte = node.start_byte();
        let col = node.start_position().column;
        let line_start = byte.saturating_sub(col);
        1 + utf16_len(self.src.get(line_start..byte).unwrap_or("")) as u32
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
    let found = node.children(&mut cursor).find(|c| types.contains(&c.kind()));
    found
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
