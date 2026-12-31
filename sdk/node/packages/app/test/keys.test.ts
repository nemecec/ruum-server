import { test } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import type { AddressInfo } from "node:net";
import { mkdtempSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { generateKeyPairSync } from "node:crypto";
import {
  DEFAULT_MAX_AGE_MS,
  DEFAULT_MIN_REFRESH_MS,
  DEFAULT_STALE_GRACE_MS,
  FILE_REFRESH_MS,
  KeySet,
  keysFromJwks,
  MAX_KEYS,
} from "../src/keys.js";
import { httpsGet } from "../src/proxy.js";
import { devJwksOf, jwksOf, publicJwk } from "../src/dev.js";
import { claims, key, otherKey, token, verifier, ISSUER, LIVE_A, NOW } from "./helpers.js";
import { RuumConfigError, RuumTokenError, UserTokenVerifier } from "../src/verify.js";

test("a flood of unknown kids refreshes the key set at most once per interval", async () => {
  let fetches = 0;
  let clock = 1_000_000;
  const ks = new KeySet({
    url: "https://ruum.example/.well-known/app-jwks.json",
    minRefreshMs: 30_000,
    nowMs: () => clock,
    fetchText: async () => {
      fetches++;
      return JSON.stringify(jwksOf(key));
    },
  });
  const kid = publicJwk(key)["kid"] as string;
  assert.ok(await ks.get(kid));
  assert.equal(fetches, 1);
  await Promise.all(Array.from({ length: 200 }, (_, i) => ks.get(`made-up-${i}`)));
  assert.equal(fetches, 1, "no refresh inside the interval");
  clock += 30_001;
  await Promise.all(Array.from({ length: 200 }, (_, i) => ks.get(`made-up-again-${i}`)));
  assert.equal(fetches, 2, "one refresh after the interval, shared by concurrent lookups");
  // A known kid does not fetch again before maxAgeMs.
  clock += 60_000;
  assert.ok(await ks.get(kid));
  assert.equal(fetches, 2);
});

test("a URL key set refreshes after maxAgeMs so a removed key stops being trusted", async () => {
  let fetches = 0;
  let clock = 1_000_000;
  const oldKid = publicJwk(key)["kid"] as string;
  const newKid = publicJwk(otherKey)["kid"] as string;
  let current = { keys: [...jwksOf(key).keys, ...jwksOf(otherKey).keys] };
  const ks = new KeySet({
    url: "https://ruum.example/.well-known/app-jwks.json",
    nowMs: () => clock,
    fetchText: async () => {
      fetches++;
      return JSON.stringify(current);
    },
  });
  assert.ok(await ks.get(oldKid));
  assert.ok(await ks.get(newKid));
  assert.equal(fetches, 1);

  // The old key leaves the published set; it stays cached until maxAgeMs elapses.
  current = jwksOf(otherKey);
  clock += DEFAULT_MAX_AGE_MS - 1;
  assert.ok(await ks.get(oldKid));
  assert.equal(fetches, 1);

  // Once maxAgeMs elapses, even a known kid refreshes and the removed key stops verifying.
  clock += 1;
  assert.equal(await ks.get(oldKid), undefined);
  assert.equal(fetches, 2);
  assert.ok(await ks.get(newKid));
  assert.equal(fetches, 2);
});

test("a short network failure keeps the last good URL key set during staleGraceMs, then fails closed and recovers", async () => {
  let fetches = 0;
  let clock = 1_000_000;
  let fail = false;
  const kid = publicJwk(key)["kid"] as string;
  const ks = new KeySet({
    url: "https://ruum.example/.well-known/app-jwks.json",
    nowMs: () => clock,
    fetchText: async () => {
      fetches++;
      if (fail) throw new Error("network down");
      return JSON.stringify(jwksOf(key));
    },
  });
  assert.ok(await ks.get(kid));
  assert.equal(fetches, 1);

  // Network fails when maxAgeMs elapses: the last good key stays usable during staleGraceMs.
  fail = true;
  clock += DEFAULT_MAX_AGE_MS;
  assert.ok(await ks.get(kid), "short failure keeps the last good set");
  assert.equal(fetches, 2);

  // Retries stay rate-limited by minRefreshMs.
  clock += 10_000;
  assert.ok(await ks.get(kid));
  assert.equal(fetches, 2);

  // Just before the end of staleGraceMs, the key is still usable.
  clock = 1_000_000 + DEFAULT_MAX_AGE_MS + DEFAULT_STALE_GRACE_MS - 1;
  assert.ok(await ks.get(kid));
  assert.equal(fetches, 3);

  // Past maxAgeMs + staleGraceMs, the key set fails closed.
  clock = 1_000_000 + DEFAULT_MAX_AGE_MS + DEFAULT_STALE_GRACE_MS;
  assert.equal(await ks.get(kid), undefined);
  assert.equal(ks.size, 0);

  // When the network returns after minRefreshMs, the key set recovers.
  fail = false;
  clock += DEFAULT_MIN_REFRESH_MS;
  assert.ok(await ks.get(kid));
  assert.equal(ks.size, 1);
});

test("a non-JWKS response keeps the cached URL key set during grace, while an empty JWKS clears it", async () => {
  let clock = 1_000_000;
  let body = JSON.stringify(jwksOf(key));
  const kid = publicJwk(key)["kid"] as string;
  const ks = new KeySet({
    url: "https://ruum.example/.well-known/app-jwks.json",
    nowMs: () => clock,
    fetchText: async () => body,
  });
  assert.ok(await ks.get(kid));

  // A 200 body that is not a JWKS is treated as a failed refresh.
  body = '{"error":"unavailable"}';
  clock += DEFAULT_MAX_AGE_MS;
  assert.ok(await ks.get(kid));

  // A valid JWKS with no keys replaces the set and fails closed immediately.
  body = '{"keys":[]}';
  clock += DEFAULT_MIN_REFRESH_MS;
  assert.equal(await ks.get(kid), undefined);
});

test("a maxAgeMs shorter than minRefreshMs refreshes in time and never drops good keys", async () => {
  for (const maxAgeMs of [0, 1_000]) {
    let fetches = 0;
    let clock = 1_000_000;
    let fail = false;
    const kid = publicJwk(key)["kid"] as string;
    const ks = new KeySet({
      url: "https://ruum.example/.well-known/app-jwks.json",
      maxAgeMs,
      staleGraceMs: 0,
      nowMs: () => clock,
      fetchText: async () => {
        fetches++;
        if (fail) throw new Error("network down");
        return JSON.stringify(jwksOf(key));
      },
    });
    assert.ok(await ks.get(kid));
    clock += 1_000;
    assert.ok(await ks.get(kid), `maxAgeMs ${maxAgeMs}`);
    assert.equal(fetches, 2);
    // Without grace a failed refresh refuses at once, and the retries keep the rate limit.
    fail = true;
    clock += 1_000;
    assert.equal(await ks.get(kid), undefined);
    assert.equal(await ks.get(kid), undefined);
    assert.equal(fetches, 3);
  }
});

test("a clock that is set back does not keep a removed key", async () => {
  let clock = 10_000_000;
  let current = jwksOf(key);
  const kid = publicJwk(key)["kid"] as string;
  const ks = new KeySet({
    url: "https://ruum.example/.well-known/app-jwks.json",
    nowMs: () => clock,
    fetchText: async () => JSON.stringify(current),
  });
  assert.ok(await ks.get(kid));
  current = jwksOf(otherKey);
  clock -= 5_000_000;
  assert.equal(await ks.get(kid), undefined);
});

test("KeySet and UserTokenVerifier refuse invalid timing options", () => {
  for (const bad of [-1, Number.NaN, Number.POSITIVE_INFINITY]) {
    assert.throws(() => new KeySet({ url: "https://ruum.example/jwks.json", minRefreshMs: bad }));
    assert.throws(() => new KeySet({ url: "https://ruum.example/jwks.json", maxAgeMs: bad }));
    assert.throws(() => new KeySet({ url: "https://ruum.example/jwks.json", staleGraceMs: bad }));
    assert.throws(
      () => new UserTokenVerifier({ issuer: ISSUER, audience: LIVE_A, env: "live", maxAgeMs: bad }),
      RuumConfigError,
    );
  }
});

test("a rotated key in RUUM_APP_JWKS_FILE is picked up on an unknown kid", async () => {
  const dir = mkdtempSync(join(tmpdir(), "ruum-o5-jwks-"));
  try {
    const file = join(dir, "jwks.json");
    writeFileSync(file, JSON.stringify(jwksOf(key)));
    const v = new UserTokenVerifier({ issuer: ISSUER, audience: LIVE_A, env: "live", jwksFile: file, minRefreshMs: 0, now: () => NOW });
    assert.ok(await v.verify(token(claims())));
    await assert.rejects(v.verify(token(claims(), otherKey)), (e) => (e as RuumTokenError).reason === "unknown_kid");
    writeFileSync(file, JSON.stringify({ keys: [...jwksOf(key).keys, ...jwksOf(otherKey).keys] }));
    assert.ok(await v.verify(token(claims(), otherKey)));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the key set file is read again after its interval: a new key works and a removed key stops, without a restart", async () => {
  const dir = mkdtempSync(join(tmpdir(), "ruum-appkeys-"));
  try {
    const file = join(dir, "app-jwks.json");
    const both = { keys: [...jwksOf(otherKey).keys, ...jwksOf(key).keys] };
    const [oldKid, newKid] = [publicJwk(key)["kid"] as string, publicJwk(otherKey)["kid"] as string];
    let clock = 1_000_000;
    writeFileSync(file, JSON.stringify(jwksOf(key)));
    const ks = new KeySet({ file, nowMs: () => clock });
    writeFileSync(file, JSON.stringify(both));
    assert.equal(await ks.get(newKid), undefined, "not read again inside the interval");
    clock += FILE_REFRESH_MS;
    assert.ok(await ks.get(newKid));
    assert.ok(await ks.get(oldKid));
    // The old key leaves the set: refused after the interval, without any unknown kid.
    writeFileSync(file, JSON.stringify(jwksOf(otherKey)));
    clock += FILE_REFRESH_MS;
    assert.equal(await ks.get(oldKid), undefined);
    // A file that is broken, empty or gone keeps the last good set.
    for (const bad of ["", "{", '{"keys":[]}', null]) {
      if (bad === null) rmSync(file);
      else writeFileSync(file, bad);
      clock += FILE_REFRESH_MS;
      assert.ok(await ks.get(newKid), `kept after ${bad}`);
    }
    // The runtime fills a shorter set with spaces up to the old length.
    writeFileSync(file, JSON.stringify(jwksOf(key)).padEnd(4096));
    clock += FILE_REFRESH_MS;
    assert.ok(await ks.get(oldKid));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a dev-marked key that appears in RUUM_APP_JWKS_FILE later is dropped for a real issuer", async () => {
  const dir = mkdtempSync(join(tmpdir(), "ruum-o5-jwks-"));
  try {
    const file = join(dir, "jwks.json");
    writeFileSync(file, JSON.stringify(jwksOf(key)));
    const v = new UserTokenVerifier({ issuer: ISSUER, audience: LIVE_A, env: "live", jwksFile: file, minRefreshMs: 0, now: () => NOW });
    writeFileSync(file, JSON.stringify({ keys: [...jwksOf(key).keys, ...devJwksOf(otherKey).keys] }));
    await assert.rejects(v.verify(token(claims(), otherKey)), (e) => (e as RuumTokenError).reason === "unknown_kid");
    assert.ok(await v.verify(token(claims())), "control: the real key still verifies");
    // keysFromJwks keeps a marked key only when asked to (a dev issuer).
    assert.equal(keysFromJwks(devJwksOf(otherKey)).size, 0);
    assert.equal(keysFromJwks(devJwksOf(otherKey), true).size, 1);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("only usable public Ed25519 keys are kept, at most MAX_KEYS", () => {
  const good = publicJwk(key);
  const keys: Record<string, unknown>[] = [
    { ...good, kid: "rsa", kty: "RSA" },
    { ...good, kid: "x25519", crv: "X25519" },
    { ...good, kid: "es", alg: "ES256" },
    { ...good, kid: "enc", use: "enc" },
    { ...good, kid: "" },
    { ...good, kid: "priv", d: "AAAA" },
    { ...good, kid: "badx", x: "short" },
    good,
  ];
  const m = keysFromJwks({ keys });
  assert.deepEqual([...m.keys()], [good["kid"]]);
  const many = Array.from({ length: 40 }, (_, i) => ({ ...publicJwk(generateKeyPairSync("ed25519").privateKey), kid: `k${i}` }));
  assert.equal(keysFromJwks({ keys: many }).size, MAX_KEYS);
  assert.equal(keysFromJwks(null).size, 0);
  assert.equal(keysFromJwks({ keys: "x" }).size, 0);
});

test("a key set fetch that fails keeps the verifier refusing, never accepting", async () => {
  const v = verifier({
    jwks: undefined,
    fetchText: async () => {
      throw new Error("down");
    },
  });
  await assert.rejects(v.verify(token(claims())), (e) => (e as RuumTokenError).reason === "unknown_kid");
});

test("the key set GET goes through HTTPS_PROXY with CONNECT and sends Proxy-Authorization when credentials are present", async () => {
  const seen: { req: string; auth: string | undefined }[] = [];
  const proxy = http.createServer((_req, res) => {
    res.statusCode = 405;
    res.end();
  });
  proxy.on("connect", (req, socket) => {
    seen.push({ req: `${req.method} ${req.url}`, auth: req.headers["proxy-authorization"] });
    socket.end("HTTP/1.1 403 Forbidden\r\nX-Ruum-Egress-Deny: test\r\n\r\n");
  });
  await new Promise<void>((r) => proxy.listen(0, "127.0.0.1", r));
  const port = (proxy.address() as AddressInfo).port;
  try {
    await assert.rejects(
      httpsGet("https://jwks.ruum.example/.well-known/app-jwks.json", { maxBytes: 1000, timeoutMs: 3000, proxy: `http://127.0.0.1:${port}` }),
      /refused the tunnel \(status 403\)/,
    );
    await assert.rejects(
      httpsGet("https://jwks.ruum.example/.well-known/app-jwks.json", {
        maxBytes: 1000,
        timeoutMs: 3000,
        proxy: `http://ruum:cred%201@127.0.0.1:${port}`,
      }),
      /refused the tunnel \(status 403\)/,
    );
    assert.deepEqual(seen, [
      { req: "CONNECT jwks.ruum.example:443", auth: undefined },
      {
        req: "CONNECT jwks.ruum.example:443",
        auth: `Basic ${Buffer.from("ruum:cred 1", "utf8").toString("base64")}`,
      },
    ]);
    await assert.rejects(
      httpsGet("https://jwks.ruum.example/x", { maxBytes: 1000, timeoutMs: 3000, proxy: `http://ruum:%ZZ@127.0.0.1:${port}` }),
      (e: unknown) => e instanceof Error && /invalid credentials/.test(e.message) && !e.message.includes("%ZZ"),
    );
    await assert.rejects(httpsGet("http://jwks.ruum.example/x", { maxBytes: 1, timeoutMs: 100 }), /only https/);
    await assert.rejects(httpsGet("https://u:p@jwks.ruum.example/x", { maxBytes: 1, timeoutMs: 100 }), /credentials/);
    await assert.rejects(httpsGet("https://jwks.ruum.example/x", { maxBytes: 1, timeoutMs: 100, proxy: "socks5://127.0.0.1:1" }), /http:\/\//);
  } finally {
    proxy.close();
  }
});
