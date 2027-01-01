// Writes testdata/user-tokens.json: user tokens in the gateway's format, signed with a fixed test
// key made from a phrase (Ed25519 signatures are deterministic, so the file is reproducible).
// crates/ruum-gateway/tests/sdk_vectors.rs signs the same claims with the gateway's own
// UserTokenSigner and compares; the SDK's tests verify the same file. Run: npm run vectors.
import { createHash } from "node:crypto";
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { privateKeyFromSeed, publicJwk, signToken } from "../packages/app/dist/src/dev.js";

const SEED_PHRASE = "ruum sdk test vectors, not a key";
const ISSUER = "https://ruum.example";
const APP = "0190b6c4-a00d-7cc1-9a4b-1f2e3d4c5b7d";
const OTHER_APP = "0190b6c4-a00d-7cc1-9a4b-00000000000b";
const DEPLOYMENT = "0190b6c4-a00d-7cc1-9a4b-0000000000d1";
const NOW = 1762380000;

const key = privateKeyFromSeed(Buffer.from(SEED_PHRASE, "utf8").subarray(0, 32));
const kid = publicJwk(key).kid;
const live = `app:${APP}`;
const preview = `app:${APP}/preview/${DEPLOYMENT}`;

// The claims in the order of the gateway's UserClaims struct.
function claims(over = {}) {
  const c = {
    iss: ISSUER,
    aud: live,
    typ: "app_user",
    env: "live",
    sub: "pairwise:6f2c9a81d4",
    tenant: "acme",
    roles: ["member", "approver"],
    node_roles: { db: "edit" },
    actor: "user",
    iat: NOW - 10,
    exp: NOW + 50,
    jti: "vector-1",
  };
  return { ...c, ...over };
}

// The claims of a delivered event, as the core signs them (crates/ruum-core/src/apps/events/delivery.rs;
// card R-6c). The gateway never signs one: its claim struct has no `event`. `body` is the body of the request.
// The digest in the token is the one of `of.signed`, or of `body` when there is none (card EVTBIND).
const PUBLISHER = `app:${OTHER_APP}`;
const EVENT = { id: "0194a1c2-3b00-7cc1-9a4b-1f2e3d4c5b80", topic: "orders.created", binding: "shop", subscription: "orders.created" };
const sha256 = (text) => createHash("sha256").update(text, "utf8").digest("hex");
function bodyOf(c, data = '{"order":"A-1042","total_cents":1990}') {
  const { id, topic, binding } = c.event ?? EVENT;
  const ruum = c.sub === "platform:ruum";
  const source = ruum ? "ruum" : c.sub;
  const head = {
    id,
    topic,
    binding,
    source,
    at: "2026-12-22T10:00:00Z",
    actor: ruum ? "pairwise:6f2c9a81d4" : PUBLISHER,
    on_behalf_of: c.on_behalf_of ?? null,
    attempt: 1,
    replay: false,
    ...(ruum ? { revision: 1 } : {}),
  };
  return `${JSON.stringify(head).slice(0, -1)},"data":${data}}`;
}
// `expected` is what `verifyEvent` says; `of.received` what `events.receive` says when that is not the same.
function event(name, expected, over = {}, of = {}) {
  const c = { ...claims({ sub: PUBLISHER, roles: [], node_roles: {}, actor: "event", event: EVENT, jti: `v-${name.replaceAll(" ", "-")}` }), ...over };
  const signed = bodyOf(c, of.data);
  if (c.event) c.event = { ...c.event, body_sha256: sha256(signed), ...of.claim };
  return {
    name,
    claims: c,
    gateway_signs: false,
    body: of.change ? of.change(signed) : signed,
    received: of.received ?? expected,
    // `verify`, for the other requests of an app, refuses each of them.
    live: ["accept", "bad_claims", "no_body_digest"].includes(expected) ? "unknown_actor" : expected,
    preview: over.iss ? "wrong_issuer" : over.env === "preview" && over.aud ? "unknown_actor" : "wrong_audience",
    event: expected,
  };
}

