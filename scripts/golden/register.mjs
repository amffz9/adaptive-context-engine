// TEMPORARY (Rust port, deleted at cutover). Preloaded with `--import` while the Node test suite
// runs, to record every source the oracle parses and what it returned. See make-goldens.mjs.
import { register } from "node:module";
register("./hooks.mjs", import.meta.url);
