import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import http from "node:http";
import type { AddressInfo } from "node:net";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import {
  DropEventError,
  EventPublishError,
  MAX_EVENT_BYTES,
  RetryEventError,
  events,
  type EventFailure,
  type ReceiveOptions,
  type RuumEvent,
} from "../src/events.js";
import { jwksOf, privateKeyFromSeed } from "../src/dev.js";
import { withRuumUser } from "../src/middleware.js";
import { RuumConfigError, UserTokenVerifier } from "../src/verify.js";
import { WorkloadTokenError } from "../src/workload.js";
import { APP_B, ISSUER, LIVE_A, NOW, claims, key, otherKey, token, verifier, without } from "./helpers.js";

function root(): string {
  let dir = dirname(fileURLToPath(import.meta.url));
  while (!existsSync(join(dir, "gallery"))) dir = dirname(dir);
  return dir;
}

const ID = "0194a1c2-3b00-7cc1-9a4b-1f2e3d4c5b80";
const MARKER = "marker-4711";
const NAMED = { id: ID, topic: "orders.created", binding: "shop" };

/** The bytes of a body, as `send` puts them on the wire. */
function bytesOf(body: unknown): string | Buffer {
  return typeof body === "string" || Buffer.isBuffer(body) ? body : JSON.stringify(body);
}

/** The digest that Ruum puts into the token of this body. */
function sha256(body: unknown): string {
  return createHash("sha256").update(bytesOf(body)).digest("hex");
}

/** The claims for a request with `body`. */
function claimsFor(body: unknown, over: Record<string, unknown> = {}): Record<string, unknown> {
  const event = { ...NAMED, subscription: "orders.created", body_sha256: sha256(body) };
  return claims({ sub: `app:${APP_B}`, actor: "event", roles: [], node_roles: {}, event, ...over });
}

/** A good token for a request with `body`. */
function tokenFor(body: unknown, over: Record<string, unknown> = {}): string {
  return token(claimsFor(body, over));
}

/** The claims for a request with the usual body. */
function eventClaims(over: Record<string, unknown> = {}): Record<string, unknown> {
  return claimsFor(eventBody(), over);
}

function eventBody(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    ...NAMED,
    source: `app:${APP_B}`,
    at: "2026-12-22T10:00:00Z",
    actor: `app:${APP_B}`,
    on_behalf_of: null,
    attempt: 1,
    replay: false,
    data: { order: "A-1042", total_cents: 1990 },
    ...over,
  };
}

interface Answer {
  status: number;
  headers: http.IncomingHttpHeaders;
  body: string;
}

interface Receiver {
  handled: RuumEvent[];
  failures: EventFailure[];
  /** Whether the body of the last request was read when its answer began. Node itself reads what is left after the answer. */
  read: () => boolean;
  send: (tok: string | string[] | null, body?: unknown, options?: http.RequestOptions) => Promise<Answer>;
  close: () => void;
}

async function receiver(over: Partial<ReceiveOptions> = {}, before?: (req: http.IncomingMessage) => Promise<void>): Promise<Receiver> {
  const handled: RuumEvent[] = [];
  const failures: EventFailure[] = [];
  let read = false;
  const on = events.receive({
    binding: "shop",
    topic: "orders.created",
    verifier: verifier(),
    handle: (e) => void handled.push(e),
    onFailure: (f) => void failures.push(f),
    ...over,
  });
  const server = http.createServer((req, res) => {
    const writeHead = res.writeHead;
    res.writeHead = ((...a: Parameters<typeof writeHead>) => {
      read = req.readableDidRead;
      return writeHead.apply(res, a);
    }) as typeof writeHead;
    void (before ? before(req) : Promise.resolve()).then(() => on(req, res));
  });
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  const { port } = server.address() as AddressInfo;
  return {
    handled,
    failures,
    read: () => read,
    close: () => void server.close(),
    send: (tok, body = eventBody(), options = {}) =>
      new Promise((resolve, reject) => {
        const req = http.request({ host: "127.0.0.1", port, path: "/hooks/order", method: "POST", agent: false, ...options }, (res) => {
          let text = "";
          res.on("data", (d) => (text += d));
          res.on("end", () => resolve({ status: res.statusCode ?? 0, headers: res.headers, body: text }));
        });
        if (tok !== null) req.setHeader("ruum-user", tok);
        req.on("error", reject);
        req.end(bytesOf(body));
      }),
  };
}

/** `onFailure` runs after the answer, so it can come a moment after the client has it. */
async function failure(r: Receiver): Promise<EventFailure> {
  for (let i = 0; i < 200 && r.failures.length === 0; i++) await new Promise((f) => setTimeout(f, 5));
  const f = r.failures.shift();
  assert.ok(f, "onFailure heard about it");
  return f;
}

// ------------------------------------------------------------------------------------ receive

