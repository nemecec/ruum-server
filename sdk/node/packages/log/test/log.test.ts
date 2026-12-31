import { test } from "node:test";
import assert from "node:assert/strict";
import { BINARY, createLogger, HIDDEN, TOO_LONG, type Sink } from "../src/index.js";

function capture(): { sink: Sink; lines: () => Record<string, unknown>[]; raw: () => string } {
  let out = "";
  return {
    sink: { write: (s: string) => (out += s) },
    lines: () => out.trim().split("\n").filter(Boolean).map((l) => JSON.parse(l) as Record<string, unknown>),
    raw: () => out,
  };
}

const fixed = () => new Date("2026-11-19T10:00:00.000Z");

test("one JSON object per line with the template as its own field", () => {
  const c = capture();
  const log = createLogger({ sink: c.sink, now: fixed });
  log.info("order {orderId} paid", { orderId: "o-17" });
  log.warn("plain text");
  assert.ok(c.raw().endsWith("\n"));
  assert.equal(c.raw().split("\n").length, 3);
  const [a, b] = c.lines();
  assert.deepEqual(a, {
    time: "2026-11-19T10:00:00.000Z",
    severity_number: 9,
    severity_text: "INFO",
    template: "order {orderId} paid",
    fields: { orderId: "o-17" },
  });
  assert.equal(b?.["severity_number"], 13);
  assert.deepEqual(b?.["fields"], {});
});

test("no field value is put into the template", () => {
  const c = capture();
  const log = createLogger({ sink: c.sink, now: fixed });
  log.info("hello {name}", { name: "Mari Tamm" });
  const [a] = c.lines();
  assert.equal(a?.["template"], "hello {name}");
  assert.ok(!String(a?.["template"]).includes("Mari"));
});

test("denied field names are written as the hidden marker, also nested, also in child loggers", () => {
  const c = capture();
  const log = createLogger({ sink: c.sink, now: fixed, fields: { apiKey: "base-value-1" } });
  log.info("login {user}", {
    user: "u1",
    password: "pw-value-2",
    nested: { access_token: "tok-value-3", ok: 1, deeper: [{ "set-cookie": "c-value-4" }] },
  });
  log.child({ sessionId: "s-value-5" }).error("boom");
  const raw = c.raw();
  for (const v of ["base-value-1", "pw-value-2", "tok-value-3", "c-value-4", "s-value-5"]) {
    assert.ok(!raw.includes(v), `${v} must not be written`);
  }
  const [a, b] = c.lines();
  const f = a?.["fields"] as Record<string, any>;
  assert.equal(f["password"], HIDDEN);
  assert.equal(f["apiKey"], HIDDEN);
  assert.equal(f["nested"]["access_token"], HIDDEN);
  assert.equal(f["nested"]["ok"], 1);
  assert.equal(f["nested"]["deeper"][0]["set-cookie"], HIDDEN);
  assert.equal(f["user"], "u1");
  assert.equal((b?.["fields"] as Record<string, unknown>)["sessionId"], HIDDEN);
});

test("a denied getter is never read, also in createLogger and child", () => {
  const c = capture();
  let read = false;
  const makeDenied = (name: string) =>
    Object.defineProperty({}, name, {
      enumerable: true,
      get() {
        read = true;
        throw new Error("getter called");
      },
    });
  const log = createLogger({ sink: c.sink, now: fixed, fields: makeDenied("apiKey") });
  log.info("t", makeDenied("token"));
  const child = log.child(makeDenied("password"));
  child.info("c", { ok: 1 });
  assert.equal(read, false);
  const [a, b] = c.lines();
  assert.equal((a?.["fields"] as Record<string, unknown>)["apiKey"], HIDDEN);
  assert.equal((a?.["fields"] as Record<string, unknown>)["token"], HIDDEN);
  assert.equal((b?.["fields"] as Record<string, unknown>)["password"], HIDDEN);
  assert.equal((b?.["fields"] as Record<string, unknown>)["ok"], 1);
});

