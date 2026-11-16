//! Kotlin extraction on `tests/fixtures/kotlin-project/com/example/Widget.kt`, mirroring
//! `tests/parser-kotlin.test.mjs` (the oracle's Kotlin suite). The fixture is read with LF line
//! endings so a CRLF checkout gives the same documentation comment.

use ace_core::deviation;
use ace_core::{SymbolInfo, SymbolKind};
use ace_lang::{Extraction, extract};

const FIXTURE: &str = include_str!("../../../tests/fixtures/kotlin-project/com/example/Widget.kt");

fn extraction(source: &str, extension: &str) -> Extraction {
    deviation::scoped(deviation::ALL, || extract(extension, source, &[])).expect("Kotlin extracts")
}

fn fixture() -> Extraction {
    extraction(&FIXTURE.replace("\r\n", "\n"), "kt")
}

fn pick<'a>(symbols: &'a [SymbolInfo], name: &str, parent: Option<&str>) -> &'a SymbolInfo {
    symbols
        .iter()
        .find(|s| s.name == name && parent.is_none_or(|p| s.parent.as_deref() == Some(p)))
        .unwrap_or_else(|| panic!("no symbol {name} under {parent:?}"))
}

fn names(symbol: &SymbolInfo) -> Vec<&str> {
    symbol.children.iter().map(String::as_str).collect()
}

#[test]
fn imports_extract_plain_wildcard_and_aliased_forms() {
    let imports: Vec<(String, Vec<String>, u32)> = fixture()
        .imports
        .into_iter()
        .map(|i| (i.source, i.names, i.line))
        .collect();
    let expected = [
        ("java.util.List", "List", 3),
        ("kotlin.collections", "*", 4),
        ("kotlin.math.PI", "Pi", 5),
    ];
    assert_eq!(imports.len(), expected.len());
    for (actual, (source, name, line)) in imports.iter().zip(expected) {
        assert_eq!(actual, &(source.to_owned(), vec![name.to_owned()], line));
    }
}

#[test]
fn class_members_unnamed_companion_object_and_secondary_constructor() {
    let symbols = fixture().symbols;

    let widget = pick(&symbols, "Widget", None);
    assert_eq!(widget.kind, SymbolKind::Class);
    assert_eq!(
        widget.signature,
        "class Widget(val name: String) : Drawable"
    );
    assert_eq!(names(widget), ["Companion", "size", "Widget", "draw"]);
    assert_eq!(
        widget.doc_comment.as_deref(),
        Some("/**\n * A widget in the UI tree.\n */")
    );

    let companion = pick(&symbols, "Companion", Some("Widget"));
    assert_eq!(companion.kind, SymbolKind::Class);
    assert_eq!(names(companion), ["MAX_SIZE"]);
    assert_eq!(
        pick(&symbols, "MAX_SIZE", Some("Companion")).kind,
        SymbolKind::Constant
    );

    assert_eq!(
        pick(&symbols, "size", Some("Widget")).kind,
        SymbolKind::Property
    );
    assert_eq!(
        pick(&symbols, "Widget", Some("Widget")).kind,
        SymbolKind::Method
    );
    assert_eq!(
        pick(&symbols, "draw", Some("Widget")).kind,
        SymbolKind::Method
    );
}

#[test]
fn interface_properties_abstract_and_default_methods() {
    let symbols = fixture().symbols;
    let drawable = pick(&symbols, "Drawable", None);
    assert_eq!(drawable.kind, SymbolKind::Interface);
    assert_eq!(names(drawable), ["defaultSize", "draw", "reset"]);
    assert_eq!(
        pick(&symbols, "defaultSize", Some("Drawable")).kind,
        SymbolKind::Property
    );
    assert_eq!(
        pick(&symbols, "draw", Some("Drawable")).kind,
        SymbolKind::Method
    );
}

#[test]
fn object_declarations_and_enum_classes() {
    let symbols = fixture().symbols;

    let singleton = pick(&symbols, "Singleton", None);
    assert_eq!(singleton.kind, SymbolKind::Class);
    assert_eq!(names(singleton), ["ping"]);
    assert_eq!(
        pick(&symbols, "ping", Some("Singleton")).kind,
        SymbolKind::Method
    );

    let color = pick(&symbols, "Color", None);
    assert_eq!(color.kind, SymbolKind::Enum);
    assert_eq!(names(color), ["RED", "GREEN", "BLUE", "isPrimary"]);
    assert_eq!(
        pick(&symbols, "RED", Some("Color")).kind,
        SymbolKind::Constant
    );
    assert_eq!(
        pick(&symbols, "isPrimary", Some("Color")).kind,
        SymbolKind::Method
    );
}

