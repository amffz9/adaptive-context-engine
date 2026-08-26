import assert from "node:assert/strict";
import test from "node:test";

import { buildQueryTerms } from "../dist/relevance.js";

test("natural-language question words do not seed lexical candidates", () => {
  assert.deepEqual(
    buildQueryTerms("how is audio volume scaled by distance").semanticTokens,
    ["audio", "volume", "scaled", "distance"]
  );
  assert.deepEqual(
    buildQueryTerms("where does a selected unit play sound").semanticTokens,
    ["selected", "unit", "play", "sound"]
  );
});