test("levels follow OTel severities and the minimum level", () => {
  const c = capture();
  const log = createLogger({ sink: c.sink, now: fixed, level: "warn" });
  log.trace("a");
  log.debug("b");
  log.info("c");
  log.warn("d");
  log.error("e");
  log.fatal("f");
  assert.deepEqual(
    c.lines().map((l) => [l["severity_text"], l["severity_number"]]),
    [["WARN", 13], ["ERROR", 17], ["FATAL", 21]],
  );
  const all = capture();
  const t = createLogger({ sink: all.sink, now: fixed, level: "trace" });
  t.trace("a");
  t.debug("b");
  assert.deepEqual(all.lines().map((l) => l["severity_number"]), [1, 5]);
});

test("values JSON cannot hold, cycles and errors are written safely", () => {
  const c = capture();
  const log = createLogger({ sink: c.sink, now: fixed });
  const cyc: Record<string, unknown> = { a: 1 };
  cyc["self"] = cyc;
  log.error("failed {err}", { err: new Error("bad thing"), big: 10n, cyc, nan: NaN, u: undefined });
  const [a] = c.lines();
  const f = a?.["fields"] as Record<string, any>;
  assert.equal(f["err"]["message"], "bad thing");
  assert.equal(f["big"], "10");
  assert.equal(f["cyc"]["self"], "[circular]");
  assert.equal(f["nan"], "NaN");
  assert.equal(f["u"], null);
});

test("an error's name and message are cleaned like any field", () => {
  const c = capture();
  const log = createLogger({ sink: c.sink, now: fixed });
  const odd = new Error("failed");
  (odd as unknown as { name: unknown }).name = { access_token: "tok-secret-1" };
  const oddMessage = new Error("x");
  (oddMessage as unknown as { message: unknown }).message = { password: "pw-secret-2" };
  log.error("failed", { err: odd, err2: oddMessage, plain: new TypeError("plain one") });
  const raw = c.raw();
  assert.ok(!raw.includes("tok-secret-1"));
  assert.ok(!raw.includes("pw-secret-2"));
  const f = c.lines()[0]?.["fields"] as Record<string, any>;
  assert.equal(f["err"]["name"]["access_token"], HIDDEN);
  assert.equal(f["err2"]["message"]["password"], HIDDEN);
  // Control: a normal error keeps its name and message.
  assert.equal(f["plain"]["name"], "TypeError");
  assert.equal(f["plain"]["message"], "plain one");
});

test("a field named __proto__ stays in the line", () => {
  const c = capture();
  const log = createLogger({ sink: c.sink, now: fixed });
  log.info("x", JSON.parse('{"__proto__":{"a":1},"b":2}'));
  const f = c.lines()[0]?.["fields"] as Record<string, any>;
  assert.deepEqual(Object.keys(f), ["__proto__", "b"]);
});

test("a string over the limit is dropped whole, never cut, so no prefix of a secret is written", () => {
  // Kimi review of O-5 (run 13), finding 1: an app secret may have 8192 characters
  // (SetAppSecretRequest). The platform redacts only whole values, so a cut prefix would leak.
  const secret = "S3cr".repeat(2048);
  assert.equal(secret.length, 8192);
  const long = `failed: ${secret}`;
  const c = capture();
  const log = createLogger({ sink: c.sink, now: fixed });
  log.error(long, { detail: long, error: new Error(long), list: [long], nested: { deeper: long } });
  const raw = c.raw();
  // No 64-character piece of the secret is in the line (a cut would keep 8185 of 8192).
  assert.ok(!raw.includes(secret.slice(0, 64)), "no prefix of the secret is written");
  assert.ok(!raw.includes("S3crS3crS3crS3cr"), "no part of the secret is written");
  const [a] = c.lines();
  assert.equal(a?.["template"], TOO_LONG);
  const f = a?.["fields"] as Record<string, unknown>;
  assert.equal(f["detail"], TOO_LONG);
  assert.equal((f["error"] as Record<string, unknown>)["message"], TOO_LONG);
  assert.deepEqual(f["list"], [TOO_LONG]);
  assert.deepEqual(f["nested"], { deeper: TOO_LONG });
  // Control: a string of exactly the limit is written whole (the runtime redactor sees all of it).
  const c2 = capture();
  createLogger({ sink: c2.sink, now: fixed }).info("t", { detail: secret, short: "ok" });
  const [b] = c2.lines();
  assert.equal((b?.["fields"] as Record<string, unknown>)["detail"], secret);
  assert.equal((b?.["fields"] as Record<string, unknown>)["short"], "ok");
});