const vectors = [
  { name: "live", claims: claims({ jti: "v-live" }), live: "accept", preview: "wrong_audience" },
  { name: "preview", claims: claims({ aud: preview, env: "preview", jti: "v-preview" }), live: "wrong_audience", preview: "accept" },
  { name: "another app", claims: claims({ aud: `app:${OTHER_APP}`, jti: "v-other" }), live: "wrong_audience", preview: "wrong_audience" },
  { name: "live audience, preview env", claims: claims({ env: "preview", jti: "v-env" }), live: "wrong_env", preview: "wrong_audience" },
  { name: "expired", claims: claims({ iat: NOW - 120, exp: NOW - 60, jti: "v-expired" }), live: "expired", preview: "wrong_audience" },
  { name: "exp - iat = 61", claims: claims({ iat: NOW - 10, exp: NOW + 51, jti: "v-61" }), live: "lifetime_too_long", preview: "wrong_audience" },
  { name: "exp - iat = 60", claims: claims({ iat: NOW - 10, exp: NOW + 50, jti: "v-60" }), live: "accept", preview: "wrong_audience" },
  {
    name: "unknown actor and sub prefix, with on_behalf_of",
    claims: (() => {
      const c = claims({ sub: "remote:z9", actor: "robot", jti: "v-actor" });
      // on_behalf_of sits between actor and iat in the gateway's struct.
      const { iat, exp, jti, ...head } = c;
      return { ...head, on_behalf_of: "pairwise:aa11", iat, exp, jti };
    })(),
    live: "unknown_actor",
    preview: "wrong_audience",
  },
  {
    name: "extra claim",
    claims: { ...claims({ jti: "v-extra" }), x_later_step: { level: 2 } },
    gateway_signs: false,
    live: "accept",
    preview: "wrong_audience",
  },
  {
    name: "anonymous",
    claims: claims({ sub: "anonymous:visit1", actor: "anonymous", roles: [], node_roles: {}, jti: "v-anon" }),
    live: "accept",
    preview: "wrong_audience",
    anonymous: true,
  },
  {
    name: "anonymous actor",
    claims: claims({ actor: "anonymous", roles: [], node_roles: {}, jti: "v-anon-actor" }),
    live: "accept",
    preview: "wrong_audience",
    anonymous: true,
  },
  {
    name: "anonymous sub",
    claims: claims({ sub: "anonymous:visit2", actor: "user", roles: [], node_roles: {}, jti: "v-anon-sub" }),
    live: "accept",
    preview: "wrong_audience",
    anonymous: true,
  },
  event("event", "accept"),
  event("event for a person", "accept", { on_behalf_of: "pairwise:6f2c9a81d4" }),
  event("event of Ruum itself", "accept", { sub: "platform:ruum", event: { ...EVENT, topic: "node.created", binding: "invoices", subscription: "node.created" } }, { data: '{"node_id":"0190b6c4-8a00-7cc1-9a4b-1f2e3d4c5b70","kind":"file","name":"invoice-17.pdf"}' }),
  event("event with text that is not ASCII", "accept", {}, { data: '{ "name": "J\u00fcri \\u00f5 \\/ \u{1f4e6}", "n": 1.0 }' }),
  event("event with one byte changed", "accept", {}, { change: (b) => b.replace("1990", "1991"), received: "body_changed" }),
  event("event with one byte more", "accept", {}, { change: (b) => `${b}\n`, received: "body_changed" }),
  event("event of another subscription", "accept", { event: { ...EVENT, subscription: "orders.*" } }, { received: "wrong_subscription" }),
  event("event without a digest", "no_body_digest", {}, { claim: { body_sha256: undefined } }),
  event("event with a digest that is too short", "no_body_digest", {}, { claim: { body_sha256: sha256("x").slice(2) } }),
  event("event without a subscription", "bad_claims", { event: { ...EVENT, subscription: undefined } }),
  event("event of another issuer", "wrong_issuer", { iss: "https://other.example" }),
  event("event for another app", "wrong_audience", { aud: `app:${OTHER_APP}` }),
  event("event for a preview", "wrong_audience", { aud: preview, env: "preview" }),
  event("event with the env preview", "wrong_env", { env: "preview" }),
  event("event of another type", "wrong_type", { typ: "app_delegated" }),
  event("expired event", "expired", { iat: NOW - 120, exp: NOW - 60 }),
  event("event with a long life", "lifetime_too_long", { exp: NOW + 51 }),
  event("event without the claim event", "bad_claims", { event: undefined }),
  event("event with a binding that is no name", "bad_claims", { event: { ...EVENT, binding: "Shop!" } }),
  event("event with an API", "bad_claims", { api: "orders" }),
  event("event with scopes", "bad_claims", { scopes: ["orders.read"] }),
  event("event with a chain", "bad_claims", { chain: [PUBLISHER] }),
  event("event with a role", "bad_claims", { roles: ["member"] }),
  event("event with a node role", "bad_claims", { node_roles: { db: "edit" } }),
  event("event from a person", "bad_claims", { sub: "pairwise:6f2c9a81d4" }),
  {
    name: "call of an API",
    claims: (() => {
      const { iat, exp, jti, ...head } = claims({ sub: PUBLISHER, roles: [], node_roles: {}, actor: "app", jti: "v-api-call" });
      return { ...head, api: "orders", scopes: ["orders.read"], iat, exp, jti };
    })(),
    live: "accept",
    preview: "wrong_audience",
  },
  {
    name: "scheduled job",
    claims: claims({ sub: live, roles: [], node_roles: {}, actor: "app", jti: "v-job" }),
    live: "accept",
    preview: "wrong_audience",
  },
  {
    name: "visitor with the claim event",
    claims: { ...claims({ jti: "v-visitor-event" }), event: EVENT },
    gateway_signs: false,
    live: "accept",
    preview: "wrong_audience",
  },
];

const out = {
  about:
    "Ruum-User test vectors (card O-5). Made by sdk/node/scripts/make-vectors.mjs; checked by crates/ruum-gateway/tests/sdk_vectors.rs (the gateway signs the same claims and must give the same parts) and by the @ruum/app tests. The key is made from seed_phrase (its first 32 bytes as the Ed25519 seed): a test key, never a real one.",
  seed_phrase: SEED_PHRASE,
  issuer: ISSUER,
  kid,
  now: NOW,
  live: { audience: live, env: "live" },
  preview: { audience: preview, env: "preview" },
  vectors: vectors.map((v) => ({
    name: v.name,
    gateway_signs: v.gateway_signs ?? true,
    claims: JSON.parse(JSON.stringify(v.claims)),
    parts: signToken(v.claims, key).split("."),
    live: v.live,
    preview: v.preview,
    // What `verifyEvent` of the live app says.
    event: v.event ?? (v.live === "accept" || v.live === "unknown_actor" ? "not_an_event" : v.live),
    // The body of the request, and what `events.receive` of the subscription says: `accept` or a reason.
    ...(v.body !== undefined ? { body: v.body, received: v.received } : {}),
    ...(v.anonymous !== undefined ? { anonymous: v.anonymous } : {}),
  })),
};

const file = fileURLToPath(new URL("../testdata/user-tokens.json", import.meta.url));
writeFileSync(file, `${JSON.stringify(out, null, 2)}\n`);
console.log(`wrote ${file}`);
