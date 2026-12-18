# Language parser test coverage

This document describes what each language's parser extracts. The contract is exercised by the recorded parser outputs in `tests/golden/parse/` and `crates/ace-lang/tests/inline_goldens.jsonl` (run by `cargo test -p ace-lang`) and by the black-box tests in `crates/ace-cli/tests/`. “Supported” means ACE can parse or inspect the extension; it does not mean every language exposes identical symbols, imports, or references.

| Language | Extensions | Symbols and locations | Imports | References | Nesting | Templates / recovery |
| --- | --- | --- | --- | --- | --- | --- |
| JavaScript | `js`, `jsx`, `mjs`, `cjs` | Functions, classes, methods, values | Structured default, named, namespace, side-effect, re-export | Calls and members | Class members | JSX and malformed recovery |
| TypeScript | `ts`, `tsx` | JS constructs plus interfaces and their method and property signatures, overload and ambient (`declare`) function signatures, abstract methods, types, enums, namespaces | Structured value and type-only bindings | Calls and members | Namespaces and class members | TSX and malformed recovery |
| Python | `py` | Functions and classes | Multiple, aliased, relative, and wildcard imports | Calls and attributes | Nested classes and methods | Malformed recovery |
| PHP | `php`, `phtml` | Functions, classes, methods, constants, properties, enum cases | Basic, aliased, grouped, function, and const `use` clauses | Global, qualified, member, and scoped calls | Class members | Mixed PHTML and malformed recovery |
| HTML | `html`, `htm` | ID elements and custom components, plus the JavaScript in `<script>` and the CSS in `<style>` | From `<script>` | From `<script>` and `on*` event-handler attributes | Nested elements are traversed | Host HTML recovery; JSON-LD, import maps, other `type`s and minified blocks are skipped |
| Svelte | `svelte` | The component, named after its file (`Button.svelte` is `Button`); `<script>` (JS or TS, instance and module) and `<style>` (CSS or SCSS) symbols, Svelte 4 `$:` assignments, and `{#snippet}` blocks as functions; markup makes no other symbols | From `<script>` | Script code, markup expressions and block arguments, component tags (`<Button>`, `<Foo.Bar>`), `use:`/`transition:`/`bind:`/`class:` directives; a store read `$count` is a reference to `count` | Snippets nest; markup inside a snippet takes it as context | Host recovery; `lang` other than js/ts/css/scss is skipped |
| CSS | `css` | Selectors | — | No semantic reference contract | Rules nested in `@media`, `@layer`, `@container` | Malformed recovery |
| SCSS | `scss` | Mixins, functions, nested selectors, `$variables` | `@use` (namespace from `as`, else the URL's last segment) and `@forward` (`as` prefix, `show` list); `@import` not modeled | Syntactic identifiers only | Nested selectors | Malformed recovery |
| Bash | `sh`, `bash`, `zsh` | Functions | `source` and `.`, with the path as written (variables and command substitutions kept, not resolved) | Command names not modeled | — | Malformed recovery |
| Rust | `rs` | Functions, structs, traits and their function signatures, impls, enums, modules, `macro_rules!` macros | `use` (one record per item: grouped, nested, aliased, `self` and glob) and `extern crate` | Syntactic name candidates | Module ownership | Malformed recovery |
| Go | `go` | Functions, types, methods, fields, constants, variables | Grouped, inferred, aliased, blank, and dot imports | Calls and selectors | Receiver ownership | Malformed recovery is permissive |
| Java | `java` | Classes, interfaces, enums, records, annotation types, methods, fields, constants | Import declarations | Syntactic call candidates | Class members | Malformed recovery |
| Kotlin | `kt`, `kts` | Classes, interfaces, enums, objects, companion objects, functions, methods, properties, constants | Plain, wildcard, and aliased imports | Syntactic usages and member candidates | Class, interface, enum and object members | Malformed recovery |
| C# | `cs` | Namespaces, classes, structs, interfaces, methods (overloads, interface and abstract methods with their full multi-line signature), properties, fields, events, indexers, operators | `using`, `global using`, `using static` and `using Alias = Type` | Syntactic call/member candidates | Namespace and class ownership | Malformed recovery |
| C | `c` (lower case) | Functions (K&R definitions included), structs, unions, enums and their members, typedefs (with the members of the type they define), variables, macros | `#include` (a computed `#include NAME` keeps `NAME`) | Calls, members | Struct/union/enum members | Parsed with the C++ grammar; C++ keywords used as names are read as names |
| C++ | `h`, `C` (upper case), `cpp`, `cc`, `cxx`, `hpp`, `hh`, `hxx` | Namespaces, classes, structs, enums, functions, methods, variables, macros, types defined inside typedefs and declarations | `#include` | Calls, members, scoped names | Namespace/class ownership | Templates, macro recovery, malformed recovery |
| JSON | `json` | Intentionally no structural symbols | — | — | — | Parsed for inspection |
| SQL | `sql` | Intentionally raw text | — | — | — | Available for inspection |
| YAML | `yaml`, `yml` | Intentionally raw text | — | — | — | Available for inspection |

## Known gaps

- CSS and SCSS `@import` do not produce `ImportInfo` records. The names inside a Rust `use`, C# `using` or SCSS `@use`/`@forward` are import records, not usages.
- HTML and Svelte code in `<script>`, `<style>` and Svelte markup is extracted with the JavaScript, TypeScript, CSS and SCSS rules at the host file's positions. The Svelte `{@attach}` tag is not in the grammar yet and is not extracted.
- Destructured declarations are one symbol named by the pattern, so Svelte 5 props (`let { name } = $props()`) appear as `{ name }`, as they do in JS/TS files.
- Reference records are syntax-level name candidates rather than resolved bindings. Parameter names, keyword-argument names and assignment targets are not recorded as usages.
- Structured imports preserve the remote name, local name, module source, and token locations. They do not resolve a module, follow a local alias call back to its exported definition, or account for local shadowing. A lookup can therefore find both sides of an import binding, while later usages remain candidates under the local spelling.
- Member, scoped, type, and qualified-name records describe syntax roles. They do not prove that two same-named records refer to the same declaration.
- Tree-sitter recovery can expose incomplete declarations. In particular, an incomplete Go `func Broken(` currently appears as a symbol, so recovery tests assert preservation of valid earlier declarations rather than absence of all recovered nodes.
- Extensions are matched case-insensitively from the file name on every platform (`Foo.TS` is TypeScript on Linux too). The one case that matters is `.c`: lower-case `.c` is C and upper-case `.C` is C++, read from the name, so a case-insensitive file system gives the same result.
- C has no grammar of its own: `.c` files use the C++ grammar with C++-only keywords read as names, and K&R definitions recovered from the parse errors. `.h` headers are read as C++, so a header that uses a C++ keyword as a name (`int new;`) can still lose that declaration. Code in `#if 0` blocks is extracted like any other.
- In C and C++, a struct field's own name is also listed as a usage reference at its declaration.
- TypeScript call, construct and index signatures in an interface (`(x): y`, `new (): T`, `[key: string]: T`) have no name and are not symbols. Java interface methods keep the first-line signature (with its `;`).
