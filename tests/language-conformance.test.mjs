import assert from "node:assert/strict";
import test from "node:test";

import { parseFile, supportedExtensions } from "../dist/parser.js";

const grammarCases = [
  ["JavaScript", "js", "\nfunction sample() {}", "sample", "function", 2],
  ["TypeScript", "ts", "\ninterface Sample<T> {}", "Sample", "interface", 2],
  ["TSX", "tsx", "\nfunction Sample(){ return <div/>; }", "Sample", "function", 2],
  ["Python", "py", "\ndef sample():\n    pass", "sample", "function", 2],
  ["PHP", "php", "\n<?php function sample() {}", "sample", "function", 2],
  ["PHTML", "phtml", "<main>\n<?php function sample() {} ?>\n</main>", "sample", "function", 2],
  ["HTML", "html", "\n<main id=\"sample\"></main>", "#sample", "element", 2],
  ["CSS", "css", "\n.sample { color: red; }", ".sample", "selector", 2],
  ["SCSS", "scss", "\n@mixin sample { color: red; }", "sample", "function", 2],
  ["Bash", "sh", "\nsample() { :; }", "sample", "function", 2],
  ["Rust", "rs", "\nfn sample() {}", "sample", "function", 2],
  ["Go", "go", "\npackage p\nfunc Sample() {}", "Sample", "function", 3],
  ["Java", "java", "\nclass Sample {}", "Sample", "class", 2],
  ["C#", "cs", "\nclass Sample {}", "Sample", "class", 2],
  ["C++", "cpp", "\nvoid sample() {}", "sample", "function", 2],
];

for (const [language, extension, source, name, kind, lineStart] of grammarCases) {
  test(`language conformance: ${language} parses symbols with exact locations`, async () => {
    const result = await parseFile(source, `sample.${extension}`);
    assert.ok(result, `${language} should be parseable`);
    const symbol = result.symbols.find((candidate) => candidate.name === name);
    assert.ok(symbol, `${language} should expose ${name}`);
    assert.deepEqual(
      { kind: symbol.kind, lineStart: symbol.lineStart },
      { kind, lineStart }
    );
  });
}

const aliasCases = [
  ["htm", "\n<main id=\"sample\"></main>", "#sample"],
  ["jsx", "\nfunction sample(){ return <div/>; }", "sample"],
  ["mjs", "\nexport function sample() {}", "sample"],
  ["cjs", "\nfunction sample() {}", "sample"],
  ["bash", "\nsample() { :; }", "sample"],
  ["zsh", "\nsample() { :; }", "sample"],
  ["cc", "\nvoid sample() {}", "sample"],
  ["cxx", "\nvoid sample() {}", "sample"],
  ["h", "\nstruct Sample {};", "Sample"],
  ["hpp", "\nstruct Sample {};", "Sample"],
  ["hh", "\nstruct Sample {};", "Sample"],
  ["hxx", "\nstruct Sample {};", "Sample"],
];

for (const [extension, source, name] of aliasCases) {
  test(`language conformance: .${extension} dispatches to its declared grammar`, async () => {
    const result = await parseFile(source, `sample.${extension}`);
    assert.ok(result);
    assert.ok(result.symbols.some((symbol) => symbol.name === name));
  });
}

test("language conformance: supported extensions match the parser dispatch table", () => {
  const expected = [
    "bash", "cjs", "cpp", "cs", "css", "cxx", "cc", "go", "h", "hh", "hpp", "htm",
    "html", "hxx", "java", "js", "json", "jsx", "kt", "kts", "mjs", "php", "phtml", "py", "rs", "scss",
    "sh", "sql", "ts", "tsx", "yaml", "yml", "zsh",
  ];
  assert.deepEqual([...supportedExtensions()].sort(), expected.sort());
});

for (const [extension, source] of [
  ["json", '{"name":"ace"}'],
  ["sql", "select 1;"],
  ["yaml", "name: ace"],
  ["yml", "name: ace"],
]) {
  test(`language conformance: .${extension} is inspectable without structural symbols`, async () => {
    assert.deepEqual(await parseFile(source, `data.${extension}`), {
      symbols: [],
      imports: [],
      references: [],
    });
  });
}

test("language conformance: language-specific imports retain source and lookup names", async () => {
  const cases = [
    ["JavaScript", 'import { remote as local } from "./dep.js";', "x.js", "./dep.js", ["remote", "local"]],
    ["TypeScript", 'import type { Remote as Local } from "./dep.js";', "x.ts", "./dep.js", ["Remote", "Local"]],
    ["PHP", "<?php use Vendor\\Package\\Thing;", "x.php", "Vendor\\Package\\Thing", ["Thing"]],
    ["Go", 'package p\nimport alias "example/pkg"', "x.go", "example/pkg", ["alias"]],
    ["Java", "import java.util.List;", "x.java", "java.util.List", ["List"]],
    ["C++", "#include <vector>", "x.cpp", "vector", ["*"]],
  ];
  for (const [language, source, file, expectedSource, names] of cases) {
    const result = await parseFile(source, file);
    assert.ok(result, language);
    assert.ok(
      result.imports.some((entry) =>
        entry.source === expectedSource && names.every((name) => entry.names.includes(name))
      ),
      `${language} import was not normalized as expected`
    );
  }
});

