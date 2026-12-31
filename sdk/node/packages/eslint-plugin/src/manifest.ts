/**
 * Finds the secret names of the app's manifest (`secrets` in `app.yaml`), without a YAML
 * dependency. It reads the short form (a list of names) and the long form (a map whose keys are
 * the names), in block or flow style (a flow collection may span several lines). Names follow
 * the manifest schema: `^[A-Z][A-Z0-9_]{0,63}$`.
 */

import { existsSync, readFileSync, statSync, type Stats } from "node:fs";
import { dirname, join, parse } from "node:path";

const NAME = /^[A-Z][A-Z0-9_]{0,63}$/;

function unquote(s: string): string {
  const t = s.trim();
  if ((t.startsWith('"') && t.endsWith('"')) || (t.startsWith("'") && t.endsWith("'"))) return t.slice(1, -1);
  return t;
}

/** The line without a `#` comment (a `#` after white space, outside quotes). */
function stripComment(line: string): string {
  let quote: string | null = null;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i] as string;
    if (quote) {
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") quote = ch;
    else if (ch === "#" && (i === 0 || /\s/.test(line[i - 1] as string))) return line.slice(0, i);
  }
  return line;
}

/** Parses a YAML flow collection (`[...]` or `{...}`) starting at `start` with `firstRest`. */
function parseFlow(lines: string[], start: number, firstRest: string, add: (raw: string) => void): void {
  const open = firstRest[0] as string;
  let text = "";
  let depth = 0;
  let quote: string | null = null;
  let done = false;
  for (let j = start; j < lines.length && !done; j++) {
    const line = j === start ? firstRest : stripComment(lines[j] as string);
    for (const ch of line) {
      text += ch;
      if (quote) {
        if (ch === quote) quote = null;
        continue;
      }
      if (ch === '"' || ch === "'") quote = ch;
      else if (ch === "{" || ch === "[") depth++;
      else if (ch === "}" || ch === "]") {
        depth--;
        if (depth === 0) {
          done = true;
          break;
        }
      }
    }
    text += "\n";
  }
  const inner = text.trim().slice(1, -1);
  depth = 0;
  quote = null;
  let cur = "";
  const parts: string[] = [];
  for (const ch of inner) {
    if (quote) {
      if (ch === quote) quote = null;
      cur += ch;
      continue;
    }
    if (ch === '"' || ch === "'") quote = ch;
    if (ch === "{" || ch === "[") depth++;
    if (ch === "}" || ch === "]") depth--;
    if (ch === "," && depth === 0) {
      parts.push(cur);
      cur = "";
    } else cur += ch;
  }
  parts.push(cur);
  for (const p of parts) add(open === "[" ? p : (p.split(":")[0] ?? ""));
}

/** The secret names in the text of an `app.yaml`. */
export function secretNamesFromManifest(text: string): string[] {
  const lines = text.split(/\r?\n/);
  const names: string[] = [];
  const add = (raw: string) => {
    const n = unquote(stripComment(raw));
    if (NAME.test(n) && !names.includes(n)) names.push(n);
  };
  for (let i = 0; i < lines.length; i++) {
    const m = /^secrets\s*:\s*(.*)$/.exec(lines[i] as string);
    if (!m) continue;
    const rest = stripComment(m[1] as string).trim();
    if (rest.startsWith("[") || rest.startsWith("{")) {
      parseFlow(lines, i, rest, add);
      continue;
    }
    // Block style (including 0-indent `- NAME` sequence items) or a next-line flow collection.
    let indent = -1;
    for (let j = i + 1; j < lines.length; j++) {
      const line = lines[j] as string;
      const trimmed = stripComment(line).trim();
      if (trimmed === "") continue;
      const lead = (/^ */.exec(line) as RegExpExecArray)[0].length;
      if (indent === -1) {
        if (lead > 0 && (trimmed.startsWith("[") || trimmed.startsWith("{"))) {
          parseFlow(lines, j, trimmed, add);
          break;
        }
        if (lead === 0 && !/^-\s+/.test(line)) break;
        indent = lead;
      } else if (lead < indent || (lead === 0 && indent === 0 && !/^-\s+/.test(line))) {
        break;
      } else if (lead !== indent) {
        continue;
      }
      const body = line.slice(lead);
      const item = /^-\s+(.+)$/.exec(body);
      if (item) add(item[1] as string);
      else if (lead === 0) break;
      else {
        const key = /^([^:#]+):/.exec(body);
        if (key) add(key[1] as string);
      }
    }
  }
  return names;
}

interface CachedManifest {
  mtimeMs: number;
  size: number;
  names: string[];
}

const MAX_CACHE_ENTRIES = 256;
const cache = new Map<string, CachedManifest>();

/**
 * The secret names of the nearest `app.yaml` (or `app.yml`) at or above `startDir`, stopping at a
 * folder with `.git` or after 10 levels. Empty when none is found. Re-reads when the file changes.
 */
export function findManifestSecrets(startDir: string): string[] {
  let dir = startDir;
  for (let i = 0; i < 10; i++) {
    for (const name of ["app.yaml", "app.yml"]) {
      const f = join(dir, name);
      if (!existsSync(f)) continue;
      let st: Stats;
      try {
        st = statSync(f);
      } catch {
        continue;
      }
      if (!st.isFile()) continue;
      const hit = cache.get(f);
      if (hit && hit.mtimeMs === st.mtimeMs && hit.size === st.size) return hit.names;
      let names: string[] = [];
      try {
        names = secretNamesFromManifest(readFileSync(f, "utf8"));
      } catch {
        names = [];
      }
      if (cache.size >= MAX_CACHE_ENTRIES) cache.clear();
      cache.set(f, { mtimeMs: st.mtimeMs, size: st.size, names });
      return names;
    }
    if (existsSync(join(dir, ".git")) || dir === parse(dir).root) break;
    dir = dirname(dir);
  }
  return [];
}