test("receive: an event of Ruum reaches the handler, and the answer is an empty 204", async () => {
  const r = await receiver();
  try {
    const a = await r.send(token(eventClaims()));
    assert.deepEqual([a.status, a.body], [204, ""]);
    assert.deepEqual(r.handled, [eventBody()]);
    const person = "pairwise:6f2c9a81d4";
    const named = eventBody({ on_behalf_of: person, later: 1 });
    assert.equal((await r.send(tokenFor(named, { on_behalf_of: person }), named)).status, 204);
    assert.equal(r.handled[1]?.on_behalf_of, person);
    assert.ok(!("later" in (r.handled[1] as object)), "a field that the SDK does not know is left out");
    assert.deepEqual(r.failures, []);
  } finally {
    r.close();
  }
});

test("receive: each wrong token is refused before the body is read and before the author's code runs", async () => {
  const r = await receiver();
  const sent = eventBody({ data: { note: MARKER } });
  const EVENT = claimsFor(sent)["event"] as Record<string, unknown>;
  const wrong: [string, string | string[] | null, number, string][] = [
    ["no token", null, 401, "missing"],
    ["no JWT", "x", 401, "malformed"],
    ["two tokens", [token(eventClaims()), token(eventClaims())], 401, "malformed"],
    ["another key", token(eventClaims(), otherKey), 401, "unknown_kid"],
    ["another issuer", token(eventClaims({ iss: "https://other.example" })), 401, "wrong_issuer"],
    ["another app", token(eventClaims({ aud: `app:${APP_B}` })), 401, "wrong_audience"],
    ["another environment", token(eventClaims({ env: "preview" })), 401, "wrong_env"],
    ["an old one", token(eventClaims({ iat: NOW - 60, exp: NOW })), 401, "expired"],
    ["a long life", token(eventClaims({ iat: NOW - 5, exp: NOW + 56 })), 401, "lifetime_too_long"],
    ["an API call", token(claims({ sub: `app:${APP_B}`, actor: "app", api: "orders", scopes: ["orders.read"] })), 403, "not_an_event"],
    ["a job", token(claims({ sub: LIVE_A, actor: "app", roles: [], node_roles: {} })), 403, "not_an_event"],
    ["a visit", token(claims()), 403, "not_an_event"],
    ["a visit without sign-in", token(claims({ sub: "anonymous:v1", actor: "anonymous", roles: [] })), 403, "not_an_event"],
    ["a visit with the claim event", token(claims({ event: EVENT })), 403, "not_an_event"],
    ["no claim event", token(without(eventClaims(), "event")), 401, "bad_claims"],
    ["scopes", token(eventClaims({ scopes: [] })), 401, "bad_claims"],
    ["no digest", token(eventClaims({ event: without(EVENT, "body_sha256") })), 401, "no_body_digest"],
    ["an empty digest", token(eventClaims({ event: { ...EVENT, body_sha256: "" } })), 401, "no_body_digest"],
    ["a digest that is no text", token(eventClaims({ event: { ...EVENT, body_sha256: [sha256(sent)] } })), 401, "no_body_digest"],
    ["a digest in capitals", token(eventClaims({ event: { ...EVENT, body_sha256: sha256(sent).toUpperCase() } })), 401, "no_body_digest"],
    ["no subscription", token(eventClaims({ event: without(EVENT, "subscription") })), 401, "bad_claims"],
    ["a wider subscription", token(eventClaims({ event: { ...EVENT, subscription: "orders.*" } })), 403, "wrong_subscription"],
    ["another topic", token(eventClaims({ event: { ...EVENT, topic: "orders.paid" } })), 403, "wrong_subscription"],
    ["a topic below", token(eventClaims({ event: { ...EVENT, topic: "orders.created.x" } })), 403, "wrong_subscription"],
    ["another binding", token(eventClaims({ event: { ...EVENT, binding: "store" } })), 403, "wrong_subscription"],
  ];
  try {
    for (const [name, tok, status, reason] of wrong) {
      const a = await r.send(tok, sent);
      assert.deepEqual([a.status, a.body], [status, ""], name);
      assert.equal(r.read(), false, `${name}: the body was not read`);
      assert.deepEqual(await failure(r), { status, reason }, name);
    }
    assert.equal((await r.send(null, "", { method: "GET" })).status, 405);
    assert.equal((await failure(r)).reason, "wrong_method");
    assert.deepEqual(r.handled, []);
    // Control: the same receiver takes a good one.
    assert.equal((await r.send(token(eventClaims()))).status, 204);
    assert.equal(r.read(), true);
  } finally {
    r.close();
  }
});

