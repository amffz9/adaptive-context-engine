//! Golden runner: every `tests/golden/parse/*.json` in the slice, grouped by extension so one
//! language runs alone (`cargo test -p ace-lang --test golden -- --exact golden_ts`).
//! Each golden is `{path, source, macroRules, expected}`; `expected` is the oracle's output,
//! compared as parsed JSON with every registered deviation off (`ACE_COMPAT=all`).
//!
//! Registered deviations (`docs/rust-port/deviations.md`) add two kinds of file, each run with
//! only its listed deviations active: overlays `tests/golden/overlay/<golden-stem>.<id>.json`
//! (`{deviations, expected}`, an existing golden re-run) and fixed goldens
//! `tests/golden/fixed/<id>-<name>.json` (`{path, source, macroRules, deviations, expected}`).
//! Output that differs from the oracle's must fire one of the listed deviations.

use std::fs;
use std::path::PathBuf;

use ace_core::deviation::{self, Deviation};
use ace_lang::extract;
use ace_lang::macros::{MacroMode, MacroRule};
use serde_json::{Value, json};

/// Inline goldens added by P3 to cover the (grammar, kind) pairs the frozen goldens missed
/// (`plans/rust-port/golden-coverage.md`). Same shape as `tests/golden/parse/*.json`; `expected` is
/// the oracle's output (`dist/parser.js` at the pinned oracle commit), generated, not hand-written.
const INLINE_GOLDENS: &[&str] = &[
    r###"{"path":"input.js","source":"const Named = class Inner { m() { return 1; } };\nfunction* gen() { yield 1; }\n","macroRules":[],"expected":{"symbols":[{"name":"Named","kind":"constant","lineStart":1,"lineEnd":1,"signature":"const Named = class Inner { m() { return 1; } }","tokens":12,"signatureTokens":14,"children":[],"exported":false},{"name":"gen","kind":"function","lineStart":2,"lineEnd":2,"signature":"function* gen()","tokens":8,"signatureTokens":5,"children":[],"exported":false}],"imports":[],"references":[{"kind":"usage","name":"Inner","line":1,"column":21,"contextSymbol":"Named"}]}}"###,
    r###"{"path":"input.js","source":"if (!Widget.prototype.draw) {\n  Widget.prototype.draw = function () {};\n} else if (legacy) {\n  function fallback() {}\n} else {\n  var local = 1;\n  class Late {}\n}\n","macroRules":[],"expected":{"symbols":[{"name":"draw","kind":"method","lineStart":2,"lineEnd":2,"signature":"Widget.prototype.draw = function ()","tokens":11,"signatureTokens":10,"children":[],"exported":false,"parent":"Widget"},{"name":"fallback","kind":"function","lineStart":4,"lineEnd":4,"signature":"function fallback()","tokens":7,"signatureTokens":6,"children":[],"exported":false},{"name":"Late","kind":"class","lineStart":7,"lineEnd":7,"signature":"class Late","tokens":4,"signatureTokens":3,"children":[],"exported":false}],"imports":[],"references":[{"kind":"usage","name":"Widget","line":1,"column":6},{"kind":"member","name":"draw","line":1,"column":23},{"kind":"usage","name":"Widget","line":2,"column":3,"contextSymbol":"draw"},{"kind":"member","name":"draw","line":2,"column":20,"contextSymbol":"draw"},{"kind":"usage","name":"legacy","line":3,"column":12}]}}"###,
    r###"{"path":"input.js","source":"const { a, b: c } = source;\nconst shorthand = { a, c };\nimport(\"./lazy.js\").then((m) => m.run(import.meta.url));\n","macroRules":[],"expected":{"symbols":[{"name":"{ a, b: c }","kind":"constant","lineStart":1,"lineEnd":1,"signature":"const { a, b: c } = source","tokens":6,"signatureTokens":8,"children":[],"exported":false},{"name":"shorthand","kind":"constant","lineStart":2,"lineEnd":2,"signature":"const shorthand = { a, c }","tokens":6,"signatureTokens":8,"children":[],"exported":false}],"imports":[],"references":[{"kind":"usage","name":"source","line":1,"column":21,"contextSymbol":"{ a, b: c }"},{"kind":"member","name":"then","line":3,"column":21},{"kind":"usage","name":"m","line":3,"column":27},{"kind":"usage","name":"m","line":3,"column":33},{"kind":"member","name":"run","line":3,"column":35},{"kind":"member","name":"url","line":3,"column":51}]}}"###,
    r###"{"path":"input.ts","source":"export const pick = <T,>(items: Array<T>, limit?: number): T[] => items.slice(0, limit);\nenum Color { Red, Green = 2 }\ntype Id = string | number;\nvar legacy: Id = 1;\n","macroRules":[],"expected":{"symbols":[{"name":"pick","kind":"function","lineStart":1,"lineEnd":1,"signature":"const pick = <T,>(items: Array<T>, limit?: number): T[] => items.slice(0, limit)","tokens":22,"signatureTokens":23,"children":[],"exported":true},{"name":"Color","kind":"enum","lineStart":2,"lineEnd":2,"signature":"enum Color","tokens":9,"signatureTokens":3,"children":[],"exported":false},{"name":"Id","kind":"type","lineStart":3,"lineEnd":3,"signature":"type Id = string | number;","tokens":8,"signatureTokens":8,"children":[],"exported":false},{"name":"legacy","kind":"variable","lineStart":4,"lineEnd":4,"signature":"var legacy: Id = 1","tokens":4,"signatureTokens":6,"children":[],"exported":false}],"imports":[],"references":[{"kind":"export","name":"pick","line":1,"column":1},{"kind":"export","name":"items","line":1,"column":1},{"kind":"export","name":"limit","line":1,"column":1},{"kind":"export","name":"slice","line":1,"column":1},{"kind":"usage","name":"Array","line":1,"column":33,"contextSymbol":"pick"},{"kind":"usage","name":"T","line":1,"column":39,"contextSymbol":"pick"},{"kind":"usage","name":"T","line":1,"column":60,"contextSymbol":"pick"},{"kind":"usage","name":"items","line":1,"column":67,"contextSymbol":"pick"},{"kind":"member","name":"slice","line":1,"column":73,"contextSymbol":"pick"},{"kind":"usage","name":"limit","line":1,"column":82,"contextSymbol":"pick"},{"kind":"usage","name":"Red","line":2,"column":14,"contextSymbol":"Color"},{"kind":"usage","name":"Green","line":2,"column":19,"contextSymbol":"Color"},{"kind":"usage","name":"Id","line":4,"column":13,"contextSymbol":"legacy"}]}}"###,
    r###"{"path":"input.ts","source":"namespace Outer.Inner { export const depth = 2; }\nimport * as ns from \"./ns\";\nexport * as all from \"./all\";\nexport * from \"./rest\";\n","macroRules":[],"expected":{"symbols":[{"name":"Outer.Inner","kind":"namespace","lineStart":1,"lineEnd":1,"signature":"namespace Outer.Inner","tokens":14,"signatureTokens":6,"children":["depth"],"exported":false},{"name":"depth","kind":"constant","lineStart":1,"lineEnd":1,"signature":"const depth = 2","tokens":3,"signatureTokens":5,"children":[],"exported":true,"parent":"Outer.Inner"}],"imports":[{"source":"./ns","names":["*","ns"],"line":2,"bindings":[{"importedName":"*","localName":"ns","line":2,"column":13,"kind":"namespace"}]},{"source":"./all","names":["*","all"],"line":3,"bindings":[{"importedName":"*","localName":"all","line":3,"column":13,"kind":"namespace"}]},{"source":"./rest","names":["*"],"line":4,"bindings":[{"importedName":"*","localName":"*","line":4,"column":1,"kind":"namespace"}]}],"references":[{"kind":"usage","name":"Outer","line":1,"column":11,"contextSymbol":"depth"},{"kind":"usage","name":"Inner","line":1,"column":17,"contextSymbol":"depth"},{"kind":"export","name":"depth","line":1,"column":25},{"kind":"import","name":"*","line":2,"column":13,"source":"./ns"},{"kind":"import","name":"ns","line":2,"column":13,"source":"./ns"},{"kind":"import","name":"*","line":3,"column":13,"source":"./all"},{"kind":"import","name":"all","line":3,"column":13,"source":"./all"},{"kind":"export","name":"all","line":3,"column":1,"source":"./all"},{"kind":"import","name":"*","line":4,"column":1,"source":"./rest"},{"kind":"export","name":"*","line":4,"column":1,"source":"./rest"}]}}"###,
    r###"{"path":"input.ts","source":"class Point {\n  public name: string = \"p\";\n  static count = 0;\n  move(dx?: number): void {}\n}\nconst Anonymous = class {};\nfunction* ids(): Generator<number> { yield 1; }\n","macroRules":[],"expected":{"symbols":[{"name":"Point","kind":"class","lineStart":1,"lineEnd":5,"signature":"class Point","tokens":27,"signatureTokens":4,"children":["name","count","move"],"exported":false},{"name":"name","kind":"property","lineStart":2,"lineEnd":2,"signature":"public name: string = \"p\"","tokens":8,"signatureTokens":8,"children":[],"exported":false,"parent":"Point"},{"name":"count","kind":"property","lineStart":3,"lineEnd":3,"signature":"static count = 0","tokens":5,"signatureTokens":5,"children":[],"exported":false,"parent":"Point"},{"name":"move","kind":"method","lineStart":4,"lineEnd":4,"signature":"move(dx?: number): void","tokens":8,"signatureTokens":7,"children":[],"exported":false,"parent":"Point"},{"name":"Anonymous","kind":"constant","lineStart":6,"lineEnd":6,"signature":"const Anonymous = class {}","tokens":6,"signatureTokens":8,"children":[],"exported":false},{"name":"ids","kind":"function","lineStart":7,"lineEnd":7,"signature":"function* ids(): Generator<number>","tokens":14,"signatureTokens":10,"children":[],"exported":false}],"imports":[],"references":[{"kind":"usage","name":"Generator","line":7,"column":18,"contextSymbol":"ids"}]}}"###,
    r###"{"path":"input.ts","source":"const { left, right } = pair;\nconst merged = { left, right };\nconst mod = import(\"./lazy\");\nif (flag) { function guarded() {} } else { const hidden = 1; }\n","macroRules":[],"expected":{"symbols":[{"name":"{ left, right }","kind":"constant","lineStart":1,"lineEnd":1,"signature":"const { left, right } = pair","tokens":7,"signatureTokens":8,"children":[],"exported":false},{"name":"merged","kind":"constant","lineStart":2,"lineEnd":2,"signature":"const merged = { left, right }","tokens":7,"signatureTokens":9,"children":[],"exported":false},{"name":"mod","kind":"constant","lineStart":3,"lineEnd":3,"signature":"const mod = import(\"./lazy\")","tokens":7,"signatureTokens":8,"children":[],"exported":false},{"name":"guarded","kind":"function","lineStart":4,"lineEnd":4,"signature":"function guarded()","tokens":6,"signatureTokens":6,"children":[],"exported":false}],"imports":[],"references":[{"kind":"usage","name":"pair","line":1,"column":25,"contextSymbol":"{ left, right }"},{"kind":"usage","name":"flag","line":4,"column":5,"contextSymbol":"guarded"}]}}"###,
    r###"{"path":"input.tsx","source":"import React, { useState as useLocal, type FC } from \"react\";\nimport * as styles from \"./styles\";\nexport { Panel as default } from \"./panel\";\nexport * as icons from \"./icons\";\nexport const View: FC<{ title?: string }> = ({ title }) => <div className=\"view\">{title}</div>;\n","macroRules":[],"expected":{"symbols":[{"name":"View","kind":"function","lineStart":5,"lineEnd":5,"signature":"const View: FC<{ title?: string }> = ({ title }) => <div className=\"view\">{title}</div>","tokens":24,"signatureTokens":25,"children":[],"exported":true}],"imports":[{"source":"react","names":["default","React","useState","useLocal","FC"],"line":1,"bindings":[{"importedName":"default","localName":"React","line":1,"column":8,"kind":"default"},{"importedName":"useState","localName":"useLocal","line":1,"column":17,"localLine":1,"localColumn":29,"kind":"named"},{"importedName":"FC","localName":"FC","line":1,"column":44,"kind":"named","typeOnly":true}]},{"source":"./styles","names":["*","styles"],"line":2,"bindings":[{"importedName":"*","localName":"styles","line":2,"column":13,"kind":"namespace"}]},{"source":"./panel","names":["Panel","default"],"line":3,"bindings":[{"importedName":"Panel","localName":"default","line":3,"column":10,"localLine":3,"localColumn":19,"kind":"named"}]},{"source":"./icons","names":["*","icons"],"line":4,"bindings":[{"importedName":"*","localName":"icons","line":4,"column":13,"kind":"namespace"}]}],"references":[{"kind":"import","name":"default","line":1,"column":8,"source":"react"},{"kind":"import","name":"React","line":1,"column":8,"source":"react"},{"kind":"import","name":"useState","line":1,"column":17,"source":"react"},{"kind":"import","name":"useLocal","line":1,"column":29,"source":"react"},{"kind":"import","name":"FC","line":1,"column":44,"source":"react"},{"kind":"import","name":"*","line":2,"column":13,"source":"./styles"},{"kind":"import","name":"styles","line":2,"column":13,"source":"./styles"},{"kind":"import","name":"Panel","line":3,"column":10,"source":"./panel"},{"kind":"import","name":"default","line":3,"column":19,"source":"./panel"},{"kind":"export","name":"Panel","line":3,"column":1,"source":"./panel"},{"kind":"export","name":"default","line":3,"column":1,"source":"./panel"},{"kind":"import","name":"*","line":4,"column":13,"source":"./icons"},{"kind":"import","name":"icons","line":4,"column":13,"source":"./icons"},{"kind":"export","name":"icons","line":4,"column":1,"source":"./icons"},{"kind":"export","name":"View","line":5,"column":1},{"kind":"export","name":"title","line":5,"column":1},{"kind":"export","name":"div","line":5,"column":1},{"kind":"export","name":"className","line":5,"column":1},{"kind":"usage","name":"FC","line":5,"column":20,"contextSymbol":"View"},{"kind":"usage","name":"title","line":5,"column":25,"contextSymbol":"View"},{"kind":"usage","name":"div","line":5,"column":61,"contextSymbol":"View"},{"kind":"usage","name":"className","line":5,"column":65,"contextSymbol":"View"},{"kind":"usage","name":"title","line":5,"column":83,"contextSymbol":"View"},{"kind":"usage","name":"div","line":5,"column":91,"contextSymbol":"View"}]}}"###,
    r###"{"path":"input.tsx","source":"declare module Ambient { interface Shape { size: number } }\nnamespace Scope.Deep { export function inner(required: string, optional?: number) { return required; } }\nenum Mode { On, Off }\ntype Pair<K, V> = [K, V];\nvar old = 1;\nlet next = 2;\n","macroRules":[],"expected":{"symbols":[{"name":"Ambient","kind":"namespace","lineStart":1,"lineEnd":1,"signature":"module Ambient","tokens":15,"signatureTokens":4,"children":["Shape"],"exported":false},{"name":"Shape","kind":"interface","lineStart":1,"lineEnd":1,"signature":"interface Shape","tokens":10,"signatureTokens":5,"children":[],"exported":false,"parent":"Ambient"},{"name":"Scope.Deep","kind":"namespace","lineStart":2,"lineEnd":2,"signature":"namespace Scope.Deep","tokens":30,"signatureTokens":6,"children":["inner"],"exported":false},{"name":"inner","kind":"function","lineStart":2,"lineEnd":2,"signature":"function inner(required: string, optional?: number)","tokens":21,"signatureTokens":15,"children":[],"exported":true,"parent":"Scope.Deep"},{"name":"Mode","kind":"enum","lineStart":3,"lineEnd":3,"signature":"enum Mode","tokens":6,"signatureTokens":3,"children":[],"exported":false},{"name":"Pair","kind":"type","lineStart":4,"lineEnd":4,"signature":"type Pair<K, V> = [K, V];","tokens":8,"signatureTokens":8,"children":[],"exported":false},{"name":"old","kind":"variable","lineStart":5,"lineEnd":5,"signature":"var old = 1","tokens":2,"signatureTokens":4,"children":[],"exported":false},{"name":"next","kind":"variable","lineStart":6,"lineEnd":6,"signature":"let next = 2","tokens":3,"signatureTokens":4,"children":[],"exported":false}],"imports":[],"references":[{"kind":"usage","name":"Ambient","line":1,"column":16,"contextSymbol":"Shape"},{"kind":"usage","name":"size","line":1,"column":44,"contextSymbol":"Shape"},{"kind":"usage","name":"Scope","line":2,"column":11,"contextSymbol":"inner"},{"kind":"usage","name":"Deep","line":2,"column":17,"contextSymbol":"inner"},{"kind":"export","name":"inner","line":2,"column":24},{"kind":"export","name":"required","line":2,"column":24},{"kind":"export","name":"optional","line":2,"column":24},{"kind":"usage","name":"required","line":2,"column":92,"contextSymbol":"inner"},{"kind":"usage","name":"On","line":3,"column":13,"contextSymbol":"Mode"},{"kind":"usage","name":"Off","line":3,"column":17,"contextSymbol":"Mode"},{"kind":"usage","name":"K","line":4,"column":20,"contextSymbol":"Pair"},{"kind":"usage","name":"V","line":4,"column":23,"contextSymbol":"Pair"}]}}"###,
    r###"{"path":"input.tsx","source":"export class Store<T> {\n  public items: T[] = [];\n  add(item: T): void { this.items.push(item); }\n}\nconst Factory = class {};\nfunction* walk() { yield 1; }\nconst make = function () { return { a: 1 }; };\nStore.prototype.clear = function () {};\nif (debug) { function trace() {} } else { trace2(); }\nconst { a } = cfg; const back = { a };\nimport(\"./x\");\n","macroRules":[],"expected":{"symbols":[{"name":"Store","kind":"class","lineStart":1,"lineEnd":4,"signature":"class Store<T>","tokens":27,"signatureTokens":4,"children":["items","add","clear"],"exported":true},{"name":"items","kind":"property","lineStart":2,"lineEnd":2,"signature":"public items: T[] = []","tokens":7,"signatureTokens":7,"children":[],"exported":true,"parent":"Store"},{"name":"add","kind":"method","lineStart":3,"lineEnd":3,"signature":"add(item: T): void","tokens":13,"signatureTokens":6,"children":[],"exported":true,"parent":"Store"},{"name":"Factory","kind":"constant","lineStart":5,"lineEnd":5,"signature":"const Factory = class {}","tokens":6,"signatureTokens":7,"children":[],"exported":false},{"name":"walk","kind":"function","lineStart":6,"lineEnd":6,"signature":"function* walk()","tokens":9,"signatureTokens":5,"children":[],"exported":false},{"name":"make","kind":"function","lineStart":7,"lineEnd":7,"signature":"const make = function () { return { a: 1 }; }","tokens":12,"signatureTokens":13,"children":[],"exported":false},{"name":"clear","kind":"method","lineStart":8,"lineEnd":8,"signature":"Store.prototype.clear = function ()","tokens":11,"signatureTokens":10,"children":[],"exported":false,"parent":"Store"},{"name":"trace","kind":"function","lineStart":9,"lineEnd":9,"signature":"function trace()","tokens":6,"signatureTokens":5,"children":[],"exported":false},{"name":"{ a }","kind":"constant","lineStart":10,"lineEnd":10,"signature":"const { a } = cfg","tokens":4,"signatureTokens":5,"children":[],"exported":false},{"name":"back","kind":"constant","lineStart":10,"lineEnd":10,"signature":"const back = { a }","tokens":4,"signatureTokens":6,"children":[],"exported":false}],"imports":[],"references":[{"kind":"export","name":"items","line":1,"column":1},{"kind":"export","name":"add","line":1,"column":1},{"kind":"export","name":"item","line":1,"column":1},{"kind":"export","name":"push","line":1,"column":1},{"kind":"usage","name":"T","line":2,"column":17,"contextSymbol":"items"},{"kind":"usage","name":"T","line":3,"column":13,"contextSymbol":"add"},{"kind":"member","name":"items","line":3,"column":29,"contextSymbol":"add"},{"kind":"member","name":"push","line":3,"column":35,"contextSymbol":"add"},{"kind":"usage","name":"item","line":3,"column":40,"contextSymbol":"add"},{"kind":"usage","name":"a","line":7,"column":37,"contextSymbol":"make"},{"kind":"usage","name":"Store","line":8,"column":1,"contextSymbol":"clear"},{"kind":"member","name":"clear","line":8,"column":17,"contextSymbol":"clear"},{"kind":"usage","name":"debug","line":9,"column":5,"contextSymbol":"trace"},{"kind":"usage","name":"trace2","line":9,"column":43,"contextSymbol":"trace"},{"kind":"usage","name":"cfg","line":10,"column":15,"contextSymbol":"back"}]}}"###,
    r###"{"path":"input.cpp","source":"[[nodiscard]] int checked();\nvoid configure(int retries = 3);\nunion Value { int i; float f; };\nint choose(int a) { if (a) { return 1; } else { return 2; } }\n","macroRules":[],"expected":{"symbols":[{"name":"checked","kind":"function","lineStart":1,"lineEnd":1,"signature":"[[nodiscard]] int checked()","tokens":8,"signatureTokens":8,"children":[],"exported":false},{"name":"configure","kind":"function","lineStart":2,"lineEnd":2,"signature":"void configure(int retries = 3)","tokens":10,"signatureTokens":9,"children":[],"exported":false},{"name":"Value","kind":"struct","lineStart":3,"lineEnd":3,"signature":"union Value","tokens":9,"signatureTokens":4,"children":["i","f"],"exported":false},{"name":"i","kind":"property","lineStart":3,"lineEnd":3,"signature":"int i","tokens":2,"signatureTokens":2,"children":[],"exported":false,"parent":"Value"},{"name":"f","kind":"property","lineStart":3,"lineEnd":3,"signature":"float f","tokens":3,"signatureTokens":2,"children":[],"exported":false,"parent":"Value"},{"name":"choose","kind":"function","lineStart":4,"lineEnd":4,"signature":"int choose(int a)","tokens":18,"signatureTokens":5,"children":[],"exported":false}],"imports":[],"references":[{"kind":"usage","name":"nodiscard","line":1,"column":3,"contextSymbol":"checked"},{"kind":"usage","name":"retries","line":2,"column":20,"contextSymbol":"configure"},{"kind":"usage","name":"i","line":3,"column":19,"contextSymbol":"f"},{"kind":"usage","name":"f","line":3,"column":28,"contextSymbol":"f"},{"kind":"usage","name":"a","line":4,"column":16,"contextSymbol":"choose"},{"kind":"usage","name":"a","line":4,"column":25,"contextSymbol":"choose"}]}}"###,
    r###"{"path":"input.cpp","source":"#ifdef FEATURE_A\nint alpha;\n#elif defined(FEATURE_B)\nint beta;\n#else\nint gamma;\n#endif\n#if LEVEL > 1\nint delta;\n#endif\n","macroRules":[],"expected":{"symbols":[{"name":"alpha","kind":"variable","lineStart":2,"lineEnd":2,"signature":"int alpha","tokens":3,"signatureTokens":3,"children":[],"exported":false},{"name":"beta","kind":"variable","lineStart":4,"lineEnd":4,"signature":"int beta","tokens":3,"signatureTokens":3,"children":[],"exported":false},{"name":"gamma","kind":"variable","lineStart":6,"lineEnd":6,"signature":"int gamma","tokens":3,"signatureTokens":3,"children":[],"exported":false},{"name":"delta","kind":"variable","lineStart":9,"lineEnd":9,"signature":"int delta","tokens":3,"signatureTokens":3,"children":[],"exported":false}],"imports":[],"references":[{"kind":"usage","name":"FEATURE_A","line":1,"column":8},{"kind":"usage","name":"FEATURE_B","line":3,"column":15},{"kind":"usage","name":"LEVEL","line":8,"column":5}]}}"###,
    r###"{"path":"input.cpp","source":"template <typename T> T make(T value) { return value; }\nauto v = make<int>(1);\nint use(Holder h) { return h.template get<int>() + make<long>(2); }\n","macroRules":[],"expected":{"symbols":[{"name":"make","kind":"function","lineStart":1,"lineEnd":1,"signature":"T make(T value)","tokens":10,"signatureTokens":5,"children":[],"exported":false},{"name":"v","kind":"variable","lineStart":2,"lineEnd":2,"signature":"auto v = make<int>(1)","tokens":7,"signatureTokens":6,"children":[],"exported":false},{"name":"use","kind":"function","lineStart":3,"lineEnd":3,"signature":"int use(Holder h)","tokens":20,"signatureTokens":5,"children":[],"exported":false}],"imports":[],"references":[{"kind":"usage","name":"T","line":1,"column":23,"contextSymbol":"make"},{"kind":"usage","name":"T","line":1,"column":30,"contextSymbol":"make"},{"kind":"usage","name":"value","line":1,"column":32,"contextSymbol":"make"},{"kind":"usage","name":"value","line":1,"column":48,"contextSymbol":"make"},{"kind":"usage","name":"make","line":2,"column":10,"contextSymbol":"v"},{"kind":"usage","name":"Holder","line":3,"column":9,"contextSymbol":"use"},{"kind":"usage","name":"h","line":3,"column":16,"contextSymbol":"use"},{"kind":"usage","name":"h","line":3,"column":28,"contextSymbol":"use"},{"kind":"usage","name":"get","line":3,"column":39,"contextSymbol":"use"},{"kind":"usage","name":"make","line":3,"column":52,"contextSymbol":"use"}]}}"###,
    r###"{"path":"input.h","source":"#ifndef GUARD_H\n#define GUARD_H\n#ifdef __cplusplus\nextern \"C\" {\n#endif\nunion Bits { unsigned u; };\n#ifdef __cplusplus\n}\n#endif\n#endif\n","macroRules":[],"expected":{"symbols":[{"name":"GUARD_H","kind":"macro","lineStart":2,"lineEnd":3,"signature":"#define GUARD_H","tokens":5,"signatureTokens":5,"children":[],"exported":false}],"imports":[],"references":[{"kind":"usage","name":"GUARD_H","line":1,"column":9},{"kind":"usage","name":"__cplusplus","line":3,"column":8,"contextSymbol":"GUARD_H"},{"kind":"usage","name":"u","line":6,"column":23},{"kind":"usage","name":"__cplusplus","line":7,"column":8}]}}"###,
];

