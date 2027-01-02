/**
 * Events between apps (design 9.10): `events.publish` and `events.receive`.
 *
 * **Events are not turned on yet.** Until then a deploy refuses a manifest with `events` or an `events` API,
 * and {@link publish} fails with the status `501`.
 *
 * The path of a subscription is an ordinary path: everybody who may use the app can call it. So
 * {@link receive} accepts a request only with the token that Ruum signs for this one body and subscription. It looks
 * at the token before it reads the body, and compares the digest of the body before it parses it or runs the
 * author's code. Nothing here writes a log line, and no error or answer has the content, a token, a digest or
 * a key in it.
 */

import { createHash, timingSafeEqual } from "node:crypto";
import type { IncomingMessage, ServerResponse } from "node:http";
import { parseStrictJson } from "./json.js";
import { headerToken, verifierOf } from "./middleware.js";
import { RuumConfigError, RuumTokenError, type EventToken, type UserTokenVerifier, type VerifierConfig } from "./verify.js";
import { workloadAuthHeaders } from "./workload.js";

/** The most content of one event, as JSON text in bytes (the contract). */
export const MAX_EVENT_BYTES = 256 * 1024;
/** The largest body that `events.receive` reads: the content, and room for the fields that Ruum adds. */
const MAX_BODY_BYTES = MAX_EVENT_BYTES + 16 * 1024;
/** The longest `Retry-After` that Ruum respects, in seconds (the contract). */
const MAX_RETRY_SECONDS = 3600;

const TOPIC = /^(?=.{1,100}$)[a-z][a-z0-9_]*(\.[a-z0-9_]+)*$/;
const SUBSCRIPTION_TOPIC = /^(?=.{1,100}$)[a-z][a-z0-9_]*(\.[a-z0-9_]+)*(\.\*)?$/;
const BINDING = /^[a-z][a-z0-9_]{0,31}$/;
/** `actor` and `at` of a body (`event.schema.json`). */
const ACTOR = /^[a-z][a-z_]{0,31}:[A-Za-z0-9_-]{1,64}$/;
const TIME = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d{1,9})?(Z|[+-]\d{2}:\d{2})$/;
const MAX_PROPERTIES = 200;
/** How deep a body may be nested. Ruum takes content up to 128 levels; the body adds one. */
const MAX_BODY_DEPTH = 160;

// ------------------------------------------------------------------------------------ publish

const PUBLISH_URL = "http://ruum.internal/v1/events/";
const PUBLISH_TIMEOUT_MS = 10_000;
/** How often a call with a key is sent at most. Provisional. */
const PUBLISH_TRIES = 3;
/** The longest wait between two tries of one call, in seconds. Provisional. */
const PUBLISH_MAX_WAIT_SECONDS = 5;

/** Options of {@link publish}. */
export interface PublishOptions {
  /**
   * 1 to 128 visible ASCII characters that name this event, the same in each repeat: the ID of the row in
   * your database that the event is about. Ruum keeps it for 24 hours. Without it the SDK never
   * sends twice, because a repeat could make a second event.
   */
  idempotencyKey?: string;
  /**
   * The token of `exchangeAppUserToken`, for an event that a person caused: the event then has
   * `on_behalf_of`. Without it the app's own token is used.
   */
  delegatedToken?: string;
}

/** An accepted event. */
export interface PublishedEvent {
  /** The `id` that every receiver gets. */
  event_id: string;
  /** How many subscriptions get it. With `0` nothing was stored. */
  subscribers: number;
}

/** A publish that did not succeed. It never holds the content, the key or a token. */
export class EventPublishError extends Error {
  /** The HTTP status, or `null` when there was no answer. */
  readonly status: number | null;
  /** The machine-readable code of Ruum's answer, when it had one (`idempotency_key_reused`). */
  readonly code: string | null;
  /** The machine-readable hint of Ruum's answer, when it had one (`event_storage_full`). */
  readonly hint: string | null;
  /**
   * `no`: Ruum surely does not have the event. `unknown`: it may have it; repeat only with the same key.
   * This is about the whole call: when one try may have stored the event, a refusal of a later try is `unknown` too.
   */
  readonly stored: "no" | "unknown";
  /** The seconds of `Retry-After`, when the answer had one. */
  readonly retryAfterSeconds: number | null;