test("receive: the vectors of sdk_vectors, as the file says", async () => {
  const file = JSON.parse(readFileSync(join(root(), "sdk/node/testdata/user-tokens.json"), "utf8")) as {
    seed_phrase: string;
    issuer: string;
    now: number;
    live: { audience: string; env: string };
    vectors: { name: string; claims: Record<string, unknown>; parts: string[]; event: string; body?: string; received?: string }[];
  };
  const k = privateKeyFromSeed(Buffer.from(file.seed_phrase, "utf8").subarray(0, 32));
  const v = new UserTokenVerifier({ issuer: file.issuer, ...file.live, jwks: jwksOf(k), now: () => file.now });
  const shop = await receiver({ verifier: v });
  const ruum = await receiver({ verifier: v, binding: "invoices", topic: "node.created" });
  let accepted = 0;
  let later = 0;
  try {
    for (const { name, claims: c, parts, event, body, received = event } of file.vectors) {
      const e = c["event"] as Record<string, unknown> | undefined;
      const r = e?.["binding"] === "invoices" ? ruum : shop;
      const a = await r.send(parts.join("."), body ?? eventBody());
      if (received === "accept") {
        accepted++;
        assert.equal(a.status, 204, name);
      } else if (event === "accept") {
        later++; // the token is good, and not for this request
        assert.equal(a.status, 403, name);
        assert.equal((await failure(r)).reason, received, name);
        assert.equal(r.read(), received === "body_changed", name);
      } else {
        assert.equal(received, event, name);
        assert.equal(a.status, event === "not_an_event" ? 403 : 401, name);
        assert.equal((await failure(r)).reason, event, name);
        assert.equal(r.read(), false, name);
      }
    }
    assert.deepEqual([accepted, later], [4, 3]);
    assert.equal(shop.handled.length + ruum.handled.length, 4);
  } finally {
    shop.close();
    ruum.close();
  }
});

test("receive: a body that is not the one that Ruum signed is refused before it is parsed", async () => {
  const r = await receiver();
  const good = token(eventClaims());
  const right = JSON.stringify(eventBody());
  const parse = JSON.parse;
  let parsed = 0;
  try {
    const flipped = Buffer.from(right);
    flipped[flipped.length - 3]! ^= 1;
    for (const body of [
      "",
      "{",
      Buffer.from([0x22, 0xff, 0x22]),
      flipped,
      `${right} `,
      right.slice(0, -1),
      eventBody({ data: { note: MARKER } }),
      eventBody({ attempt: 2 }),
      eventBody({ replay: true }),
      eventBody({ actor: LIVE_A }),
      eventBody({ at: "2026-12-22T10:00:01Z" }),
      // The same event in other words: the bytes count, not the meaning.
      JSON.stringify(eventBody(), null, 1),
      right.replace("A-1042", "A\\u002d1042"),
    ]) {
      JSON.parse = (...a) => {
        if (a[0].includes("attempt")) parsed++;
        return parse(...a);
      };
      const a = await r.send(good, body);
      JSON.parse = parse;
      assert.deepEqual([a.status, a.body], [403, ""], String(body));
      const f = await failure(r);
      assert.deepEqual(f, { status: 403, reason: "body_changed", id: ID });
      assert.ok(!JSON.stringify([a, f]).includes(sha256(body)) && !JSON.stringify([a, f]).includes(sha256(right)));
    }
    assert.equal(parsed, 0, "no body was parsed");
    assert.deepEqual(r.handled, []);
    // A token of the same event for another try is not good for this body either.
    assert.equal((await r.send(tokenFor(eventBody({ attempt: 2 })), right)).status, 403);
    assert.equal((await failure(r)).reason, "body_changed");
    // Control: the signed bytes are taken, also in pieces.
    assert.equal((await r.send(good, right)).status, 204);
  } finally {
    JSON.parse = parse;
    r.close();
  }
});

test("receive: the pattern and the topic of one binding do not take each other's events", async () => {
  const wide = await receiver({ topic: "orders.*" });
  const narrow = await receiver();
  const through = (subscription: string) => token(eventClaims({ event: { ...NAMED, subscription, body_sha256: sha256(eventBody()) } }));
  try {
    for (const [r, own, other] of [
      [wide, "orders.*", "orders.created"],
      [narrow, "orders.created", "orders.*"],
    ] as const) {
      assert.equal((await r.send(through(own))).status, 204, own);
      assert.equal((await r.send(through(other))).status, 403, other);
      assert.deepEqual(await failure(r), { status: 403, reason: "wrong_subscription" });
      assert.equal(r.handled.length, 1);
    }
  } finally {
    wide.close();
    narrow.close();
  }
});