/// Inline goldens added by milestone 2 (packet E2), one JSON object per line, same shape and
/// origin as `INLINE_GOLDENS`: sources that cover the remaining (grammar, kind) pairs of the ten
/// milestone-2 grammars, then real-world constructs per language (PHP, Python, Go, Java, C#, Rust,
/// Bash, CSS, SCSS, HTML) used to hunt divergences from the oracle.
const E2_INLINE_GOLDENS: &str = include_str!("inline_goldens.jsonl");

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/parse")
}

fn extension_of(path: &str) -> String {
    match path.rfind('.') {
        Some(i) => path[i + 1..].to_lowercase(),
        None => String::new(),
    }
}

fn macro_rules(value: &Value) -> Vec<MacroRule> {
    let Some(list) = value.as_array() else {
        return Vec::new();
    };
    list.iter()
        .map(|rule| MacroRule {
            name: rule["name"].as_str().unwrap().to_owned(),
            mode: match rule["mode"].as_str().unwrap() {
                "empty" => MacroMode::Empty,
                "empty-call" => MacroMode::EmptyCall,
                "identity" => MacroMode::Identity,
                other => panic!("unknown macro mode {other}"),
            },
        })
        .collect()
}

/// Extracts one golden's source with compatibility mask `mask` (`deviation::ALL`: oracle
/// behaviour), returning the output and the deviations that fired.
fn extract_golden(golden: &Value, mask: u64) -> Result<(Value, Vec<Deviation>), String> {
    let path = golden["path"].as_str().unwrap();
    let source = golden["source"].as_str().unwrap();
    let rules = macro_rules(&golden["macroRules"]);
    let ext = extension_of(path);
    let run = || deviation::capture(|| deviation::scoped(mask, || extract(&ext, source, &rules)));
    let (extraction, fires) = match std::panic::catch_unwind(run) {
        Ok(result) => result,
        Err(_) => return Err("panicked".into()),
    };
    let actual = match extraction {
        Some(extraction) => json!({
            "symbols": extraction.symbols,
            "imports": extraction.imports,
            "references": extraction.references,
        }),
        None => Value::Null,
    };
    Ok((actual, fires.into_iter().map(|(d, _)| d).collect()))
}

