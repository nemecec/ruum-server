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

import { readFileSync } from "node:fs";
import { createPublicKey, type KeyObject } from "node:crypto";
import { parseStrictJson } from "./json.js";
import { httpsGet } from "./proxy.js";

/** The most keys kept from one key set. */
export const MAX_KEYS = 16;
/** The largest key set accepted, in bytes. */
export const MAX_JWKS_BYTES = 64 * 1024;
/** The default shortest time between two refreshes, in milliseconds. */
export const DEFAULT_MIN_REFRESH_MS = 30_000;
/** How long a fetched URL key set stays fresh before a lookup refreshes it, in milliseconds (5 minutes). */
export const DEFAULT_MAX_AGE_MS = 5 * 60_000;
/**
 * Extra time past {@link DEFAULT_MAX_AGE_MS} that a previously fetched URL key set stays usable
 * while refreshes fail, in milliseconds (10 minutes; 15 minutes total from the last good fetch).
 */
export const DEFAULT_STALE_GRACE_MS = 10 * 60_000;
/** The default shortest time between two reads of the key set file, in milliseconds. */
export const FILE_REFRESH_MS = 5_000;

/**
 * The JWK member that marks a dev-mode key (`ruum-dev-token init` writes it). The gateway's keys
 * never have it. A verifier trusts a marked key only for a dev issuer ({@link isDevIssuer}).
 */
export const DEV_KEY_MARK = "ruum_dev";

/** Whether `issuer` is a local dev origin: `http://localhost` or `http://127.0.0.1`, optionally with a port. */
export function isDevIssuer(issuer: string): boolean {
  return /^http:\/\/(localhost|127\.0\.0\.1)(:\d{1,5})?$/.test(issuer);
}

/** Whether a key set holds a key with the dev mark. */
export function hasDevKeys(jwks: unknown): boolean {
  if (typeof jwks !== "object" || jwks === null) return false;
  const keys = (jwks as { keys?: unknown }).keys;
  return Array.isArray(keys) && keys.some((k) => typeof k === "object" && k !== null && DEV_KEY_MARK in k);
}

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
export function keysFromJwks(jwks: unknown, allowDevKeys = false): Map<string, KeyObject> {
  const out = new Map<string, KeyObject>();
  if (typeof jwks !== "object" || jwks === null) return out;
  const keys = (jwks as { keys?: unknown }).keys;
  if (!Array.isArray(keys)) return out;
  for (const k of keys) {
    if (out.size >= MAX_KEYS) break;
    if (typeof k !== "object" || k === null) continue;
    const j = k as Record<string, unknown>;
    if (j["kty"] !== "OKP" || j["crv"] !== "Ed25519") continue;
    if (typeof j["kid"] !== "string" || j["kid"] === "" || j["kid"].length > 128) continue;
    if (j["alg"] !== undefined && j["alg"] !== "EdDSA") continue;
    if (j["use"] !== undefined && j["use"] !== "sig") continue;
    if (typeof j["x"] !== "string" || !/^[A-Za-z0-9_-]{43}$/.test(j["x"])) continue;
    if ("d" in j) continue; // never accept a private key as a verification key
    if (DEV_KEY_MARK in j && !allowDevKeys) continue; // a dev key never verifies for a real issuer
    if (out.has(j["kid"])) continue;
    try {
      out.set(j["kid"], createPublicKey({ key: { kty: "OKP", crv: "Ed25519", x: j["x"] }, format: "jwk" }));
    } catch {
      // skip a key that does not load
    }
  }
  return out;
}

/** Thrown when a start-up key set holds a dev key but the issuer is not a dev issuer. */
export class DevKeyError extends Error {
  constructor() {
    super("the key set holds a dev-mode key (ruum-dev-token), but RUUM_ISSUER is not a dev issuer");
    this.name = "DevKeyError";
  }
}

function nonNegativeMs(name: string, value: number): number {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) {
    throw new Error(`${name} must be a non-negative finite number`);
  }
  return value;
}

/** Holds the verification keys and refreshes them, with a bound and a rate limit. */
export class KeySet {
  private keys = new Map<string, KeyObject>();
  private lastRefreshMs = Number.NEGATIVE_INFINITY;
  private lastSuccessMs = Number.NEGATIVE_INFINITY;
  private lastRefreshOk = false;
  private inflight: Promise<void> | null = null;
  private readonly minRefreshMs: number;
  private readonly maxAgeMs: number;
  private readonly staleGraceMs: number;
  private readonly nowMs: () => number;
  private readonly allowDev: boolean;