test("receive: a signed body that is not the event of the token is refused, and the author's code does not run", async () => {
  const r = await receiver();
  try {
    for (const over of [
      { id: "0194a1c2-3b00-7cc1-9a4b-1f2e3d4c5b81" },
      { topic: "orders.paid" },
      { binding: "store" },
      { source: "ruum" },
      { source: LIVE_A },
      { on_behalf_of: "pairwise:someone" },
      { id: undefined },
    ]) {
      const body = eventBody(over);
      assert.equal((await r.send(tokenFor(body), body)).status, 403, JSON.stringify(over));
      assert.deepEqual(await failure(r), { status: 403, reason: "token_of_another_event", id: ID });
    }
    const named = token(eventClaims({ on_behalf_of: "pairwise:6f2c9a81d4" }));
    assert.equal((await r.send(named, eventBody())).status, 403, "a person in the token only");
    await failure(r);
    for (const bad of [
      "",
      "{",
      "[]",
      "null",
      Buffer.from([0x22, 0xff, 0x22]),
      eventBody({ data: [] }),
      eventBody({ data: undefined }),
      eventBody({ attempt: "1" }),
      eventBody({ at: "yesterday" }),
      eventBody({ replay: 0 }),
      eventBody({ revision: "2" }),
      eventBody({ attempt: 0 }),
      eventBody({ attempt: 1.5 }),
      eventBody({ revision: 0 }),
      eventBody({ at: "2027" }),
      eventBody({ at: "1 Jan 2027" }),
      eventBody({ at: "2026-13-22T10:00:00Z" }),
      eventBody({ actor: "someone" }),
      eventBody({ data: Object.fromEntries(Array.from({ length: 201 }, (_, i) => [`p${i}`, i])) }),
      // A field twice: the last one is right, but another reader may take the first.
      ...["id", "topic", "source", "data"].map((k) => `{"${k}":"other",${JSON.stringify(eventBody()).slice(1)}`),
    ]) {
      assert.equal((await r.send(tokenFor(bad), bad)).status, 400, String(bad));
      assert.equal((await failure(r)).reason, "bad_body");
    }
    assert.deepEqual(r.handled, []);
  } finally {
    r.close();
  }
});

test("receive: a body that Ruum can send is taken: content that is deep, with a double name or 200 properties", async () => {
  const r = await receiver();
  const deep = "[".repeat(126) + "]".repeat(126); // in `data`, the deepest content that Ruum takes (serde_json)
  const many = JSON.stringify(Object.fromEntries(Array.from({ length: 200 }, (_, i) => [`p${i}`, i])));
  try {
    for (const data of [`{"x":${deep}}`, '{"x":1,"x":2}', many]) {
      const body = JSON.stringify(eventBody({ data: 0, at: "2026-12-22T10:00:00.123456789Z", revision: 1 })).replace('"data":0', `"data":${data}`);
      assert.equal((await r.send(tokenFor(body), body)).status, 204, data.slice(0, 20));
      assert.deepEqual(r.handled.pop()?.data, JSON.parse(data));
    }
  } finally {
    r.close();
  }
});

test("receive: the body has a limit, with and without a content length", async () => {
  const r = await receiver();
  const good = token(eventClaims());
  const of = (bytes: number) => eventBody({ data: { x: "x".repeat(bytes) } });
  try {
    const largest = of(MAX_EVENT_BYTES - 10);
    assert.equal((await r.send(tokenFor(largest), largest)).status, 204, "the largest event of Ruum fits");
    const big = of(MAX_EVENT_BYTES + 17 * 1024);
    const length = Buffer.byteLength(JSON.stringify(big));
    assert.equal((await r.send(good, big, { headers: { "content-length": length } })).status, 413);
    assert.equal(r.read(), false, "the length alone is enough");
    assert.equal((await failure(r)).reason, "body_too_large");
    assert.equal((await r.send(good, big, { headers: { "transfer-encoding": "chunked" } })).status, 413);
    assert.equal(r.read(), true);
    assert.equal((await failure(r)).reason, "body_too_large");
    assert.equal(r.handled.length, 1);
  } finally {
    r.close();
  }
});

test("receive: a request that breaks off, and a body that something else has read", async () => {
  const r = await receiver();
  try {
    const cut = new Promise<void>((resolve) => {
      const sent = r.send(token(eventClaims()), eventBody(), { headers: { "content-length": 100_000 }, signal: AbortSignal.timeout(150) });
      sent.then(
        () => assert.fail("no answer is possible"),
        () => resolve(),
      );
    });
    await cut;
    assert.deepEqual(await failure(r), { status: null, reason: "body_broke_off", id: ID });
    assert.deepEqual(r.handled, []);
  } finally {
    r.close();
  }
  const parsed = await receiver({}, async (req) => {
    for await (const _ of req) {
      // as a body parser does
    }
  });
  try {
    assert.equal((await parsed.send(token(eventClaims()))).status, 500);
    assert.equal((await failure(parsed)).reason, "body_already_read");
    assert.deepEqual(parsed.handled, []);
  } finally {
    parsed.close();
  }
});