/// `Err` carries a readable difference.
fn compare(actual: &Value, expected: &Value) -> Result<(), String> {
    if actual == expected {
        return Ok(());
    }
    let mut report = String::new();
    for key in ["symbols", "imports", "references"] {
        let a = actual[key].as_array().cloned().unwrap_or_default();
        let e = expected[key].as_array().cloned().unwrap_or_default();
        if a == e {
            continue;
        }
        report.push_str(&format!("  {key}: expected {} got {}\n", e.len(), a.len()));
        let n = a.len().max(e.len());
        let mut shown = 0;
        for i in 0..n {
            if a.get(i) != e.get(i) {
                report.push_str(&format!(
                    "    [{i}] expected {}\n         got      {}\n",
                    e.get(i).map(|v| v.to_string()).unwrap_or("-".into()),
                    a.get(i).map(|v| v.to_string()).unwrap_or("-".into())
                ));
                shown += 1;
                if shown >= 4 {
                    break;
                }
            }
        }
    }
    if report.is_empty() {
        report = format!("  expected {expected}\n  got      {actual}\n");
    }
    Err(report)
}

/// Runs one oracle golden under `ACE_COMPAT=all`; `Err` carries a readable difference.
fn run_one(golden: &Value) -> Result<(), String> {
    let (actual, _) = extract_golden(golden, deviation::ALL)?;
    compare(&actual, &golden["expected"])
}