  constructor(of: Pick<EventPublishError, "status" | "code" | "hint" | "stored" | "retryAfterSeconds">) {
    super(`the event was not published (${of.status ?? "no answer"}${of.code ? `, ${of.code}` : ""}; stored: ${of.stored})`);
    this.name = "EventPublishError";
    this.status = of.status;
    this.code = of.code;
    this.hint = of.hint;
    this.stored = of.stored;
    this.retryAfterSeconds = of.retryAfterSeconds;
  }
}

/** A code or hint of an answer; anything else than a short token is left out. */
function word(v: unknown): string | null {
  return typeof v === "string" && /^[a-z][a-z0-9_]{0,63}$/.test(v) ? v : null;
}

/** `Retry-After` in whole seconds; `null` for anything else. */
function seconds(v: string | null): number | null {
  return v !== null && /^\d{1,6}$/.test(v) ? Number(v) : null;
}

async function publishOnce(url: string, headers: Record<string, string>, body: string): Promise<PublishedEvent> {
  const unknown = (status: number | null): EventPublishError =>
    new EventPublishError({ status, code: null, hint: null, stored: "unknown", retryAfterSeconds: null });
  let res: Response;
  let answer: unknown = null;
  try {
    res = await fetch(url, {
      method: "POST",
      headers,
      body,
      redirect: "manual",
      signal: AbortSignal.timeout(PUBLISH_TIMEOUT_MS),
    });
  } catch {
    throw unknown(null);
  }
  try {
    answer = await res.json();
  } catch {
    // No JSON, or the answer broke off. The status decides.
  }
  const a = (typeof answer === "object" && answer !== null ? answer : {}) as Record<string, unknown>;
  if (res.status === 202) {
    const { event_id, subscribers } = a;
    if (typeof event_id !== "string" || typeof subscribers !== "number") throw unknown(202);
    return { event_id, subscribers };
  }
  const e = (typeof a["error"] === "object" && a["error"] !== null ? a["error"] : {}) as Record<string, unknown>;
  const hint = word(e["hint"]);
  const refused = (res.status >= 400 && res.status < 500) || res.status === 501 || hint === "event_not_stored";
  throw new EventPublishError({
    status: res.status,
    code: word(e["code"]),
    hint,
    stored: refused ? "no" : "unknown",
    retryAfterSeconds: seconds(res.headers.get("retry-after")),
  });
}

/**
 * Publishes an event to the apps that subscribe to `topic`. The topic must be in `apis.<name>.topics` of
 * this app's live manifest. Resolves when Ruum has stored the event, and throws
 * {@link EventPublishError} when it is not known to be stored.
 *
 * With an `idempotencyKey` it sends the same call again, at most 3 times in all, when it got no answer or a
 * server error (`503`). Without one it sends once. It never repeats a `409`, a `429` or a `501`.
 *
 * It throws a `TypeError` or a `RangeError` for an argument that can never be sent, and a
 * `WorkloadTokenError` when the app's own token cannot be read. Nothing was stored then.
 *
 * @example
 * await events.publish("orders.created", { order: order.id }, { idempotencyKey: `order-created-${order.id}` });
 */