test("non-string templates obey the length limit, binary templates become [binary], and unreadable templates do not throw", () => {
  const c = capture();
  const log = createLogger({ sink: c.sink, now: fixed });
  log.error(new Error("S".repeat(10_000)) as unknown as string);
  log.info(Object.create(null) as unknown as string);
  log.info({ toString() { throw new Error("boom"); } } as unknown as string);
  log.info(Buffer.from("raw-bytes-1") as unknown as string);
  const raw = c.raw();
  assert.ok(!raw.includes("SSSS"));
  assert.ok(!raw.includes("raw-bytes-1"));
  assert.deepEqual(
    c.lines().map((l) => l["template"]),
    [TOO_LONG, "[unreadable]", "[unreadable]", BINARY],
  );
});

test("binary values become [binary] and oversized bigints or keys are bounded", () => {
  const c = capture();
  const log = createLogger({ sink: c.sink, now: fixed });
  log.info("raw", {
    buf: Buffer.from("abc"),
    u8: new Uint8Array([1, 2, 3]),
    ab: new ArrayBuffer(4),
    dv: new DataView(new ArrayBuffer(4)),
    list: [Buffer.from("xyz")],
    big: 10n ** 9000n,
    ["k".repeat(9000)]: 1,
    ok: "yes",
  });
  log.info("non-object-fields", Buffer.from("abc") as unknown as Record<string, unknown>);
  const raw = c.raw();
  assert.ok(!raw.includes('"0":97'));
  assert.ok(!raw.includes("abc"));
  assert.ok(!raw.includes("xyz"));
  const [a, b] = c.lines();
  assert.deepEqual(a?.["fields"], {
    buf: BINARY,
    u8: BINARY,
    ab: BINARY,
    dv: BINARY,
    list: [BINARY],
    big: TOO_LONG,
    ok: "yes",
  });
  assert.deepEqual(b?.["fields"], {});
});

test("fields of createLogger are read for each line, child() takes its fields when it is called", () => {
  const c = capture();
  let n = 0;
  const log = createLogger({
    sink: c.sink,
    now: fixed,
    fields: {
      get line() {
        return ++n;
      },
    },
  });
  log.info("a");
  log.info("b");
  const own = { step: "one" };
  const child = log.child(own);
  own.step = "two";
  child.info("c");
  child.info("d");
  assert.deepEqual(
    c.lines().map((l) => l["fields"]),
    [{ line: 1 }, { line: 2 }, { line: 3, step: "one" }, { line: 3, step: "one" }],
  );
});

test("fields of the logger do not push out the fields of the call, and a chain of children stays bounded", () => {
  const c = capture();
  const many = (prefix: string, count: number) => Object.fromEntries(Array.from({ length: count }, (_, i) => [`${prefix}${i}`, i]));
  let log = createLogger({ sink: c.sink, now: fixed, fields: many("a", 90) });
  log.info("x", many("b", 90));
  log.info("y", ["first"] as unknown as Record<string, unknown>);
  for (let i = 0; i < 10; i++) log = log.child(many(`c${i}_`, 50));
  log.info("z");
  const counts = c.lines().map((l) => Object.keys(l["fields"] as object).length);
  assert.deepEqual(counts, [180, 91, 100]);
});
