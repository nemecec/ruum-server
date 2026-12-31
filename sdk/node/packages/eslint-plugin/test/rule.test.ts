import { test, describe, it, after } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { RuleTester } from "eslint";
import rule from "../src/no-secret-log-fields.js";
import plugin, { findManifestSecrets, secretNamesFromManifest } from "../src/index.js";

// RuleTester reports through the test framework's describe/it.
(RuleTester as unknown as { describe: unknown; it: unknown; afterAll: unknown }).describe = describe;
(RuleTester as unknown as { it: unknown }).it = it;
(RuleTester as unknown as { afterAll: unknown }).afterAll = after;

const tester = new RuleTester({ languageOptions: { ecmaVersion: 2024, sourceType: "module" } });

const IMPORT = 'import { log } from "@ruum/log";\n';

tester.run("no-secret-log-fields", rule, {
  valid: [
    { code: `${IMPORT}log.info("order {orderId} paid", { orderId, amount: 3 });` },
    { code: `${IMPORT}log.info("author {author}", { author: "x", keyboard: 1, passenger: 2 });` },
    { code: `console.log("status", { status: 200, route: "/a" });` },
    { code: `console.log(process.env.NODE_ENV, process.env.PORT);` },
    // Not a logger: another library's `info` with a password field is out of scope.
    { code: `const db = makeDb(); db.info({ password: "x" });` },
    { code: `import { log } from "other-log"; log.info("x", { password: 1 });` },
    // A secret name used as a value is fine; only keys and process.env values count.
    { code: `${IMPORT}log.info("rotated {name}", { name: "STRIPE_KEY" });`, options: [{ secrets: ["STRIPE_KEY"], manifest: false }] },
    // A computed key that is not a literal cannot be judged.
    { code: `${IMPORT}log.info("x", { [k]: 1 });` },
    { code: `${IMPORT}const f = { orderId: 1 }; log.info("x", f);` },
    // Aliases of process.env and method chains: a name that is not secret is fine.
    {
      code: `const env = process.env; const e2 = env;\nconsole.log(env.NODE_ENV, e2.PORT, process.env.NODE_ENV.trim(), env.hasOwnProperty("STRIPE_KEY"));`,
      options: [{ secrets: ["STRIPE_KEY"], manifest: false }],
    },
    { code: `${IMPORT}log.info("x", { n: order.items.length, s: status.trim() });` },
    // Optional chaining and destructuring of non-secret env vars are allowed.
    { code: `${IMPORT}const { NODE_ENV, PORT = "8080" } = process.env; log.info("x", { e: process.env?.NODE_ENV?.trim(), NODE_ENV, PORT });` },
    { code: `import { createLogger } from "@ruum/log";\ncreateLogger().info("x", { orderId: 1 });` },
    { code: `import { env } from "./settings.js";\nconst { env: other } = settings;\nconsole.log(env, other, env.STRIPE_KEY);`, options: [{ secrets: ["STRIPE_KEY"], manifest: false }] },
  ],
  invalid: [
    {
      code: `${IMPORT}log.info("login {user}", { user, password });`,
      errors: [{ messageId: "deniedField", data: { name: "password" } }],
    },
    {
      code: `console.log("auth", { apiKey: k, "set-cookie": c, nested: { access_token: t } });`,
      errors: [{ messageId: "deniedField" }, { messageId: "deniedField" }, { messageId: "deniedField" }],
    },
    {
      // Aliased import and a child logger.
      code: `import { log as l } from "@ruum/log";\nl.child({ sessionId }).warn("x", { userPassword: p });`,
      errors: [{ messageId: "deniedField", data: { name: "sessionId" } }, { messageId: "deniedField", data: { name: "userPassword" } }],
    },
    {
      code: `import ruumLog from "@ruum/log";\nruumLog.error("x", { token: t });`,
      errors: [{ messageId: "deniedField" }],
    },
    {
      code: `import * as rl from "@ruum/log";\nrl.log.debug("x", { client_secret: s }); const lg = rl.createLogger({ fields: { jwt } }); lg.info("y", { cvv });`,
      errors: [{ messageId: "deniedField" }, { messageId: "deniedField" }, { messageId: "deniedField" }],
    },
    {
      code: `import { createLogger as mk } from "@ruum/log";\nconst a = mk(); const b = a.child({}); b.fatal("x", { privateKey });`,
      errors: [{ messageId: "deniedField", data: { name: "privateKey" } }],
    },
    {
      // Spread objects.
      code: `${IMPORT}const extra = { secret: s }; log.info("x", { ...extra, ok: 1 }); log.info("y", { ...{ pwd } });`,
      errors: [{ messageId: "deniedField", data: { name: "secret" } }, { messageId: "deniedField", data: { name: "pwd" } }],
    },
    {
      // Computed keys that are string literals and plain template literals.
      code: `${IMPORT}log.info("x", { ["authorization"]: h, [\`x-api-key\`]: k });`,
      errors: [{ messageId: "deniedField" }, { messageId: "deniedField" }],
    },
    {
      // A manifest secret, matched across naming styles.
      code: `${IMPORT}log.info("pay", { stripeKey: k, STRIPE_KEY: k2 });`,
      options: [{ secrets: ["STRIPE_KEY"], manifest: false }],
      errors: [
        { messageId: "manifestSecret", data: { name: "stripeKey", secret: "STRIPE_KEY" } },
        { messageId: "manifestSecret", data: { name: "STRIPE_KEY", secret: "STRIPE_KEY" } },
      ],
    },
    {
      code: `console.log(process.env); console.error("env", { env: process.env });`,
      errors: [{ messageId: "processEnv" }, { messageId: "processEnv" }],
    },
    {
      code: `${IMPORT}log.info("x", { k: process.env.STRIPE_KEY, d: process.env["DB_PASSWORD"], r: process.env.RUUM_SECRET_X });`,
      options: [{ secrets: ["STRIPE_KEY"], manifest: false }],
      errors: [{ messageId: "envSecret" }, { messageId: "envSecret" }, { messageId: "envSecret" }],
    },
    {
      // Template literals and concatenation in console calls; JSON.stringify; an alias of process.env.
      code: "const env = process.env;\nconsole.log(`key ${process.env.API_TOKEN}`); console.log('k=' + process.env.MY_SECRET); console.log(JSON.stringify(env));",
      // Reports are sorted by place: the alias is reported where process.env is read.
      errors: [{ messageId: "processEnv", line: 1 }, { messageId: "envSecret" }, { messageId: "envSecret" }],
    },
    {
      code: `console.info({ ...process.env });`,
      errors: [{ messageId: "processEnv" }],
    },
    {
      // An alias of process.env (also an alias of the alias) and method chains on a secret value.
      code: "const env = process.env; const e2 = env;\nconsole.log(env.STRIPE_KEY); console.log(e2['STRIPE_KEY']); console.log(process.env.STRIPE_KEY.trim()); console.log(env.STRIPE_KEY.slice(0, 4).toUpperCase());",
      options: [{ secrets: ["STRIPE_KEY"], manifest: false }],
      errors: [{ messageId: "envSecret" }, { messageId: "envSecret" }, { messageId: "envSecret" }, { messageId: "envSecret" }],
    },
    {
      code: `${IMPORT}const k = process.env.STRIPE_KEY;\nlog.info("x", { prefix: k.slice(0, 4) });`,
      options: [{ secrets: ["STRIPE_KEY"], manifest: false }],
      errors: [{ messageId: "envSecret" }],
    },
    {
      // Optional chaining on process.env and its secret values.
      code: `${IMPORT}log.info("k", { a: process.env.STRIPE_KEY?.slice(0, 4), b: process.env?.STRIPE_KEY, c: process?.env?.STRIPE_KEY });`,
      options: [{ secrets: ["STRIPE_KEY"], manifest: false }],
      errors: [{ messageId: "envSecret" }, { messageId: "envSecret" }, { messageId: "envSecret" }],
    },
    {
      code: `console.log(process?.env);`,
      errors: [{ messageId: "processEnv" }],
    },
    {
      // Binding connection URLs and egress proxy URLs hold credentials.
      code: `${IMPORT}log.info("db", { url: process.env.RUUM_BINDING_DB, p1: process.env.HTTPS_PROXY, p2: process.env.HTTP_PROXY, p3: process.env.https_proxy });`,
      errors: [{ messageId: "envSecret" }, { messageId: "envSecret" }, { messageId: "envSecret" }, { messageId: "envSecret" }],
    },
    {
      // Destructuring from process.env (direct, renamed with default, rest, and from alias).
      code: `${IMPORT}const { STRIPE_KEY } = process.env;\nlog.info("x", { v: STRIPE_KEY });`,
      options: [{ secrets: ["STRIPE_KEY"], manifest: false }],
      errors: [{ messageId: "envSecret", data: { name: "STRIPE_KEY" } }],
    },
    {
      code: `${IMPORT}const { STRIPE_KEY: key = "" } = process.env;\nlog.info("x", { v: key?.slice(0, 4) });`,
      options: [{ secrets: ["STRIPE_KEY"], manifest: false }],
      errors: [{ messageId: "envSecret", data: { name: "STRIPE_KEY" } }],
    },
    {
      code: `${IMPORT}const { NODE_ENV, ...rest } = process.env;\nlog.info("x", { r: rest });`,
      errors: [{ messageId: "processEnv" }],
    },
    {
      code: `${IMPORT}const { NODE_ENV, ...rest } = process.env;\nlog.info("x", { k: rest.STRIPE_KEY });`,
      options: [{ secrets: ["STRIPE_KEY"], manifest: false }],
      errors: [{ messageId: "envSecret", data: { name: "STRIPE_KEY" } }],
    },
    {
      code: `const env = process.env; const { RUUM_BINDING_DB: db } = env;\nconsole.log(db);`,
      errors: [{ messageId: "envSecret", data: { name: "RUUM_BINDING_DB" } }],
    },
    {
      // `env` taken from the process module.
      code: `import { env } from "node:process";\nconst { STRIPE_KEY: k } = env;\nconsole.log(env.STRIPE_KEY, k, env);`,
      options: [{ secrets: ["STRIPE_KEY"], manifest: false }],
      errors: [{ messageId: "envSecret" }, { messageId: "envSecret" }, { messageId: "processEnv" }],
    },
    {
      code: `const { env: e } = process;\nconsole.log(e.STRIPE_KEY);`,
      options: [{ secrets: ["STRIPE_KEY"], manifest: false }],
      errors: [{ messageId: "envSecret" }],
    },
    {
      // Direct chained createLogger() calls.
      code: `import { createLogger } from "@ruum/log";\ncreateLogger().info("x", { password });`,
      errors: [{ messageId: "deniedField", data: { name: "password" } }],
    },
    {
      code: `import * as rl from "@ruum/log";\nrl.createLogger().info("x", { token });`,
      errors: [{ messageId: "deniedField", data: { name: "token" } }],
    },
    {
      code: `import { createLogger } from "@ruum/log";\ncreateLogger().child({ a: 1 }).warn("x", { secret });`,
      errors: [{ messageId: "deniedField", data: { name: "secret" } }],
    },
    {
      code: `console.log(Buffer.from(process.env.STRIPE_KEY));`,
      options: [{ secrets: ["STRIPE_KEY"], manifest: false }],
      errors: [{ messageId: "envSecret", data: { name: "STRIPE_KEY" } }],
    },
  ],
});