async function publish(topic: string, data: Record<string, unknown>, options: PublishOptions = {}): Promise<PublishedEvent> {
  const { idempotencyKey: key, delegatedToken: delegated } = options;
  // No message below repeats a value: it can be a token or personal.
  if (typeof topic !== "string" || !TOPIC.test(topic)) throw new TypeError("the topic of an event has the form orders.created");
  if (key !== undefined && (typeof key !== "string" || !/^[!-~]{1,128}$/.test(key))) {
    throw new TypeError("an idempotencyKey has 1 to 128 visible ASCII characters");
  }
  if (delegated !== undefined && (typeof delegated !== "string" || !/^[A-Za-z0-9._-]+$/.test(delegated))) {
    throw new TypeError("the delegatedToken is not one token");
  }
  let body: string | undefined;
  try {
    body = JSON.stringify(data);
  } catch {
    // A circular value or a BigInt. The error of JSON.stringify names properties of the content.
  }
  if (body === undefined || !body.startsWith("{")) throw new TypeError("the data of an event is an object that JSON can hold");
  if (Buffer.byteLength(body) > MAX_EVENT_BYTES) throw new RangeError("an event has at most 256 KiB");

  const url = PUBLISH_URL + topic;
  /** The last try that may have stored the event. A later refusal says nothing about that one. */
  let maybe: EventPublishError | undefined;
  for (let tries = 1; ; tries++) {
    try {
      // The app's own token is read again for each try, because the runtime renews it.
      const auth = delegated === undefined ? workloadAuthHeaders(url) : { authorization: `Bearer ${delegated}` };
      const headers = { ...auth, "content-type": "application/json", ...(key === undefined ? {} : { "idempotency-key": key }) };
      return await publishOnce(url, headers, body);
    } catch (e) {
      if (!(e instanceof EventPublishError)) throw maybe ?? e;
      const wait = e.retryAfterSeconds ?? tries;
      const again = key !== undefined && tries < PUBLISH_TRIES && wait <= PUBLISH_MAX_WAIT_SECONDS;
      if (!again || (e.stored === "no" && e.hint !== "event_not_stored")) {
        throw maybe && e.stored === "no" ? new EventPublishError({ ...e, stored: "unknown" }) : e;
      }
      if (e.stored === "unknown") maybe = e;
      await new Promise((r) => setTimeout(r, wait * 1000));
    }
  }
}

// ------------------------------------------------------------------------------------ receive

/** An event as the app gets it (`contracts/apps/event.schema.json`). */
export interface RuumEvent {
  /** The same in each try and each replay. Keep it, and do nothing for one that you have. */
  id: string;
  topic: string;
  /** The binding of this app that the event came through. */
  binding: string;
  /** `app:<id>` of the publisher, or `ruum`. */
  source: string;
  /** When it happened (RFC 3339, UTC). */
  at: string;
  /** Who caused it: `app:<id>`, `pairwise:<id>`, or a later prefix. */
  actor: string;
  /** The person that the actor acted for. Information only: it gives no right to act for that person. */
  on_behalf_of: string | null;
  /** The number of this try, from 1. Do not use it to find a repeat. */
  attempt: number;
  /** Whether a person sent an old event again. */
  replay: boolean;
  /** Only for Ruum's own events: the number of the change of this file or folder. */
  revision?: number;
  /** What the publisher sent: untrusted input. */
  data: Record<string, unknown>;
}

/** Why a request to the path of a subscription did not end with a handled event. */
export interface EventFailure {
  /** The HTTP status of the answer. `204` for a dropped event; `null` when the request broke off. */
  status: number | null;
  /**
   * The {@link RuumTokenError} reason of a refused token, or `wrong_method`, `wrong_subscription`,
   * `body_already_read`, `body_too_large`, `body_broke_off`, `body_changed`, `bad_body`, `token_of_another_event`,
   * `retry_later`, `dropped`, `handler_failed`, `error`.
   */
  reason: string;
  /** The ID of the event, once its token was accepted. */
  id?: string;
  /** What your own code threw. Its message can hold content or personal data: log its `code`, not its text. */
  error?: unknown;
}

/** Options of {@link receive}. */
export interface ReceiveOptions {
  /** The `binding` of the entry in `events.subscribes` of `app.yaml`. */
  binding: string;
  /** The `topic` of the same entry, also as a pattern (`orders.*`). */
  topic: string;
  /**
   * Does the work. When it ends, the event is done. What it throws decides the rest: {@link DropEventError}
   * never again, {@link RetryEventError} again after a time, everything else again as Ruum plans it.
   */
  handle: (event: RuumEvent) => unknown;
  /** Hears about each request that did not end with a handled event, after the answer. The SDK logs nothing. */
  onFailure?: (failure: EventFailure) => unknown;
  /** The configuration. Default: from the environment, read when the helper is made. */
  config?: VerifierConfig;
  /** A verifier to share with the other helpers. Default: one made from `config`. */
  verifier?: UserTokenVerifier;
}