  constructor(private readonly options: KeySetOptions) {
    this.minRefreshMs = nonNegativeMs(
      "minRefreshMs",
      options.minRefreshMs ?? (options.file && !options.jwks ? FILE_REFRESH_MS : DEFAULT_MIN_REFRESH_MS),
    );
    this.maxAgeMs = nonNegativeMs("maxAgeMs", options.maxAgeMs ?? DEFAULT_MAX_AGE_MS);
    this.staleGraceMs = nonNegativeMs("staleGraceMs", options.staleGraceMs ?? DEFAULT_STALE_GRACE_MS);
    this.nowMs = options.nowMs ?? Date.now;
    this.allowDev = options.allowDevKeys === true;
    if (options.jwks) {
      this.keys = this.startKeys(options.jwks);
    } else if (options.file) {
      // Read at start, so a missing or broken file shows at once (a start-up error).
      this.keys = this.startKeys(this.readFile(options.file));
      this.lastRefreshMs = this.nowMs();
    } else if (!options.url) {
      throw new Error("a key set needs a static key set, RUUM_APP_JWKS_FILE or an https issuer");
    }
  }

  /** The keys of a start-up key set; a dev key for a real issuer is a start-up error. */
  private startKeys(jwks: unknown): Map<string, KeyObject> {
    if (!this.allowDev && hasDevKeys(jwks)) {
      throw new DevKeyError();
    }
    return keysFromJwks(jwks, this.allowDev);
  }

  private readFile(file: string): unknown {
    const text = readFileSync(file, "utf8");
    if (Buffer.byteLength(text) > MAX_JWKS_BYTES) throw new Error("the key set file is too large");
    return parseStrictJson(text);
  }

  private async load(): Promise<void> {
    const url = this.options.url as string;
    const text = this.options.fetchText
      ? await this.options.fetchText(url)
      : await httpsGet(url, { maxBytes: MAX_JWKS_BYTES, timeoutMs: 5000 });
    if (Buffer.byteLength(text) > MAX_JWKS_BYTES) throw new Error("the key set is too large");
    const parsed = parseStrictJson(text);
    if (typeof parsed !== "object" || parsed === null || !Array.isArray((parsed as { keys?: unknown }).keys)) {
      throw new Error("the key set is not a JSON Web Key Set");
    }
    this.keys = keysFromJwks(parsed, this.allowDev);
    this.lastSuccessMs = this.nowMs();
    this.lastRefreshOk = true;
  }

  /**
   * Reads the key set file again when the last read is old enough. A file that cannot be read or
   * has no usable key changes nothing: the last good set stays.
   */
  private rereadFile(file: string): void {
    if (this.refreshedLately()) return;
    this.lastRefreshMs = this.nowMs();
    try {
      const keys = keysFromJwks(this.readFile(file), this.allowDev);
      if (keys.size > 0) this.keys = keys;
    } catch {
      // Keep the last good set. Never log the key set.
    }
  }

  /** Whether the last refresh was less than `minRefreshMs` ago. A clock that was set back says no. */
  private refreshedLately(): boolean {
    const since = this.nowMs() - this.lastRefreshMs;
    return since >= 0 && since < this.minRefreshMs;
  }

  /** Whether the last good fetch is less than `maxAgeMs` old. A clock that was set back says no. */
  private isFresh(): boolean {
    const age = this.nowMs() - this.lastSuccessMs;
    return age >= 0 && age < this.maxAgeMs;
  }

  /**
   * Refreshes now unless the last refresh was less than `minRefreshMs` ago. A set that only got
   * too old (its last refresh worked) does not wait: `maxAgeMs` itself limits those fetches.
   */
  private refresh(): Promise<void> {
    if (this.inflight) return this.inflight;
    const tooOld = this.lastRefreshOk && !this.isFresh();
    if (!tooOld && this.refreshedLately()) return Promise.resolve();
    this.lastRefreshMs = this.nowMs();
    this.inflight = this.load()
      .catch(() => {
        this.lastRefreshOk = false;
        // Keep the last good set during the stale grace window. Never log the key set.
      })
      .finally(() => {
        this.inflight = null;
      });
    return this.inflight;
  }

  /** Whether the refreshes fail and the last good fetch is too old to be used any more. */
  private isExpired(): boolean {
    if (this.lastRefreshOk) return false;
    const age = this.nowMs() - this.lastSuccessMs;
    return age < 0 || age >= this.maxAgeMs + this.staleGraceMs;
  }

  /**
   * The key of `kid`. A key set file is read again at most once per interval, for a known `kid`
   * too; a key set URL is fetched at most once per `minRefreshMs`, on an unknown `kid` or once
   * the cached set reaches `maxAgeMs`, and fails closed past `maxAgeMs + staleGraceMs`.
   */
  async get(kid: string): Promise<KeyObject | undefined> {
    if (this.options.jwks) return this.keys.get(kid);
    if (this.options.file) {
      this.rereadFile(this.options.file);
      return this.keys.get(kid);
    }
    const k = this.keys.get(kid);
    if (k && this.isFresh()) return k;
    await this.refresh();
    if (this.isExpired()) {
      this.keys.clear();
      return undefined;
    }
    return this.keys.get(kid);
  }

  /** The number of keys held now. */
  get size(): number {
    return this.keys.size;
  }
}