/// One golden with its stem: the file stem for `tests/golden/parse/*.json`, `inline-<n>` for
/// `INLINE_GOLDENS[n]`, `inline_goldens-<line>` for a line of `inline_goldens.jsonl`. Overlays
/// name their golden by this stem.
struct Golden {
    stem: String,
    label: String,
    value: Value,
}

fn all_goldens() -> Vec<Golden> {
    let mut files: Vec<PathBuf> = fs::read_dir(golden_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    let mut goldens: Vec<Golden> = files
        .iter()
        .map(|file| {
            let name = file.file_name().unwrap().to_string_lossy().to_string();
            Golden {
                stem: file.file_stem().unwrap().to_string_lossy().to_string(),
                value: serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap(),
                label: name,
            }
        })
        .collect();
    for (index, text) in INLINE_GOLDENS.iter().enumerate() {
        goldens.push(Golden {
            stem: format!("inline-{index}"),
            label: format!("inline #{index}"),
            value: serde_json::from_str(text).unwrap(),
        });
    }
    for (index, text) in E2_INLINE_GOLDENS.lines().enumerate() {
        goldens.push(Golden {
            stem: format!("inline_goldens-{}", index + 1),
            label: format!("inline_goldens.jsonl line {}", index + 1),
            value: serde_json::from_str(text).unwrap(),
        });
    }
    goldens
}

fn run_extensions(extensions: &[&str]) {
    let goldens: Vec<Golden> = all_goldens()
        .into_iter()
        .filter(|g| extensions.contains(&extension_of(g.value["path"].as_str().unwrap()).as_str()))
        .collect();
    assert!(!goldens.is_empty(), "no goldens for {extensions:?}");
    let mut failures = Vec::new();
    for golden in &goldens {
        if let Err(report) = run_one(&golden.value) {
            failures.push(format!("{}\n{report}", golden.label));
        }
    }
    eprintln!(
        "{extensions:?}: {} of {} goldens pass",
        goldens.len() - failures.len(),
        goldens.len()
    );
    assert!(
        failures.is_empty(),
        "{} of {} goldens fail:\n{}",
        failures.len(),
        goldens.len(),
        failures.join("\n")
    );
}

// ── Registered deviations: overlays and fixed goldens ─────────────────────────────────────────

fn deviation_dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/golden")
        .join(name)
}

