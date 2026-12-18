//! `ace` end to end on C sources: a lower-case `.c` file is C, an upper-case `.C` file is C++ and a
//! `.h` header stays C++, the same way through the walk (`search`, `reindex`) and a direct
//! `inspect`, whatever the file system's case rules.

mod support;

use support::Scratch;

/// C that the C++ grammar misreads: C++ keywords as names, a K&R definition, an anonymous typedef'd
/// struct.
const C_SOURCE: &str = "\
static int template(int operator) { return operator; }

int knr_add(a, b)
    int a;
    int b;
{
    return a + b;
}

typedef struct { int width; int height; } size2d;
";

/// C++ that the C reading would break: `class` and `new` are keywords.
const CPP_SOURCE: &str = "\
class Widget {
public:
    void draw();
};

Widget *make_widget() { return new Widget(); }
";

const HEADER: &str = "\
#define LIMIT 8
class Shape { public: int sides; };
";

fn project(name: &str) -> Scratch {
    Scratch::with_files(
        name,
        &[
            ("src/legacy.c", C_SOURCE),
            ("src/widget.C", CPP_SOURCE),
            ("include/shape.h", HEADER),
        ],
    )
}

fn assert_has(text: &str, wanted: &str) {
    assert!(text.contains(wanted), "missing {wanted:?} in:\n{text}");
}

fn assert_c_symbols(text: &str) {
    assert_has(text, "function template");
    assert_has(text, "function knr_add");
    assert_has(text, "type size2d");
}

#[test]
fn ace_inspect_reads_lower_case_c_as_c_and_upper_case_c_as_cpp() {
    let scratch = project("c-inspect");

    let c = scratch.ace(&["inspect", "src/legacy.c", "--level", "L0", "--quiet"]);
    assert_eq!(c.code, Some(0), "{}", c.stderr);
    assert_c_symbols(&c.stdout);
    assert_has(&c.stdout, "width");

    let cpp = scratch.ace(&["inspect", "src/widget.C", "--level", "L0", "--quiet"]);
    assert_eq!(cpp.code, Some(0), "{}", cpp.stderr);
    assert_has(&cpp.stdout, "class Widget");
    assert_has(&cpp.stdout, "function make_widget");

    let header = scratch.ace(&["inspect", "include/shape.h", "--level", "L0", "--quiet"]);
    assert_eq!(header.code, Some(0), "{}", header.stderr);
    assert_has(&header.stdout, "class Shape");
    assert_has(&header.stdout, "macro LIMIT");

    // The K&R body is part of the function.
    let body = scratch.ace(&[
        "inspect",
        "src/legacy.c",
        "--level",
        "L2",
        "--symbol",
        "knr_add",
        "--quiet",
    ]);
    assert_has(&body.stdout, "return a + b;");
}

#[test]
fn the_walk_and_reindex_extract_c_and_upper_case_c_like_inspect() {
    let scratch = project("c-walk");

    let template = scratch.ace(&["search", "template", "--exact", "--quiet"]);
    assert_eq!(template.code, Some(0), "{}", template.stderr);
    assert_has(&template.stdout, "src/legacy.c");

    let widget = scratch.ace(&["search", "make_widget", "--exact", "--quiet"]);
    assert_has(&widget.stdout, "src/widget.C");

    let reindex = scratch.ace(&["reindex", "--quiet"]);
    assert_eq!(reindex.code, Some(0), "{}", reindex.stderr);

    for (name, file) in [
        ("knr_add", "src/legacy.c"),
        ("size2d", "src/legacy.c"),
        ("Widget", "src/widget.C"),
        ("Shape", "include/shape.h"),
    ] {
        let found = scratch.ace(&["search", name, "--exact", "--quiet"]);
        assert_has(&found.stdout, file);
    }

    // An edit is picked up on the next command.
    scratch.write(
        "src/legacy.c",
        &format!("{C_SOURCE}\nint added_later(void) {{ return 0; }}\n"),
    );
    let added = scratch.ace(&["search", "added_later", "--exact", "--quiet"]);
    assert_has(&added.stdout, "src/legacy.c");
}