describe("the manifest", () => {
  it("reads the short and the long form of secrets", () => {
    assert.deepEqual(secretNamesFromManifest("name: a\nsecrets:\n  - STRIPE_KEY\n  - 'MAIL_PASS'\nroles: []\n"), ["STRIPE_KEY", "MAIL_PASS"]);
    assert.deepEqual(secretNamesFromManifest("name: a\nsecrets:\n- STRIPE_KEY\n- 'MAIL_PASS'\nroles: []\n"), ["STRIPE_KEY", "MAIL_PASS"]);
    assert.deepEqual(secretNamesFromManifest("secrets:\nroles:\n- ADMIN\n"), []);
    assert.deepEqual(
      secretNamesFromManifest("secrets:\n  SESSION_KEY:\n    generate: random-32-bytes\n    rotate: 90d\n  STRIPE_KEY: { entered: true }\nbindings: {}\n"),
      ["SESSION_KEY", "STRIPE_KEY"],
    );
    assert.deepEqual(secretNamesFromManifest("secrets: [A_KEY, \"B_KEY\"]  # c\n"), ["A_KEY", "B_KEY"]);
    assert.deepEqual(secretNamesFromManifest("secrets: {X_KEY: {generate: random-16-bytes}, Y: {entered: true}}\n"), ["X_KEY", "Y"]);
    assert.deepEqual(secretNamesFromManifest("name: none\n"), []);
  });

  it("reads flow collections that span several lines or start on the next line", () => {
    assert.deepEqual(secretNamesFromManifest("secrets: [\n  STRIPE_KEY,\n  \"MAIL_PASS\"  # the mail\n]\nroles: [OTHER_X]\n"), ["STRIPE_KEY", "MAIL_PASS"]);
    assert.deepEqual(secretNamesFromManifest("secrets: [\n  STRIPE_KEY\n]\n"), ["STRIPE_KEY"]);
    assert.deepEqual(secretNamesFromManifest("secrets:\n  [STRIPE_KEY, MAIL_PASS]\nroles: [OTHER_X]\n"), ["STRIPE_KEY", "MAIL_PASS"]);
    assert.deepEqual(
      secretNamesFromManifest("secrets:\n  { X_KEY: { entered: true }, Y_KEY: { entered: true } }\nbindings: {}\n"),
      ["X_KEY", "Y_KEY"],
    );
    assert.deepEqual(
      secretNamesFromManifest("secrets: {\n  X_KEY: {generate: random-16-bytes},\n  Y_KEY: {\n    entered: true\n  }\n}\nbindings: {NOT_A_SECRET: 1}\n"),
      ["X_KEY", "Y_KEY"],
    );
    // A bracket inside quotes or a comment does not end the collection.
    assert.deepEqual(secretNamesFromManifest("secrets: [ # a ] comment\n  'A_KEY',\n  B_KEY\n]\n"), ["A_KEY", "B_KEY"]);
  });

  it("re-reads app.yaml when it is added or modified", () => {
    const dir = mkdtempSync(join(tmpdir(), "ruum-o5-cache-"));
    try {
      assert.deepEqual(findManifestSecrets(dir), []);
      writeFileSync(join(dir, "app.yaml"), "secrets:\n- FIRST_KEY\n");
      assert.deepEqual(findManifestSecrets(dir), ["FIRST_KEY"]);
      writeFileSync(join(dir, "app.yaml"), "secrets:\n- FIRST_KEY\n- SECOND_KEY\n");
      assert.deepEqual(findManifestSecrets(dir), ["FIRST_KEY", "SECOND_KEY"]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

});

// The rule finds app.yaml above the linted file.
const manifestDir = mkdtempSync(join(tmpdir(), "ruum-o5-lint-"));
writeFileSync(join(manifestDir, "app.yaml"), "secrets:\n  - SHOP_API_PIN_CODE\n  - WEBHOOK_HMAC\n");
mkdirSync(join(manifestDir, "src", "lib"), { recursive: true });
const lintedFile = join(manifestDir, "src", "lib", "pay.js");
after(() => rmSync(manifestDir, { recursive: true, force: true }));
// A multi-line flow list in app.yaml.
const flowDir = mkdtempSync(join(tmpdir(), "ruum-o5-lint-flow-"));
writeFileSync(join(flowDir, "app.yaml"), "name: shop\nsecrets: [\n  STRIPE_KEY\n]\n");
const flowFile = join(flowDir, "index.js");
after(() => rmSync(flowDir, { recursive: true, force: true }));
tester.run("manifest lookup, multi-line flow list", rule, {
  valid: [{ code: `console.log(process.env.NODE_ENV);`, filename: flowFile }],
  invalid: [{ code: `console.log(process.env.STRIPE_KEY);`, filename: flowFile, errors: [{ messageId: "envSecret" }] }],
});

tester.run("manifest lookup", rule, {
  valid: [{ code: `console.log({ webhook: 1 });`, filename: lintedFile }],
  invalid: [
    {
      code: `console.log({ webhookHmac: h });`,
      filename: lintedFile,
      errors: [{ messageId: "manifestSecret", data: { name: "webhookHmac", secret: "WEBHOOK_HMAC" } }],
    },
  ],
});

test("the plugin exports the rule and a recommended config", () => {
  assert.equal(plugin.rules["no-secret-log-fields"], rule);
  assert.deepEqual((plugin.configs["recommended"] as { rules: unknown }).rules, { "ruum/no-secret-log-fields": "error" });
});
