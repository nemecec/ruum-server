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
 * Only Ed25519 keys with a `kid` are kept, at most {@link MAX_KEYS}. A fetch for an unknown
 * `kid` happens at most once per `minRefreshMs`, so a flood of made-up `kid`s cannot make the app
 * fetch in a loop.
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

/** Holds the verification keys and refreshes them, with a bound and a rate limit. */
export class KeySet {
  private keys = new Map<string, KeyObject>();
  private lastRefreshMs = Number.NEGATIVE_INFINITY;
  private inflight: Promise<void> | null = null;
  private readonly minRefreshMs: number;
  private readonly nowMs: () => number;
  private readonly allowDev: boolean;

  constructor(private readonly options: KeySetOptions) {
    this.minRefreshMs = options.minRefreshMs ?? (options.file && !options.jwks ? FILE_REFRESH_MS : DEFAULT_MIN_REFRESH_MS);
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
    this.keys = keysFromJwks(parseStrictJson(text), this.allowDev);
  }

  /**
   * Reads the key set file again when the last read is old enough. A file that cannot be read or
   * has no usable key changes nothing: the last good set stays.
   */
  private rereadFile(file: string): void {
    const now = this.nowMs();
    if (now - this.lastRefreshMs < this.minRefreshMs) return;
    this.lastRefreshMs = now;
    try {
      const keys = keysFromJwks(this.readFile(file), this.allowDev);
      if (keys.size > 0) this.keys = keys;
    } catch {
      // Keep the last good set. Never log the key set.
    }
  }

  /** Refreshes now unless the last refresh was less than `minRefreshMs` ago. */
  private refresh(): Promise<void> {
    if (this.options.jwks) return Promise.resolve();
    if (this.inflight) return this.inflight;
    const now = this.nowMs();
    if (now - this.lastRefreshMs < this.minRefreshMs) return Promise.resolve();
    this.lastRefreshMs = now;
    this.inflight = this.load()
      .catch(() => {
        // Keep the old keys; the caller sees an unknown kid. Never log the key set.
      })
      .finally(() => {
        this.inflight = null;
      });
    return this.inflight;
  }

  /**
   * The key of `kid`. A key set file is read again at most once per interval, for a known `kid`
   * too; a key set URL is fetched at most once per interval, for an unknown `kid` only.
   */
  async get(kid: string): Promise<KeyObject | undefined> {
    if (this.options.file && !this.options.jwks) {
      this.rereadFile(this.options.file);
      return this.keys.get(kid);
    }
    const k = this.keys.get(kid);
    if (k) return k;
    await this.refresh();
    return this.keys.get(kid);
  }

  /** The number of keys held now. */
  get size(): number {
    return this.keys.size;
  }
}