test("language conformance: Python imports expose individual imported and local names", async () => {
    const result = await parseFile(
      [
        "import alpha, beta as local",
        "from pkg import one, two as alias",
        "from .relative import item",
        "from allmod import *",
      ].join("\n"),
      "x.py"
    );
    assert.ok(result);
    const refs = result.references.filter((reference) => reference.kind === "import");
    for (const [source, names] of [
      ["alpha", ["alpha"]],
      ["beta", ["beta", "local"]],
      ["pkg", ["one", "two", "alias"]],
      [".relative", ["item"]],
      ["allmod", ["*"]],
    ]) {
      for (const name of names) {
        assert.ok(refs.some((reference) => reference.source === source && reference.name === name));
      }
    }
});

test("language conformance: Go grouped imports preserve inferred, aliased, blank, and dot names", async () => {
    const result = await parseFile(
      'package p\nimport (\n "fmt"\n alias "example/pkg"\n _ "example/side"\n . "example/dot"\n)',
      "x.go"
    );
    assert.ok(result);
    const refs = result.references.filter((reference) => reference.kind === "import");
    for (const [source, name] of [
      ["fmt", "fmt"],
      ["example/pkg", "alias"],
      ["example/side", "_"],
      ["example/dot", "."],
    ]) {
      assert.ok(refs.some((reference) => reference.source === source && reference.name === name));
    }
});

const pendingImportCapabilities = [
  ["Rust", "use std::collections::HashMap;", "x.rs", "std::collections::HashMap"],
  ["C#", "using System.Text;", "x.cs", "System.Text"],
  ["Bash", "source ./helpers.sh", "x.sh", "./helpers.sh"],
  ["SCSS", '@use "theme";', "x.scss", "theme"],
];

for (const [language, source, file, expectedSource] of pendingImportCapabilities) {
  test(
    `language conformance TODO: ${language} module directives become imports`,
    { todo: "module directive extraction is not implemented for this grammar" },
    async () => {
      const result = await parseFile(source, file);
      assert.ok(result?.imports.some((entry) => entry.source === expectedSource));
    }
  );
}

test("language conformance: PHP aliased and grouped use clauses expose individual names", async () => {
    const result = await parseFile(
      "<?php use Vendor\\Package\\Thing as LocalThing;\nuse Vendor\\Package\\{One, Two as LocalTwo};",
      "x.php"
    );
    assert.ok(result);
    const refs = result.references.filter((reference) => reference.kind === "import");
    for (const [source, names] of [
      ["Vendor\\Package\\Thing", ["Thing", "LocalThing"]],
      ["Vendor\\Package\\One", ["One"]],
      ["Vendor\\Package\\Two", ["Two", "LocalTwo"]],
    ]) {
      for (const name of names) {
        assert.ok(refs.some((reference) => reference.source === source && reference.name === name));
      }
    }
});

test(
  "language conformance TODO: HTML delegates embedded scripts to JavaScript",
  { todo: "embedded-language parsing is not implemented" },
  async () => {
    const result = await parseFile("<script>function embedded() {}</script>", "x.html");
    assert.ok(result?.symbols.some((symbol) => symbol.name === "embedded"));
  }
);

test("language conformance: callable references retain language locations", async () => {
  const cases = [
    ["JavaScript", "function run(){\n  helper();\n}", "x.js", 2, 3],
    ["TypeScript", "function run():void {\n  helper();\n}", "x.ts", 2, 3],
    ["Python", "def run():\n    helper()", "x.py", 2, 5],
    ["PHP", "<?php function run(){\n  helper();\n}", "x.php", 2, 3],
    ["Rust", "fn run(){\n  helper();\n}", "x.rs", 2, 3],
    ["Go", "package p\nfunc run(){\n  helper()\n}", "x.go", 3, 3],
    ["Java", "class X { void run(){\n  helper();\n} }", "x.java", 2, 3],
    ["C#", "class X { void Run(){\n  Helper();\n} }", "x.cs", 2, 3, "Helper"],
    ["C++", "void run(){\n  helper();\n}", "x.cpp", 2, 3],
  ];
  for (const [language, source, file, line, column, callName = "helper"] of cases) {
    const result = await parseFile(source, file);
    assert.ok(result, language);
    assert.ok(
      result.references.some((reference) =>
        reference.kind === "usage" &&
        reference.name === callName &&
        reference.line === line &&
        reference.column === column
      ),
      `${language} call location was not extracted`
    );
  }
});

