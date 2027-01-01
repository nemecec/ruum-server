import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

/** The root of the repository. */
function root(): string {
  let dir = dirname(fileURLToPath(import.meta.url));
  while (!existsSync(join(dir, "gallery"))) dir = dirname(dir);
  return dir;
}

test("the copies of the SDK in the gallery are its build output (npm run vendor)", () => {
  const gallery = join(root(), "gallery");
  const sdk = join(root(), "sdk", "node", "packages", "app");
  const built = readdirSync(join(sdk, "dist", "src")).sort();
  const copies = readdirSync(gallery)
    .map((t) => join(gallery, t, "app", "vendor", "ruum-app"))
    .filter((d) => existsSync(d));
  assert.ok(copies.length >= 2);
  for (const copy of copies) {
    assert.deepEqual(readdirSync(join(copy, "dist", "src")).sort(), built, copy);
    for (const f of ["package.json", ...built.map((b) => join("dist", "src", b))]) {
      assert.ok(readFileSync(join(copy, f)).equals(readFileSync(join(sdk, f))), `${copy}: ${f}`);
    }
  }
});
