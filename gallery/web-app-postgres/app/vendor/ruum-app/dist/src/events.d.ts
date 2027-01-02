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
import type { IncomingMessage, ServerResponse } from "node:http";
import { type UserTokenVerifier, type VerifierConfig } from "./verify.js";
/** The most content of one event, as JSON text in bytes (the contract). */
export declare const MAX_EVENT_BYTES: number;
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
export declare class EventPublishError extends Error {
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
    constructor(of: Pick<EventPublishError, "status" | "code" | "hint" | "stored" | "retryAfterSeconds">);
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
declare function publish(topic: string, data: Record<string, unknown>, options?: PublishOptions): Promise<PublishedEvent>;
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
export declare class RetryEventError extends Error {
    readonly afterSeconds: number | undefined;
    constructor(afterSeconds?: number);
}
/**
 * Thrown by a handler: this event can never work, do not send it again. Ruum has no answer for that, so it
 * counts as delivered: it is no dead letter, and nobody sees it in a list. Keep a record of your own.
 */
export declare class DropEventError extends Error {
    constructor();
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
declare function receive(options: ReceiveOptions): (req: IncomingMessage, res: ServerResponse) => void;
/**
 * Events between apps. **Not turned on yet**: see the README.
 *
 * - `events.publish(topic, data, options)`: {@link PublishOptions}.
 * - `events.receive(options)`: {@link ReceiveOptions}.
 */
export declare const events: Readonly<{
    publish: typeof publish;
    receive: typeof receive;
}>;
export {};