const referenceFilters = [
  ["Rust declaration", "mod net { pub struct Conn; pub fn ping() {} }", "x.rs", ["net", "Conn", "ping"]],
  ["C# declaration", "namespace A { class Box<T> {} }", "x.cs", ["A", "T"]],
  ["CSS selector", ".card { color: red; }", "x.css", ["card"]],
  ["SCSS mixin declaration", "@mixin tone { color:red; }", "x.scss", ["tone"]],
  ["Go package", "package p\nfunc Run() {}", "x.go", ["p"]],
  ["Java package and type parameter", "package p;\nclass Box<T> {}", "x.java", ["p", "T"]],
];

for (const [label, source, file, forbiddenNames] of referenceFilters) {
  test(`language conformance: ${label} identifiers are not usages`, async () => {
      const result = await parseFile(source, file);
      assert.ok(result);
      assert.ok(
        !result.references.some(
          (reference) => reference.kind === "usage" && forbiddenNames.includes(reference.name)
        )
      );
  });
}

test("language conformance: nested declarations retain supported ownership", async () => {
  const cases = [
    ["JavaScript", "class Outer { inner() {} }", "x.js", "inner", "Outer"],
    ["TypeScript", "namespace Outer { export function inner() {} }", "x.ts", "inner", "Outer"],
    ["Python", "class Outer:\n    def inner(self):\n        pass", "x.py", "inner", "Outer"],
    ["PHP", "<?php class Outer { function inner() {} }", "x.php", "inner", "Outer"],
    ["Rust", "mod outer { pub fn inner() {} }", "x.rs", "inner", "outer"],
    ["Go", "package p\ntype Outer struct{}\nfunc (o Outer) Inner() {}", "x.go", "Inner", "Outer"],
    ["Java", "class Outer { void inner() {} }", "x.java", "inner", "Outer"],
    ["C#", "class Outer { void Inner() {} }", "x.cs", "Inner", "Outer"],
    ["C++", "class Outer { void inner() {} };", "x.cpp", "inner", "Outer"],
  ];
  for (const [language, source, file, child, parent] of cases) {
    const result = await parseFile(source, file);
    assert.ok(result, language);
    assert.equal(
      result.symbols.find((symbol) => symbol.name === child)?.parent,
      parent,
      `${language} nested owner`
    );
  }
});

test("language conformance: mixed templates retain host-language capabilities", async () => {
  const tsx = await parseFile("function Card(){ return <widget-card/>; }", "card.tsx");
  const phtml = await parseFile("<main>\n<?= renderCard() ?>\n</main>", "card.phtml");
  const html = await parseFile(
    '<main id="shell"></main><script>function embedded() {}</script>',
    "shell.html"
  );
  assert.ok(tsx?.symbols.some((symbol) => symbol.name === "Card"));
  assert.ok(phtml?.references.some((reference) => reference.name === "renderCard" && reference.line === 2));
  assert.ok(html?.symbols.some((symbol) => symbol.name === "#shell"));
  assert.ok(!html?.symbols.some((symbol) => symbol.name === "embedded"));
});

const malformedCases = [
  ["JavaScript", "js", "function kept() {}\nfunction broken(", "kept"],
  ["TypeScript", "ts", "interface Kept {}\nfunction broken<T(", "Kept"],
  ["TSX", "tsx", "function Kept(){return <div/>}\nconst broken = <", "Kept"],
  ["Python", "py", "def kept():\n    pass\nclass Broken(", "kept"],
  ["PHP", "php", "<?php function kept() {}\nfunction broken(", "kept"],
  ["PHTML", "phtml", "<?php function kept() {} ?>\n<?= broken(", "kept"],
  ["HTML", "html", '<main id="kept"></main>\n<broken', "#kept"],
  ["CSS", "css", ".kept { color:red; }\n.broken {", ".kept"],
  ["SCSS", "scss", "@mixin kept {}\n.broken {", "kept"],
  ["Bash", "sh", "kept() { :; }\nbroken() {", "kept"],
  ["Rust", "rs", "fn kept() {}\nfn broken(", "kept"],
  ["Go", "go", "package p\nfunc Kept() {}\nfunc Broken(", "Kept"],
  ["Java", "java", "class Kept {}\nclass Broken { void x(", "Kept"],
  ["C#", "cs", "class Kept {}\nclass Broken { void X(", "Kept"],
  ["C++", "cpp", "void kept() {}\nvoid broken(", "kept"],
];

for (const [language, extension, source, preservedName] of malformedCases) {
  test(`language conformance: ${language} preserves valid declarations before malformed input`, async () => {
    const result = await parseFile(source, `broken.${extension}`);
    assert.ok(result);
    assert.ok(
      result.symbols.some((symbol) => symbol.name === preservedName),
      `${language} lost the valid declaration before its syntax error`
    );
  });
}