test("receive: the answers for done, try again and never again; an error shows nothing outside", async () => {
  const boom = Object.assign(new Error(MARKER), { code: "23505" });
  const cases: [string, () => unknown, number, string | undefined, string | null][] = [
    ["done", () => undefined, 204, undefined, null],
    ["done, with a value", () => ({ secret: MARKER }), 204, undefined, null],
    ["an error", () => Promise.reject(boom), 500, undefined, "handler_failed"],
    ["a thrown string", () => { throw MARKER; }, 500, undefined, "handler_failed"],
    ["nothing thrown", () => Promise.reject(undefined), 500, undefined, "handler_failed"],
    ["again", () => { throw new RetryEventError(); }, 503, undefined, "retry_later"],
    ["again in a minute", () => { throw new RetryEventError(59.2); }, 503, "60", "retry_later"],
    ["again in a day", () => { throw new RetryEventError(86_400); }, 503, "3600", "retry_later"],
    ["again with no number", () => { throw new RetryEventError(Number.NaN); }, 503, undefined, "retry_later"],
    ["never again", () => { throw new DropEventError(); }, 204, undefined, "dropped"],
  ];
  for (const [name, handle, status, retryAfter, reason] of cases) {
    const r = await receiver({ handle });
    try {
      const a = await r.send(token(eventClaims()));
      assert.deepEqual([a.status, a.headers["retry-after"], a.body], [status, retryAfter, ""], name);
      assert.ok(!JSON.stringify(a).includes(MARKER), name);
      if (reason) {
        const f = await failure(r);
        assert.deepEqual([f.status, f.reason, f.id], [status, reason, ID], name);
        if (name === "an error") assert.equal(f.error, boom, "the author gets the error itself");
      }
    } finally {
      r.close();
    }
  }
});

test("receive: an onFailure that fails does not stop the app", async () => {
  const r = await receiver({
    onFailure: async () => {
      throw new Error("from the author");
    },
  });
  try {
    assert.equal((await r.send(null)).status, 401);
    assert.equal((await r.send(token(eventClaims()))).status, 204);
  } finally {
    r.close();
  }
});

test("receive: a pattern takes the topics below it, and nothing else", async () => {
  const r = await receiver({ topic: "orders.*" });
  try {
    for (const [topic, status] of [["orders.created", 204], ["orders.a.b", 204], ["orders", 403], ["ordersx.a", 403]] as const) {
      const body = eventBody({ topic });
      const event = { ...NAMED, topic, subscription: "orders.*", body_sha256: sha256(body) };
      assert.equal((await r.send(tokenFor(body, { event }), body)).status, status, topic);
    }
  } finally {
    r.close();
  }
});

