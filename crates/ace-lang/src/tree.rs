//! Tree adapter: the node-tree-sitter accessors the oracle uses (`children`, `namedChildren`,
//! `childForFieldName`, `childrenForFieldName`, `text`, positions), over the Rust bindings.
//! Packet P3. Contract: `plans/rust-port/contracts/extraction.md` (unit K).
//!
//! The oracle (node-tree-sitter) parses UTF-16, and tree-sitter's error-recovery costs count
//! bytes, so a UTF-8 parse recovers differently on malformed input. The Rust build therefore
//! parses the same UTF-16 code units: node byte offsets and columns are UTF-16 bytes (two per
//! code unit), mapped back to UTF-8 byte offsets for slicing the `&str` source.

use tree_sitter::Node;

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
