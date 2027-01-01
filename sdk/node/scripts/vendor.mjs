// Writes the copies of @ruum/app in the gallery again: package.json and the build output dist/src of
// every app in gallery/*/app/vendor/ruum-app, byte for byte. Run: npm run vendor.
// packages/app/test/vendor.test.ts fails when a copy is not the build output.
import { chmodSync, cpSync, existsSync, readdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const sdk = fileURLToPath(new URL("../packages/app", import.meta.url));
const gallery = fileURLToPath(new URL("../../../gallery", import.meta.url));

for (const template of readdirSync(gallery).sort()) {
  const copy = join(gallery, template, "app", "vendor", "ruum-app");
  if (!existsSync(copy)) continue;
  rmSync(copy, { recursive: true });
  cpSync(join(sdk, "package.json"), join(copy, "package.json"));
  cpSync(join(sdk, "dist", "src"), join(copy, "dist", "src"), { recursive: true });
  chmodSync(join(copy, "dist", "src", "cli.js"), 0o644); // npm ci makes it executable here; npm does so again in the app
  console.log(`wrote ${copy}`);
}