/** Thrown by a handler: try this event again, after a time if one is given (1 s to 1 hour). It counts as a failed try. */
export class RetryEventError extends Error {
  readonly afterSeconds: number | undefined;
  constructor(afterSeconds?: number) {
    super("try this event again later");
    this.name = "RetryEventError";
    this.afterSeconds =
      afterSeconds !== undefined && Number.isFinite(afterSeconds)
        ? Math.min(Math.max(Math.ceil(afterSeconds), 1), MAX_RETRY_SECONDS)
        : undefined;
  }
}

/**
 * Thrown by a handler: this event can never work, do not send it again. Ruum has no answer for that, so it
 * counts as delivered: it is no dead letter, and nobody sees it in a list. Keep a record of your own.
 */
export class DropEventError extends Error {
  constructor() {
    super("never send this event again");
    this.name = "DropEventError";
  }
}

/** Ends a request with `status`. */
class Refusal extends Error {
  constructor(
    readonly status: number | null,
    readonly reason: string,
    readonly headers: Record<string, string> = {},
    readonly thrown?: unknown,
  ) {
    super(reason);
  }
}

function covers(pattern: string, topic: string): boolean {
  return pattern.endsWith(".*") ? topic.startsWith(pattern.slice(0, -1)) : topic === pattern;
}

/** The body, at most {@link MAX_BODY_BYTES}. A longer one is not read to its end. */
function readBody(req: IncomingMessage): Promise<Buffer> {
  const tooLarge = () => new Refusal(413, "body_too_large");
  return new Promise((resolve, reject) => {
    if (Number(req.headers["content-length"] ?? 0) > MAX_BODY_BYTES) return reject(tooLarge());
    const chunks: Buffer[] = [];
    let size = 0;
    const onData = (chunk: Buffer | string): void => {
      const c = typeof chunk === "string" ? Buffer.from(chunk) : chunk;
      size += c.length;
      if (size > MAX_BODY_BYTES) {
        req.off("data", onData);
        req.pause();
        reject(tooLarge());
        return;
      }
      chunks.push(c);
    };
    const brokeOff = (): void => reject(new Refusal(null, "body_broke_off"));
    if (req.destroyed) return brokeOff(); // while the token was checked: no event comes any more
    req.on("end", () => resolve(Buffer.concat(chunks)));
    req.on("error", brokeOff);
    req.on("close", brokeOff); // after `end` this changes nothing
    req.on("data", onData);
  });
}