/// The `*.json` files of `tests/golden/<name>/`, sorted; none when the directory does not exist.
fn deviation_files(name: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(deviation_dir(name)) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    files
}

/// The `deviations` list of an overlay or fixed golden: exact ids, at least one.
fn listed_deviations(value: &Value) -> Result<Vec<Deviation>, String> {
    let list = value["deviations"]
        .as_array()
        .filter(|list| !list.is_empty())
        .ok_or("`deviations` must be a non-empty list of ids")?;
    list.iter()
        .map(|id| {
            let id = id.as_str().ok_or("deviation ids are strings")?;
            Deviation::from_id(id).ok_or_else(|| format!("unknown deviation id {id:?}"))
        })
        .collect()
}

/// Runs `golden` with only `listed` active and compares with `expected`. Output that differs from
/// the oracle's must come with a fire of a listed deviation (fire points never under-approximate).
fn check_with_deviations(
    golden: &Value,
    listed: &[Deviation],
    expected: &Value,
) -> Result<(), String> {
    let mask = listed
        .iter()
        .fold(deviation::ALL, |mask, d| mask & !d.bit());
    let (actual, fires) = extract_golden(golden, mask)?;
    compare(&actual, expected)?;
    let (oracle, _) = extract_golden(golden, deviation::ALL)?;
    if actual != oracle && !fires.iter().any(|d| listed.contains(d)) {
        return Err(format!(
            "  output differs from the oracle's but no listed deviation fired (fired: {fires:?})\n"
        ));
    }
    Ok(())
}

