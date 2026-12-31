/**
 * The key set of the gateway's user-token keys (`<issuer>/.well-known/app-jwks.json`).
 *
 * Sources, in this order:
 * 1. a static key set given in code (tests, dev mode);
 * 2. the file `RUUM_APP_JWKS_FILE`: the runtime puts the key set into the sandbox and writes the
 *    file again when the keys rotate (`contracts/apps/runtime.openapi.yaml`), because an app has
 *    no route to the platform; read at start, and again at a lookup when the last read is at least
 *    {@link FILE_REFRESH_MS} old, so a new key works and a key that left the set stops, without
 *    a restart;
 * 3. an HTTPS GET of `<RUUM_ISSUER>/.well-known/app-jwks.json`, through `HTTPS_PROXY` when set.
 *
 * Only Ed25519 keys with a `kid` are kept, at most {@link MAX_KEYS}. A URL key set refreshes on
 * an unknown `kid` (at most once per `minRefreshMs`) and when the last good fetch is at least
 * `maxAgeMs` old, so a key that leaves the set stops being trusted within a bounded time. If a
 * refresh fails, the last good set stays usable for `staleGraceMs` past `maxAgeMs` while retries
 * continue, and fails closed after that.
 */
import { type KeyObject } from "node:crypto";
/** The most keys kept from one key set. */
export declare const MAX_KEYS = 16;
/** The largest key set accepted, in bytes. */
export declare const MAX_JWKS_BYTES: number;
/** The default shortest time between two refreshes, in milliseconds. */
export declare const DEFAULT_MIN_REFRESH_MS = 30000;
/** How long a fetched URL key set stays fresh before a lookup refreshes it, in milliseconds (5 minutes). */
export declare const DEFAULT_MAX_AGE_MS: number;
/**
 * Extra time past {@link DEFAULT_MAX_AGE_MS} that a previously fetched URL key set stays usable
 * while refreshes fail, in milliseconds (10 minutes; 15 minutes total from the last good fetch).
 */
export declare const DEFAULT_STALE_GRACE_MS: number;
/** The default shortest time between two reads of the key set file, in milliseconds. */
export declare const FILE_REFRESH_MS = 5000;
/**
 * The JWK member that marks a dev-mode key (`ruum-dev-token init` writes it). The gateway's keys
 * never have it. A verifier trusts a marked key only for a dev issuer ({@link isDevIssuer}).
 */
export declare const DEV_KEY_MARK = "ruum_dev";
/** Whether `issuer` is a local dev origin: `http://localhost` or `http://127.0.0.1`, optionally with a port. */
export declare function isDevIssuer(issuer: string): boolean;
/** Whether a key set holds a key with the dev mark. */
export declare function hasDevKeys(jwks: unknown): boolean;
/** A JSON Web Key Set as the gateway publishes it. */
export interface Jwks {
    keys: Record<string, unknown>[];
}
/** Options of {@link KeySet}. */
export interface KeySetOptions {
    /** A fixed key set (tests, dev mode). It is never refreshed. */
    jwks?: Jwks;
    /** A file that holds the key set (`RUUM_APP_JWKS_FILE`). */
    file?: string | undefined;
    /** The URL of the key set (`<issuer>/.well-known/app-jwks.json`). Must be `https:`. */
    url?: string | undefined;
    /** The shortest time between two refreshes, in milliseconds. Default 30 s; 5 s for a file. */
    minRefreshMs?: number;
    /**
     * How long a fetched URL key set stays fresh before a lookup refreshes it, in milliseconds.
     * Default 5 min. With 0 every lookup fetches.
     */
    maxAgeMs?: number;
    /**
     * Extra time past `maxAgeMs` that a previously fetched URL key set stays usable while refreshes
     * fail, in milliseconds. Default 10 min (15 min total from the last good fetch).
     */
    staleGraceMs?: number;
    /** Replaces the HTTPS GET (tests). Returns the body text. */
    fetchText?: (url: string) => Promise<string>;
    /** The clock in milliseconds (tests). */
    nowMs?: () => number;
    /**
     * Whether keys with the dev mark are trusted (only for a dev issuer). Default `false`: a static
     * key set or a key file with a marked key is a start-up error, and a refresh drops marked keys.
     */
    allowDevKeys?: boolean;
}
/**
 * Turns a key set into a map from `kid` to public key, keeping only usable Ed25519 keys. Keys with
 * the dev mark ({@link DEV_KEY_MARK}) are dropped unless `allowDevKeys` is `true`.
 */
export declare function keysFromJwks(jwks: unknown, allowDevKeys?: boolean): Map<string, KeyObject>;
/** Thrown when a start-up key set holds a dev key but the issuer is not a dev issuer. */
export declare class DevKeyError extends Error {
    constructor();
}
/** Holds the verification keys and refreshes them, with a bound and a rate limit. */
export declare class KeySet {
    private readonly options;
    private keys;
    private lastRefreshMs;
    private lastSuccessMs;
    private lastRefreshOk;
    private inflight;
    private readonly minRefreshMs;
    private readonly maxAgeMs;
    private readonly staleGraceMs;
    private readonly nowMs;
    private readonly allowDev;
    constructor(options: KeySetOptions);
    /** The keys of a start-up key set; a dev key for a real issuer is a start-up error. */
    private startKeys;
    private readFile;
    private load;
    /**
     * Reads the key set file again when the last read is old enough. A file that cannot be read or
     * has no usable key changes nothing: the last good set stays.
     */
    private rereadFile;
    /** Whether the last refresh was less than `minRefreshMs` ago. A clock that was set back says no. */
    private refreshedLately;
    /** Whether the last good fetch is less than `maxAgeMs` old. A clock that was set back says no. */
    private isFresh;
    /**
     * Refreshes now unless the last refresh was less than `minRefreshMs` ago. A set that only got
     * too old (its last refresh worked) does not wait: `maxAgeMs` itself limits those fetches.
     */
    private refresh;
    /** Whether the refreshes fail and the last good fetch is too old to be used any more. */
    private isExpired;
    /**
     * The key of `kid`. A key set file is read again at most once per interval, for a known `kid`
     * too; a key set URL is fetched at most once per `minRefreshMs`, on an unknown `kid` or once
     * the cached set reaches `maxAgeMs`, and fails closed past `maxAgeMs + staleGraceMs`.
     */
    get(kid: string): Promise<KeyObject | undefined>;
    /** The number of keys held now. */
    get size(): number;
}
