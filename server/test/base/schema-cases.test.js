// protocol/schema-cases.json — the conformance cases the three validators of the schema subset run:
// this server's (schema.js), the Rust tool gate's (toolhost/schema.rs) and agent-client's (ask/schema.ts).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { describe, test } from "node:test";
import { checkSchema, validate } from "../../base/schema.js";

const cases = JSON.parse(readFileSync(new URL("../../../protocol/schema-cases.json", import.meta.url), "utf8"));

const loads = (schema) => {
  try {
    checkSchema(schema, "schema");
    return true;
  } catch {
    return false;
  }
};

describe("protocol/schema-cases.json", () => {
  test("every schema case: inside the subset or refused", () => {
    const wrong = cases.schemas.filter((c) => loads(c.schema) !== c.ok).map((c) => c.name);
    assert.deepEqual(wrong, []);
  });

  test("every value case: the same first error, word for word", () => {
    const wrong = [];
    for (const c of cases.values) {
      if (!loads(c.schema)) wrong.push(`${c.name}: schema refused`);
      else if (validate(c.schema, c.value, cases.root) !== c.error) wrong.push(c.name);
    }
    assert.deepEqual(wrong, []);
  });
});