/// `tests/golden/overlay/<golden-stem>.<deviation-id>.json` = `{deviations, expected}`: the golden
/// re-run with only those deviations active. `expected` is reviewed by hand.
fn check_overlay(file: &std::path::Path, goldens: &[Golden]) -> Result<(), String> {
    let name = file.file_stem().unwrap().to_string_lossy().to_string();
    let (stem, id) = name
        .split_once('.')
        .ok_or("overlay name must be <golden-stem>.<deviation-id>.json")?;
    let overlay: Value = serde_json::from_str(&fs::read_to_string(file).unwrap())
        .map_err(|e| format!("not JSON: {e}"))?;
    let listed = listed_deviations(&overlay)?;
    if !listed.iter().any(|d| d.id() == id) {
        return Err(format!("the name's id {id:?} is not in `deviations`"));
    }
    let golden = goldens
        .iter()
        .find(|g| g.stem == stem)
        .ok_or_else(|| format!("no golden with stem {stem:?}"))?;
    if overlay["expected"] == golden.value["expected"] {
        return Err("`expected` equals the oracle golden; an overlay must record a change".into());
    }
    check_with_deviations(&golden.value, &listed, &overlay["expected"])
}

/// `tests/golden/fixed/<deviation-id>-<name>.json` = `{path, source, macroRules, deviations,
/// expected}`: a new hand-written golden run with only those deviations active.
fn check_fixed(file: &std::path::Path) -> Result<(), String> {
    let name = file.file_stem().unwrap().to_string_lossy().to_string();
    let golden: Value = serde_json::from_str(&fs::read_to_string(file).unwrap())
        .map_err(|e| format!("not JSON: {e}"))?;
    let listed = listed_deviations(&golden)?;
    if !listed
        .iter()
        .any(|d| name.starts_with(&format!("{}-", d.id())))
    {
        return Err("name must start with one of its deviation ids and `-`".into());
    }
    check_with_deviations(&golden, &listed, &golden["expected"])
}

