# Language parser test coverage

This document describes the parser contract exercised by `tests/language-conformance.test.mjs` and the focused parser suites. “Supported” means ACE can parse or inspect the extension; it does not mean every language exposes identical symbols, imports, or references.

| Language | Extensions | Symbols and locations | Imports | References | Nesting | Templates / recovery |
| --- | --- | --- | --- | --- | --- | --- |
| JavaScript | `js`, `jsx`, `mjs`, `cjs` | Functions, classes, methods, values | Structured default, named, namespace, side-effect, re-export | Calls and members | Class members | JSX and malformed recovery |
| TypeScript | `ts`, `tsx` | JS constructs plus interfaces, types, enums, namespaces | Structured value and type-only bindings | Calls and members | Namespaces and class members | TSX and malformed recovery |
| Python | `py` | Functions and classes | Multiple, aliased, relative, and wildcard imports | Calls and attributes | Nested classes and methods | Malformed recovery |
| PHP | `php`, `phtml` | Functions, classes, methods, constants, properties | Basic, aliased, grouped, function, and const `use` clauses | Global, qualified, member, and scoped calls | Class members | Mixed PHTML and malformed recovery |
| HTML | `html`, `htm` | ID elements and custom components | — | — | Nested elements are traversed | Host HTML recovery; embedded script/style code is not separately parsed |
| CSS | `css` | Selectors | — | No semantic reference contract | Nested media rules | Malformed recovery |
| SCSS | `scss` | Mixins, functions, nested selectors | `@use` / `@forward` not modeled | Syntactic identifiers only | Nested selectors | Malformed recovery |
| Bash | `sh`, `bash`, `zsh` | Functions | `source` not modeled | Command names not modeled | — | Malformed recovery |
| Rust | `rs` | Functions, structs, traits, impls, enums, modules | `use` not modeled | Syntactic name candidates | Module ownership | Malformed recovery |
| Go | `go` | Functions, types, methods, fields, constants, variables | Grouped, inferred, aliased, blank, and dot imports | Calls and selectors | Receiver ownership | Malformed recovery is permissive |
| Java | `java` | Classes and methods | Import declarations | Syntactic call candidates | Class members | Malformed recovery |
| Kotlin | `kt`, `kts` | Classes, interfaces, enums, objects, companion objects, functions, methods, properties, constants | Plain, wildcard, and aliased imports | Syntactic usages and member candidates | Class, interface, enum and object members | Malformed recovery |
| C# | `cs` | Namespaces, classes, structs, methods, properties | `using` not modeled | Syntactic call/member candidates | Namespace and class ownership | Malformed recovery |
| C++ | `h`, `cpp`, `cc`, `cxx`, `hpp`, `hh`, `hxx` | Namespaces, classes, structs, enums, functions, methods, variables, macros | `#include` | Calls, members, scoped names | Namespace/class ownership | Templates, macro recovery, malformed recovery |
| JSON | `json` | Intentionally no structural symbols | — | — | — | Parsed for inspection |
| SQL | `sql` | Intentionally raw text | — | — | — | Available for inspection |
| YAML | `yaml`, `yml` | Intentionally raw text | — | — | — | Available for inspection |

## Known gaps exposed by the conformance audit

- Rust `use`, C# `using`, Bash `source`, and CSS/SCSS module directives do not currently produce `ImportInfo` records.
- HTML uses the HTML grammar for the complete file. JavaScript and CSS inside `<script>` and `<style>` are not delegated to their own grammars.
- Reference records are syntax-level name candidates rather than resolved bindings. The conformance suite filters known declaration and package-name false positives while preserving actual call candidates.
- Structured imports preserve the remote name, local name, module source, and token locations. They do not resolve a module, follow a local alias call back to its exported definition, or account for local shadowing. A lookup can therefore find both sides of an import binding, while later usages remain candidates under the local spelling.
- Member, scoped, type, and qualified-name records describe syntax roles. They do not prove that two same-named records refer to the same declaration.
- Local binding declarations can remain syntax candidates. Known examples include names introduced by Go short declarations such as `y := x` and by Go range clauses.
- Tree-sitter recovery can expose incomplete declarations. In particular, an incomplete Go `func Broken(` currently appears as a symbol, so recovery tests assert preservation of valid earlier declarations rather than absence of all recovered nodes.
- `parseFile` lowercases extensions, but filesystem discovery uses platform-sensitive matching. Uppercase extensions can be discovered on macOS/Windows and missed on Linux.
- `.c` is not a supported extension. Header extensions use the C++ grammar, including `.h`.

The focused suites remain authoritative for deeper behavior: `parser-cpp.test.mjs`, `parser-nesting.test.mjs`, `parser-references.test.mjs`, `parser-kotlin.test.mjs`, and `parser.test.mjs`.