#[test]
fn script_extension_and_top_level_declarations() {
    let source = "const val A = 1\nvar b = 2\nfun f() = A\n";
    for extension in ["kt", "kts"] {
        let symbols = extraction(source, extension).symbols;
        assert_eq!(pick(&symbols, "A", None).kind, SymbolKind::Constant);
        assert_eq!(pick(&symbols, "b", None).kind, SymbolKind::Property);
        assert_eq!(pick(&symbols, "f", None).kind, SymbolKind::Function);
    }
}

// Deviation X5-kt: `open` as a name and `; private set` no longer swallow the rest of the file
// (two Kotlin files in the agent trial).
const X5_KT: &str = "\
class Channel(private val key: ByteArray) {
    var open = true
    var saving by mutableStateOf(false); private set
    fun receive(ct: ByteArray): ByteArray {
        val r = runCatching {
            open(key, 1, ct)
        }
        return r.getOrThrow()
    }
    private fun open(k: ByteArray, n: Int, ct: ByteArray): ByteArray = ct
    fun derive(hash: ByteArray) = Crypto.hkdf(hash, key, \"i2r\")
}
open class Base
";

fn x5(mask: u64) -> (Extraction, Vec<(deviation::Deviation, String)>) {
    deviation::capture(|| {
        deviation::scoped(mask, || extract("kt", X5_KT, &[]).expect("Kotlin extracts"))
    })
}

#[test]
fn x5_kt_open_as_a_name_and_one_line_setters_parse() {
    let (e, fires) = x5(deviation::NONE);
    let symbols: Vec<(&str, Option<&str>)> = e
        .symbols
        .iter()
        .map(|s| (s.name.as_str(), s.parent.as_deref()))
        .collect();
    for (name, parent) in [
        ("open", Some("Channel")),
        ("saving", Some("Channel")),
        ("receive", Some("Channel")),
        ("derive", Some("Channel")),
        ("Base", None),
    ] {
        assert!(symbols.contains(&(name, parent)), "{name}: {symbols:?}");
    }
    let open_fn = e
        .symbols
        .iter()
        .find(|s| s.name == "open" && s.line_start == 10)
        .expect("fun open");
    assert!(
        open_fn.signature.contains("fun open("),
        "{}",
        open_fn.signature
    );
    assert!(
        e.references
            .iter()
            .any(|r| r.name == "hkdf" && r.line == 11),
        "{:?}",
        e.references
    );
    assert!(
        e.references.iter().any(|r| r.name == "open" && r.line == 6),
        "{:?}",
        e.references
    );
    assert!(!format!("{e:?}").contains("opeN"));
    assert!(fires.iter().any(|(d, _)| *d == deviation::Deviation::X5Kt));
}

#[test]
fn x5_kt_off_parses_like_the_oracle() {
    let (e, fires) = x5(deviation::Deviation::X5Kt.bit());
    assert!(
        !e.symbols.iter().any(|s| s.name == "derive"),
        "{:?}",
        e.symbols
    );
    assert!(fires.iter().all(|(d, _)| *d != deviation::Deviation::X5Kt));
}

/// Deviation `X6-kt`: a Kotlin signature runs to the body, so wrapped parameters and expression
/// bodies keep the whole head.
#[test]
fn x6_kt_signatures_run_to_the_body() {
    const SRC: &str = "object Text {\n    fun render(\n        r: Recipe,\n        servings: Double?,\n    ): String {\n        return \"\"\n    }\n    fun scale(r: Recipe, s: Double?): Double =\n        1.0\n}\n";
    let run = |mask| {
        deviation::capture(|| {
            deviation::scoped(mask, || extract("kt", SRC, &[]).expect("Kotlin extracts"))
        })
    };
    let (e, fires) = run(deviation::NONE);
    assert_eq!(
        pick(&e.symbols, "render", Some("Text")).signature,
        "fun render( r: Recipe, servings: Double?, ): String"
    );
    assert_eq!(
        pick(&e.symbols, "scale", Some("Text")).signature,
        "fun scale(r: Recipe, s: Double?): Double"
    );
    assert!(fires.iter().any(|(d, _)| *d == deviation::Deviation::X6Kt));
    let (e, _) = run(deviation::Deviation::X6Kt.bit());
    assert_eq!(
        pick(&e.symbols, "render", Some("Text")).signature,
        "fun render("
    );
    assert_eq!(
        pick(&e.symbols, "scale", Some("Text")).signature,
        "fun scale(r: Recipe, s: Double?): Double ="
    );
}