#[test]
fn golden_overlays() {
    let goldens = all_goldens();
    let files = deviation_files("overlay");
    let failures: Vec<String> = files
        .iter()
        .filter_map(|file| {
            check_overlay(file, &goldens)
                .err()
                .map(|report| format!("{}\n{report}", file.display()))
        })
        .collect();
    eprintln!(
        "overlays: {} of {} pass",
        files.len() - failures.len(),
        files.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn golden_fixed() {
    let files = deviation_files("fixed");
    let failures: Vec<String> = files
        .iter()
        .filter_map(|file| {
            check_fixed(file)
                .err()
                .map(|report| format!("{}\n{report}", file.display()))
        })
        .collect();
    eprintln!(
        "fixed goldens: {} of {} pass",
        files.len() - failures.len(),
        files.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The overlay and fixed checks themselves, on a synthetic golden (no deviation has a branch
/// point in extraction yet, so every deviation leaves this source unchanged).
#[test]
fn deviation_golden_checks_reject_bad_files() {
    let golden: Value = serde_json::from_str(INLINE_GOLDENS[0]).unwrap();
    // A deviation that changes nothing here: the oracle output passes, a changed one fails.
    assert!(check_with_deviations(&golden, &[Deviation::X3Doc], &golden["expected"]).is_ok());
    let mut changed = golden["expected"].clone();
    changed["symbols"][0]["name"] = json!("Other");
    assert!(check_with_deviations(&golden, &[Deviation::X3Doc], &changed).is_err());
    assert!(listed_deviations(&json!({"deviations": []})).is_err());
    assert!(listed_deviations(&json!({"deviations": ["X3"]})).is_err());
    assert_eq!(
        listed_deviations(&json!({"deviations": ["X1-java", "X2-decl"]})).unwrap(),
        [Deviation::X1Java, Deviation::X2Decl]
    );
}

#[test]
fn golden_raw_text() {
    run_extensions(&["sql", "yaml", "yml"]);
}

#[test]
fn golden_json() {
    run_extensions(&["json"]);
}

#[test]
fn golden_js() {
    run_extensions(&["js", "jsx", "mjs", "cjs"]);
}

#[test]
fn golden_ts() {
    run_extensions(&["ts"]);
}

#[test]
fn golden_tsx() {
    run_extensions(&["tsx"]);
}

#[test]
fn golden_cpp() {
    run_extensions(&["cpp", "cc", "cxx", "hpp", "hh", "hxx", "h"]);
}

#[test]
fn golden_bash() {
    run_extensions(&["sh", "bash", "zsh"]);
}

#[test]
fn golden_csharp() {
    run_extensions(&["cs"]);
}

#[test]
fn golden_css() {
    run_extensions(&["css"]);
}

#[test]
fn golden_go() {
    run_extensions(&["go"]);
}

#[test]
fn golden_html() {
    run_extensions(&["html", "htm"]);
}

#[test]
fn golden_java() {
    run_extensions(&["java"]);
}

#[test]
fn golden_kotlin() {
    run_extensions(&["kt", "kts"]);
}

#[test]
fn golden_php() {
    run_extensions(&["php", "phtml"]);
}

#[test]
fn golden_python() {
    run_extensions(&["py"]);
}

#[test]
fn golden_rust() {
    run_extensions(&["rs"]);
}

#[test]
fn golden_scss() {
    run_extensions(&["scss"]);
}

/// The oracle was nondeterministic on this input before `2918c82`; 300 parses give one result
/// and no usage reference for the definition's own qualified name.
#[test]
fn qualified_definition_is_deterministic() {
    deviation::scoped(deviation::ALL, || {
        let source = "void Widget::Inner::tick() {}\n";
        let first = extract("cpp", source, &[]).unwrap();
        for _ in 0..300 {
            assert_eq!(extract("cpp", source, &[]).unwrap(), first);
        }
        assert_eq!(first.symbols.len(), 1);
        assert!(first.references.is_empty(), "{:?}", first.references);
    });
}

#[test]
fn unknown_extensions() {
    assert!(extract("c", "int x;", &[]).is_none());
    assert!(extract("", "", &[]).is_none());
}

/// The oracle's Node binding feeds tree-sitter 32,767-unit chunks, and tree-sitter's UTF-16
/// decoder reads one unit past a chunk that ends in a lead surrogate (the binding's NUL). A pair
/// at code unit 32,766 therefore lexes as a lone surrogate and the char literal breaks; the
/// expected value is the oracle's output for this source (`dist/parser.js`, generated).
#[test]
fn surrogate_pair_split_by_the_oracle_chunk() {
    let source = format!(
        "const A: &str = \"{}\";\nconst X: char = '\u{1EE80}';\nfn f() {{}}\n",
        "a".repeat(32729)
    );
    assert_eq!(source.encode_utf16().position(|u| u == 0xD83B), Some(32766));
    let expected: Value = serde_json::from_str(SPLIT_EXPECTED).unwrap();
    // Oracle behaviour (deviation `X3-chunk` off).
    let actual = deviation::scoped(deviation::ALL, || extract("rs", &source, &[])).unwrap();
    let actual = json!({
        "symbols": actual.symbols,
        "imports": actual.imports,
        "references": actual.references,
    });
    assert_eq!(actual, expected);
}

const SPLIT_EXPECTED: &str = r###"{"symbols":[{"name":"A","kind":"constant","lineStart":1,"lineEnd":1,"signature":"const A: &str = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa …","tokens":9357,"signatureTokens":58,"children":[],"exported":false},{"name":"X","kind":"constant","lineStart":2,"lineEnd":2,"signature":"const X: char = '𞺀'","tokens":6,"signatureTokens":6,"children":[],"exported":false},{"name":"f","kind":"function","lineStart":3,"lineEnd":3,"signature":"fn f()","tokens":3,"signatureTokens":2,"children":[],"exported":false}],"imports":[],"references":[{"kind":"usage","name":"𞺀","line":2,"column":18,"contextSymbol":"X"}]}"###;