function isObject(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

/** A whole number from 1. */
function isCount(v: unknown): v is number {
  return Number.isSafeInteger(v) && (v as number) >= 1;
}

/**
 * Whether these are the bytes that Ruum signed. In constant time, so that the time of the answer does not show
 * how much of a digest is right.
 */
function isBodyOf(bytes: Buffer, token: EventToken): boolean {
  const signed = Buffer.from(token.body_sha256, "hex");
  const came = createHash("sha256").update(bytes).digest();
  return signed.length === came.length && timingSafeEqual(signed, came);
}

/** The event of a body, when it is the one that the token names. */
function eventOf(bytes: Buffer, token: EventToken): RuumEvent {
  if (!isBodyOf(bytes, token)) throw new Refusal(403, "body_changed");
  let b: unknown;
  try {
    const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    // A second `id` could name another event to another reader of the same bytes. Inside `data` Ruum passes
    // on what the publisher sent, also a double name.
    parseStrictJson(text, { maxDepth: MAX_BODY_DEPTH, topLevelOnly: true });
    b = JSON.parse(text);
  } catch {
    throw new Refusal(400, "bad_body");
  }
  if (!isObject(b)) throw new Refusal(400, "bad_body");
  const source = token.sub === "platform:ruum" ? "ruum" : token.sub;
  if (
    b["id"] !== token.id ||
    b["topic"] !== token.topic ||
    b["binding"] !== token.binding ||
    b["source"] !== source ||
    (b["on_behalf_of"] ?? null) !== token.on_behalf_of
  ) {
    throw new Refusal(403, "token_of_another_event");
  }
  const { at, actor, attempt, replay, revision, data } = b;
  if (
    typeof at !== "string" ||
    !TIME.test(at) ||
    Number.isNaN(Date.parse(at)) ||
    typeof actor !== "string" ||
    !ACTOR.test(actor) ||
    !isCount(attempt) ||
    typeof replay !== "boolean" ||
    (revision !== undefined && !isCount(revision)) ||
    !isObject(data) ||
    Object.keys(data).length > MAX_PROPERTIES
  ) {
    throw new Refusal(400, "bad_body");
  }
  return {
    id: token.id,
    topic: token.topic,
    binding: token.binding,
    source,
    at,
    actor,
    on_behalf_of: token.on_behalf_of,
    attempt,
    replay,
    ...(revision === undefined ? {} : { revision }),
    data,
  };
}

/**
 * Makes the handler of one subscription, for `node:http` and for Express. Put it **before**
 * `withRuumUser` or `ruumUser`, which refuse the token of an event, and before a body parser.
 *
 * In this order: the method, the token (issuer, this app, `live`, its age, `actor: event`, a digest of the body),
 * the subscription in the token, the size, the SHA-256 of the body as it came, its form, and whether it is the event
 * that the token names. Only then `handle` runs. The README has the table of the answers.
 *
 * @example
 * const onOrder = events.receive({ binding: "shop", topic: "orders.created", handle: saveOrder });
 * http.createServer((req, res) => (req.url === "/hooks/order" ? onOrder(req, res) : app(req, res)));
 */
function receive(options: ReceiveOptions): (req: IncomingMessage, res: ServerResponse) => void {
  const { binding, topic, handle, onFailure } = options;
  if (typeof binding !== "string" || !BINDING.test(binding)) throw new RuumConfigError("events.receive needs the binding of the subscription");
  if (typeof topic !== "string" || !SUBSCRIPTION_TOPIC.test(topic)) throw new RuumConfigError("events.receive needs the topic of the subscription");
  if (typeof handle !== "function") throw new RuumConfigError("events.receive needs a handle function");
  const verifier = verifierOf(options);

  /** Throws a {@link Refusal} for everything but a handled event. */
  const run = async (req: IncomingMessage, seen: { id?: string }): Promise<void> => {
    if (req.method !== "POST") throw new Refusal(405, "wrong_method", { allow: "POST" });
    let token: EventToken;
    try {
      token = await verifier.verifyEvent(headerToken(req));
    } catch (e) {
      if (!(e instanceof RuumTokenError)) throw e;
      throw new Refusal(e.reason === "not_an_event" ? 403 : 401, e.reason);
    }
    // The manifest has each pair of binding and topic once. Two patterns can match one topic (`orders.*` and
    // `orders.created`), so the topic of the event alone does not say which subscription it came through.
    if (token.binding !== binding || token.subscription !== topic || !covers(topic, token.topic)) {
      throw new Refusal(403, "wrong_subscription");
    }
    seen.id = token.id;
    if (req.readableDidRead) throw new Refusal(500, "body_already_read");
    const event = eventOf(await readBody(req), token);
    try {
      await handle(event);
    } catch (e) {
      if (e instanceof DropEventError) throw new Refusal(204, "dropped", {}, e);
      if (e instanceof RetryEventError) {
        throw new Refusal(503, "retry_later", e.afterSeconds === undefined ? {} : { "retry-after": String(e.afterSeconds) }, e);
      }
      throw new Refusal(500, "handler_failed", {}, e);
    }
  };

  return (req, res) => {
    const seen: { id?: string } = {};
    run(req, seen)
      .then(
        () => null,
        (e: unknown) => (e instanceof Refusal ? e : new Refusal(500, "error")),
      )
      .then(async (refusal) => {
        const status = refusal ? refusal.status : 204;
        if (status === null || res.headersSent) {
          res.destroy();
        } else {
          // What is left of a body that was not read must not become the next request.
          const close = req.readableEnded ? {} : { connection: "close" };
          res.writeHead(status, { "cache-control": "no-store", ...close, ...refusal?.headers });
          res.end();
        }
        if (!refusal || !onFailure) return;
        const { reason, thrown } = refusal;
        await onFailure({ status, reason, ...seen, ...(thrown === undefined ? {} : { error: thrown }) });
      })
      .catch(() => {
        // `onFailure` is the author's code: what it throws must not stop the app.
      });
  };
}

/**
 * Events between apps. **Not turned on yet**: see the README.
 *
 * - `events.publish(topic, data, options)`: {@link PublishOptions}.
 * - `events.receive(options)`: {@link ReceiveOptions}.
 */
export const events = Object.freeze({ publish, receive });