test("receive: a key that left the key set stops, without a restart", async () => {
  const dir = mkdtempSync(join(tmpdir(), "ruum-events-"));
  const jwksFile = join(dir, "jwks.json");
  try {
    writeFileSync(jwksFile, JSON.stringify(jwksOf(key)));
    let now = NOW;
    const config = { issuer: ISSUER, audience: LIVE_A, env: "live", jwksFile, now: () => now };
    const r = await receiver({ verifier: new UserTokenVerifier(config) });
    try {
      assert.equal((await r.send(token(eventClaims()))).status, 204);
      writeFileSync(jwksFile, JSON.stringify(jwksOf(otherKey)));
      now += 6; // the file is read again after 5 s
      assert.equal((await r.send(token(eventClaims()))).status, 401);
      assert.equal((await failure(r)).reason, "unknown_kid");
    } finally {
      r.close();
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("receive: a wrong option is an error at the start, and the other helpers refuse the token of an event", async () => {
  const good = { binding: "shop", topic: "orders.created", handle: () => undefined, verifier: verifier() };
  for (const bad of [{ binding: "" }, { binding: undefined }, { topic: "orders*" }, { topic: "*" }, { topic: "Orders" }, { handle: undefined }]) {
    assert.throws(() => events.receive({ ...good, ...bad } as unknown as ReceiveOptions), RuumConfigError, JSON.stringify(bad));
  }
  let ran = false;
  const r = await receiver();
  try {
    for (const allowUnknownActors of [false, true]) {
      const other = verifier({ allowUnknownActors });
      const server = http.createServer(withRuumUser((_req, res) => void (ran = true, res.end()), { verifier: other, allowAnonymous: true }));
      await new Promise<void>((f) => server.listen(0, "127.0.0.1", f));
      try {
        const { port } = server.address() as AddressInfo;
        assert.equal((await r.send(token(eventClaims()), eventBody(), { port })).status, 401, String(allowUnknownActors));
        assert.equal(ran, false);
      } finally {
        server.close();
      }
    }
  } finally {
    r.close();
  }
});

// ------------------------------------------------------------------------------------ publish

interface Sent {
  url: string;
  headers: Headers;
  body: string;
  redirect: string | undefined;
}

/** Runs `f` with `fetch` replaced: each call takes the next answer (an `Error`: no answer). */
async function withAnswers(answers: (Response | Error)[], f: (sent: Sent[]) => Promise<void>): Promise<void> {
  const dir = mkdtempSync(join(tmpdir(), "ruum-events-"));
  const real = globalThis.fetch;
  const saved = process.env["RUUM_TOKEN_FILE"];
  const sent: Sent[] = [];
  try {
    writeFileSync(join(dir, "token"), "workload-token");
    process.env["RUUM_TOKEN_FILE"] = join(dir, "token");
    globalThis.fetch = (async (url: string, init: RequestInit) => {
      sent.push({ url, headers: new Headers(init.headers), body: init.body as string, redirect: init.redirect });
      const a = answers.shift();
      if (!a) throw new Error("one call too many");
      if (a instanceof Error) throw a;
      return a;
    }) as typeof fetch;
    await f(sent);
  } finally {
    globalThis.fetch = real;
    if (saved === undefined) delete process.env["RUUM_TOKEN_FILE"];
    else process.env["RUUM_TOKEN_FILE"] = saved;
    rmSync(dir, { recursive: true, force: true });
  }
}

const accepted = () => Response.json({ event_id: ID, subscribers: 2 }, { status: 202 });
const refusal = (status: number, error: Record<string, unknown> = {}, retryAfter?: string) =>
  Response.json({ error }, { status, headers: retryAfter === undefined ? {} : { "retry-after": retryAfter } });

/** The error of a publish, which must not hold the content, the key or a token. */
async function publishError(p: Promise<unknown>): Promise<EventPublishError> {
  const e = await p.then(
    () => assert.fail("it must fail"),
    (x: unknown) => x,
  );
  assert.ok(e instanceof EventPublishError, String(e));
  for (const secret of [MARKER, "key-1", "workload-token"]) {
    assert.ok(!`${e.message} ${e.stack} ${JSON.stringify(e)} ${String(e.cause)}`.includes(secret), secret);
  }
  return e;
}

test("publish: one call to ruum.internal, with the key and the token of the app", async () => {
  await withAnswers([accepted(), accepted()], async (sent) => {
    assert.deepEqual(await events.publish("orders.created", { order: "A-1" }, { idempotencyKey: "key-1" }), { event_id: ID, subscribers: 2 });
    const [s] = sent;
    assert.equal(s?.url, "http://ruum.internal/v1/events/orders.created");
    assert.equal(s?.body, '{"order":"A-1"}');
    assert.equal(s?.redirect, "manual");
    assert.equal(s?.headers.get("authorization"), "Bearer workload-token");
    assert.equal(s?.headers.get("idempotency-key"), "key-1");
    await events.publish("orders.created", {}, { delegatedToken: "a.b.c" });
    assert.equal(sent[1]?.headers.get("authorization"), "Bearer a.b.c");
    assert.equal(sent[1]?.headers.get("idempotency-key"), null);
  });
});

test("publish: 409, 429 and 501 are never sent again, and say that nothing was stored", async () => {
  for (const [answer, code, hint, retry] of [
    [refusal(409, { code: "idempotency_key_reused", message: MARKER }), "idempotency_key_reused", null, null],
    [refusal(409, { code: "conflict", hint: "too_many_subscriptions" }), "conflict", "too_many_subscriptions", null],
    [refusal(429, { code: "rate_limited", hint: "event_storage_full" }, "60"), "rate_limited", "event_storage_full", 60],
    [refusal(501, { code: "not_implemented", hint: "event_delivery_not_ready" }), "not_implemented", "event_delivery_not_ready", null],
    [refusal(403, { code: `Denied ${MARKER}`, hint: 7 }), null, null, null],
  ] as const) {
    await withAnswers([answer], async (sent) => {
      const e = await publishError(events.publish("orders.created", { note: MARKER }, { idempotencyKey: "key-1" }));
      assert.deepEqual([e.status, e.code, e.hint, e.stored, e.retryAfterSeconds], [answer.status, code, hint, "no", retry]);
      assert.equal(sent.length, 1);
    });
  }
});

test("publish: without a key it never sends twice; with one it does, after a 503 or no answer", async () => {
  for (const [answer, status, stored] of [
    [refusal(503, { code: "unavailable" }), 503, "unknown"],
    [refusal(503, { code: "unavailable", hint: "event_not_stored" }, "1"), 503, "no"],
    [new Error(MARKER), null, "unknown"],
    [new Response("cut", { status: 202 }), 202, "unknown"],
    [new Response(null, { status: 302, headers: { location: "http://evil.example/" } }), 302, "unknown"],
  ] as const) {
    await withAnswers([answer instanceof Response ? answer.clone() : answer], async (sent) => {
      const e = await publishError(events.publish("orders.created", { note: MARKER }));
      assert.deepEqual([e.status, e.stored], [status, stored]);
      assert.equal(sent.length, 1, "no key: one call");
    });
    await withAnswers([answer, accepted()], async (sent) => {
      await events.publish("orders.created", { note: MARKER }, { idempotencyKey: "key-1" });
      assert.equal(sent.length, 2);
      assert.deepEqual([sent[1]?.body, sent[1]?.headers.get("idempotency-key")], [sent[0]?.body, "key-1"]);
    });
  }
  // At most three times, and not after a long wait.
  const down = () => refusal(503, {}, "0");
  await withAnswers([down(), down(), down(), accepted()], async (sent) => {
    await publishError(events.publish("orders.created", {}, { idempotencyKey: "key-1" }));
    assert.equal(sent.length, 3);
  });
  await withAnswers([refusal(503, {}, "6"), accepted()], async (sent) => {
    assert.equal((await publishError(events.publish("orders.created", {}, { idempotencyKey: "key-1" }))).retryAfterSeconds, 6);
    assert.equal(sent.length, 1);
  });
});

test("publish: when one try may have stored the event, a later refusal does not say that it did not", async () => {
  const limited = () => refusal(429, { code: "rate_limited" }, "60");
  const off = () => refusal(501, { code: "not_implemented" });
  const full = () => refusal(503, { hint: "event_not_stored" }, "0");
  const down = () => refusal(503, {}, "0");
  for (const [answers, status, code, retry, stored] of [
    [[new Error(MARKER), limited()], 429, "rate_limited", 60, "unknown"],
    [[down(), off()], 501, "not_implemented", null, "unknown"],
    [[down(), refusal(401)], 401, null, null, "unknown"],
    [[down(), full(), limited()], 429, "rate_limited", 60, "unknown"],
    [[down(), full(), full()], 503, null, 0, "unknown"],
    // Control: each try surely stored nothing.
    [[full(), limited()], 429, "rate_limited", 60, "no"],
    [[full(), full(), full()], 503, null, 0, "no"],
    [[limited()], 429, "rate_limited", 60, "no"],
  ] as [(Response | Error)[], number, string | null, number | null, string][]) {
    const calls = answers.length;
    await withAnswers(answers, async (sent) => {
      const e = await publishError(events.publish("orders.created", { note: MARKER }, { idempotencyKey: "key-1" }));
      assert.deepEqual([e.status, e.code, e.retryAfterSeconds, e.stored], [status, code, retry, stored]);
      assert.equal(sent.length, calls);
    });
  }
  // The token of the app is gone at the second try: the first one still counts.
  await withAnswers([down()], async (sent) => {
    const failed = publishError(events.publish("orders.created", {}, { idempotencyKey: "key-1" }));
    rmSync(process.env["RUUM_TOKEN_FILE"] as string);
    const e = await failed;
    assert.deepEqual([e.status, e.stored, sent.length], [503, "unknown", 1]);
  });
});

test("publish: a wrong argument is refused before anything is sent, without its value", async () => {
  const circular: Record<string, unknown> = {};
  circular[MARKER] = circular;
  await withAnswers([], async (sent) => {
    for (const [topic, data, options] of [
      ["../self", {}, {}],
      [`Orders ${MARKER}`, {}, {}],
      ["orders.created", [], {}],
      ["orders.created", null, {}],
      ["orders.created", undefined, {}],
      ["orders.created", circular, {}],
      ["orders.created", { x: 1n }, {}],
      ["orders.created", { x: "ä".repeat(MAX_EVENT_BYTES / 2) }, {}],
      ["orders.created", {}, { idempotencyKey: "" }],
      ["orders.created", {}, { idempotencyKey: `${MARKER}\n` }],
      ["orders.created", {}, { idempotencyKey: "k".repeat(129) }],
      ["orders.created", {}, { delegatedToken: `${MARKER}\r\nx: y` }],
    ] as unknown as [string, Record<string, unknown>, object][]) {
      await assert.rejects(events.publish(topic, data, options), (e: Error) => {
        assert.ok(e instanceof TypeError || e instanceof RangeError);
        return !e.message.includes(MARKER);
      });
    }
    assert.equal(sent.length, 0);
  });
});

// ------------------------------------------------------------------------------------ the example in the gallery

/**
 * A stand-in for `pg.Pool` with what the example needs: a unique key, and transactions of which a second one
 * with the same key waits. The same code ran against a real Postgres by hand (docs of card R-6f1).
 */
function fakePool() {
  const ids = new Set<string>();
  const orders = new Map<string, number>();
  let free = Promise.resolve();
  let failOnOrder = false;
  return {
    orders,
    ids,
    failOnce: () => void (failOnOrder = true),
    async connect() {
      const before = free;
      let unlock = (): void => undefined;
      free = new Promise((r) => (unlock = r));
      await before;
      let undo: (() => void)[] = [];
      return {
        async query(sql: string, values: unknown[] = []) {
          if (sql.startsWith("insert into received_events")) {
            assert.match(sql, /on conflict \(event_id\) do nothing/);
            const id = values[0] as string;
            if (ids.has(id)) return { rowCount: 0 };
            ids.add(id);
            undo.push(() => ids.delete(id));
          } else if (sql.startsWith("insert into orders")) {
            if (failOnOrder) {
              failOnOrder = false;
              throw new Error("the database went away");
            }
            orders.set(values[0] as string, values[1] as number);
          } else if (sql === "commit") {
            undo = [];
          } else {
            assert.equal(sql, "begin");
          }
          return { rowCount: 1 };
        },
        release() {
          for (const u of undo) u();
          unlock();
        },
      };
    },
  };
}

interface Example {
  saveOrder: (pool: unknown, event: RuumEvent) => Promise<boolean>;
  isOrder: (data: unknown) => boolean;
  publishWaiting: (pool: unknown, publish: unknown) => Promise<void>;
}
const example = async (file: string) => (await import(pathToFileURL(join(root(), "gallery/reference/events", file)).href)) as Example;

test("the example: a repeat does the work once, also at the same time and after a failure", async () => {
  const { saveOrder, isOrder } = await example("receiver/orders.js");
  const pool = fakePool();
  const r = await receiver({
    handle: async (e) => {
      if (!isOrder(e.data)) throw new DropEventError();
      await saveOrder(pool, e);
    },
  });
  const send = (body: unknown) => r.send(tokenFor(body), body);
  const deliver = (attempt: number) => send(eventBody({ attempt }));
  try {
    pool.failOnce();
    assert.equal((await deliver(1)).status, 500);
    assert.deepEqual([pool.ids.size, pool.orders.size], [0, 0], "a failure keeps neither the ID nor the work");
    assert.deepEqual((await Promise.all([deliver(2), deliver(2), deliver(3)])).map((a) => a.status), [204, 204, 204]);
    assert.deepEqual([...pool.orders], [["A-1042", 1990]]);
    assert.equal(pool.ids.size, 1);
    assert.equal((await send(eventBody({ data: { order: 7 } }))).status, 204, "dropped");
  } finally {
    r.close();
  }
});

test("the example: the outbox publishes with the ID of the row, and keeps what may still work", async () => {
  const { publishWaiting } = await example("publisher/outbox.js");
  const fail = (status: number | null) =>
    new EventPublishError({ status, code: status === 409 ? "idempotency_key_reused" : null, hint: null, stored: "no", retryAfterSeconds: null });
  const tokenGone = new WorkloadTokenError("the workload token file cannot be read (ENOENT)");
  for (const [errors, left, refused, calls] of [
    [{}, [], {}, 3],
    [{ b: fail(409) }, ["b"], { b: "idempotency_key_reused" }, 3],
    [{ b: fail(404) }, ["b"], { b: "404" }, 3],
    [{ b: new RangeError("x"), c: new TypeError("x") }, ["b", "c"], { b: "RangeError", c: "TypeError" }, 3],
    [{ b: fail(501) }, ["b", "c"], {}, 2],
    [{ b: fail(401) }, ["b", "c"], {}, 2],
    [{ b: fail(429) }, ["b", "c"], {}, 2],
    [{ b: fail(503) }, ["b", "c"], {}, 2],
    [{ b: tokenGone }, ["b", "c"], {}, 2],
    [{ b: fail(null) }, ["b", "c"], {}, 2],
  ] as [Record<string, Error>, string[], Record<string, string>, number][]) {
    const rows = new Set(["a", "b", "c"]);
    const marked: Record<string, string> = {};
    const keys: string[] = [];
    const pool = {
      async query(sql: string, v: string[] = []) {
        if (sql.startsWith("select")) return { rows: [...rows].map((id) => ({ id, topic: "orders.created", data: {} })) };
        if (sql.startsWith("delete")) rows.delete(v[0] as string);
        else marked[v[0] as string] = v[1] as string;
        return {};
      },
    };
    await publishWaiting(pool, async (_t: string, _d: unknown, o: { idempotencyKey: string }) => {
      keys.push(o.idempotencyKey);
      if (errors[o.idempotencyKey]) throw errors[o.idempotencyKey];
    });
    assert.deepEqual([[...rows], marked, keys.length], [left, refused, calls]);
  }
});

test("the example: a row that the SDK refuses before it sends does not stop the rows behind it", async () => {
  const { publishWaiting } = await example("publisher/outbox.js");
  const waiting = [
    { id: "a", topic: "orders.created", data: { x: "x".repeat(300_000) } },
    { id: "b", topic: "Orders!", data: {} },
    { id: "c", topic: "orders.created", data: { order: "A-1" } },
  ];
  const writes: unknown[][] = [];
  const pool = {
    async query(sql: string, values: unknown[] = []) {
      if (sql.startsWith("select")) return { rows: waiting };
      writes.push([sql.split(" ")[0], ...values]);
      return {};
    },
  };
  await withAnswers([accepted()], async (sent) => {
    await publishWaiting(pool, events.publish);
    assert.deepEqual(sent.map((s) => s.headers.get("idempotency-key")), ["c"]);
  });
  assert.deepEqual(writes, [["update", "a", "RangeError"], ["update", "b", "TypeError"], ["delete", "c"]]);
});
