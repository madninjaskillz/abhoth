// Every page entry whose calls send the CSRF header reads the session first (loadAuth), or its
// POSTs go without the header and are refused ("Missing or wrong CSRF token."): the bug
// machine.html (This Machine, framed in Settings) had before 0.16.43.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const src = join(import.meta.dirname, "..", "src");

test("page entries that send the CSRF header load the session before they render", () => {
  const entries = readdirSync(src).filter((f) => /main\.tsx$/.test(f));
  assert.ok(entries.includes("machine-main.tsx"), entries.join(", "));
  for (const f of entries) {
    const text = readFileSync(join(src, f), "utf8");
    if (!/csrfHeaders/.test(text)) continue;
    assert.match(text, /loadAuth\(\)/, `${f} sends the CSRF header but never loads the session`);
    assert.ok(text.indexOf("loadAuth()") < text.indexOf(".render("), `${f}: loadAuth comes before render`);
  }
});
