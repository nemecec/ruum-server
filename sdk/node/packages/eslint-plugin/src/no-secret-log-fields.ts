/**
 * The rule `ruum/no-secret-log-fields`. It reports a log call of `@ruum/log` (and `console.*`)
 * that logs a secret:
 *
 * - a field whose key is on the platform deny-list (`password`, `apiKey`, `access_token`, ...);
 * - a field whose key matches a secret name of the app's manifest (`secrets` in `app.yaml`):
 *   `stripeKey` matches `STRIPE_KEY`;
 * - a value that is `process.env`, or `process.env.<NAME>` for a manifest secret, a denied name,
 *   `RUUM_SECRET_*`, `RUUM_BINDING_*`, `HTTPS_PROXY` or `HTTP_PROXY`.
 *
 * It follows spread objects, computed keys that are string literals or plain template literals,
 * template literals, string concatenation, `JSON.stringify(...)`, `Buffer.from(...)`, optional
 * chaining (`?.`), TypeScript type assertions (`!`, `as`, `satisfies`), local variables and
 * destructuring from `process.env` (also `const env = process.env; const { STRIPE_KEY } = env`),
 * `const { env } = process` and `import { env } from "node:process"`,
 * method chains on a value (`process.env.STRIPE_KEY?.trim()`), aliased/namespace imports,
 * `createLogger(...)` and `.child(...)` (also chained directly).
 *
 * Limits (what static single-file analysis cannot find): values crossing module boundaries,
 * function parameters, return values, values assigned after the declaration, nested destructuring
 * (`const { env: { KEY } } = process`), dynamic keys (`process.env[k]`, `{ [k]: v }`), loggers passed as arguments or wrapped by helper functions, a method taken
 * out of a logger (`const { info } = log`), a logger used above the line that makes it, the
 * environment by another name (`globalThis.process.env`, `import * as p from "node:process"`), a
 * value inside an object that is read later (`c.k`), a value given to any other function or `new`,
 * and secret values stored under unrelated names without a local `process.env` origin. `@ruum/log` and the platform
 * log redactor cover runtime output.
 */

import type { Rule, Scope } from "eslint";
import type * as ESTree from "estree";
import { isDenied, segments } from "@ruum/log/denylist";
import { findManifestSecrets } from "./manifest.js";
import { dirname } from "node:path";

const LOG_METHODS = new Set(["trace", "debug", "info", "warn", "error", "fatal", "log"]);
const CONSOLE_METHODS = new Set(["log", "info", "warn", "error", "debug", "trace", "dir", "table"]);
const MAX_DEPTH = 6;

type Options = { secrets?: string[]; manifest?: boolean };

function norm(name: string): string {
  return segments(name).join("");
}

function propName(node: ESTree.Expression | ESTree.PrivateIdentifier | ESTree.Super, computed: boolean): string | null {
  if (!computed && node.type === "Identifier") return node.name;
  if (node.type === "Literal" && (typeof node.value === "string" || typeof node.value === "number")) return String(node.value);
  if (computed && node.type === "TemplateLiteral" && node.expressions.length === 0) {
    return node.quasis[0]?.value.cooked ?? null;
  }
  return null;
}

function isIdent(node: ESTree.Node, name: string): boolean {
  return node.type === "Identifier" && node.name === name;
}

function unwrap(node: ESTree.Node): ESTree.Node {
  let cur = node as unknown as { type: string; expression?: ESTree.Node };
  while (
    (cur.type === "ChainExpression" ||
      cur.type === "TSNonNullExpression" ||
      cur.type === "TSAsExpression" ||
      cur.type === "TSSatisfiesExpression" ||
      cur.type === "TSTypeAssertion") &&
    cur.expression
  ) {
    cur = cur.expression as unknown as { type: string; expression?: ESTree.Node };
  }
  return cur as unknown as ESTree.Node;
}

/** `process.env` itself. */
function isProcessEnv(raw: ESTree.Node): boolean {
  const node = unwrap(raw);
  if (node.type !== "MemberExpression") return false;
  return isIdent(unwrap(node.object), "process") && propName(node.property, node.computed) === "env";
}

const rule: Rule.RuleModule = {
  meta: {
    type: "problem",
    docs: {
      description: "Disallow secret fields and process.env values in log calls (Ruum apps).",
    },
    schema: [
      {
        type: "object",
        properties: {
          secrets: { type: "array", items: { type: "string" } },
          manifest: { type: "boolean" },
        },
        additionalProperties: false,
      },
    ],
    messages: {
      deniedField: "Do not log the field '{{name}}': its name is on the Ruum deny-list of secret names.",
      manifestSecret: "Do not log the field '{{name}}': it matches the secret {{secret}} of app.yaml.",
      processEnv: "Do not log process.env: it holds the app's secrets.",
      envSecret: "Do not log process.env.{{name}}: it is a secret.",
    },
  },

  create(context) {
    const opts = (context.options[0] ?? {}) as Options;
    const secrets = new Set<string>(opts.secrets ?? []);
    if (opts.manifest !== false) {
      const file = context.physicalFilename ?? context.filename;
      if (file && !file.startsWith("<")) {
        for (const s of findManifestSecrets(dirname(file))) secrets.add(s);
      }
    }
    const secretNorms = new Map<string, string>();
    for (const s of secrets) secretNorms.set(norm(s), s);

    const loggers = new Set<string>();
    const factories = new Set<string>();
    const namespaces = new Set<string>();

    const manifestSecretOf = (name: string): string | undefined => secretNorms.get(norm(name));

    const isSecretEnvName = (name: string): boolean => {
      const upper = name.toUpperCase();
      return (
        isDenied(name) ||
        manifestSecretOf(name) !== undefined ||
        name.startsWith("RUUM_SECRET_") ||
        name.startsWith("RUUM_BINDING_") ||
        upper === "HTTPS_PROXY" ||
        upper === "HTTP_PROXY"
      );
    };

    /** Whether `node` is a logger value: an imported logger, a namespace's `log`, `createLogger(...)`, or `x.child(...)`. */
    const isLogger = (raw: ESTree.Node): boolean => {
      const node = unwrap(raw);
      if (node.type === "Identifier") return loggers.has(node.name);
      if (node.type === "MemberExpression") {
        const obj = unwrap(node.object);
        if (obj.type === "Identifier" && namespaces.has(obj.name)) {
          const p = propName(node.property, node.computed);
          return p === "log" || p === "default";
        }
      }
      return isFactoryCall(node);
    };

    const isFactoryCall = (raw: ESTree.Node): boolean => {
      const node = unwrap(raw);
      if (node.type !== "CallExpression") return false;
      const c = unwrap(node.callee);
      if (c.type === "Identifier") return factories.has(c.name);
      if (c.type === "MemberExpression") {
        const obj = unwrap(c.object);
        if (obj.type === "Identifier" && namespaces.has(obj.name)) {
          return propName(c.property, c.computed) === "createLogger";
        }
        return propName(c.property, c.computed) === "child" && isLogger(obj);
      }
      return false;
    };

    /** The definition of a name, if it has exactly one. */
    const defOf = (id: ESTree.Identifier): Scope.Definition | null => {
      let scope: Scope.Scope | null = context.sourceCode.getScope(id);
      while (scope) {
        const v = scope.set.get(id.name);
        if (v) {
          return v.defs.length === 1 ? (v.defs[0] ?? null) : null;
        }
        scope = scope.upper;
      }
      return null;
    };

    const varDefOf = (id: ESTree.Identifier): ESTree.VariableDeclarator | null => {
      const def = defOf(id);
      return def?.type === "Variable" ? def.node : null;
    };

    /** The value a local variable was given, if it has one simple definition with an initial value. */
    const initOf = (id: ESTree.Identifier): ESTree.Expression | null => {
      const decl = varDefOf(id);
      if (decl && decl.id.type === "Identifier") return decl.init ?? null;
      return null;
    };

    /** If `id` was destructured from an env object, returns whether it is a rest env object or a named env var. */
    const destructuredEnvOf = (
      id: ESTree.Identifier,
      depth: number,
    ): { kind: "env" } | { kind: "prop"; name: string } | null => {
      if (depth > MAX_DEPTH) return null;
      const decl = varDefOf(id);
      if (!decl || !decl.init || decl.id.type !== "ObjectPattern") return null;
      if (!isEnvObject(decl.init, depth + 1)) return null;
      for (const p of decl.id.properties) {
        if (p.type === "RestElement") {
          if (p.argument.type === "Identifier" && p.argument.name === id.name) {
            return { kind: "env" };
          }
          continue;
        }
        const target = p.value.type === "AssignmentPattern" ? p.value.left : p.value;
        if (target.type === "Identifier" && target.name === id.name) {
          const name = propName(p.key, p.computed);
          return name !== null ? { kind: "prop", name } : null;
        }
      }
      return null;
    };

    /** Whether `id` is `env` of the process module: `import { env } from "node:process"` or `const { env } = process`. */
    const isProcessEnvName = (id: ESTree.Identifier): boolean => {
      const def = defOf(id);
      if (def?.type === "ImportBinding") {
        const from = def.parent.source.value;
        const spec = def.node;
        return (
          (from === "node:process" || from === "process") &&
          spec.type === "ImportSpecifier" &&
          (spec.imported.type === "Identifier" ? spec.imported.name : spec.imported.value) === "env"
        );
      }
      if (def?.type !== "Variable" || !def.node.init || def.node.id.type !== "ObjectPattern") return false;
      if (!isIdent(unwrap(def.node.init), "process")) return false;
      return def.node.id.properties.some(
        (p) => p.type === "Property" && propName(p.key, p.computed) === "env" && isIdent(p.value, id.name),
      );
    };

    /** `process.env`, or a local variable (or rest destructuring) holding it. */
    const isEnvObject = (raw: ESTree.Node, depth = 0): boolean => {
      if (depth > MAX_DEPTH) return false;
      const node = unwrap(raw);
      if (isProcessEnv(node)) return true;
      if (node.type === "LogicalExpression" && (node.operator === "||" || node.operator === "??")) {
        return isEnvObject(node.left, depth + 1);
      }
      if (node.type === "Identifier") {
        if (isProcessEnvName(node)) return true;
        const init = initOf(node);
        if (init !== null) return isEnvObject(init, depth + 1);
        return destructuredEnvOf(node, depth + 1)?.kind === "env";
      }
      return false;
    };

    const check = (rawNode: ESTree.Node | null | undefined, depth: number): void => {
      if (!rawNode || depth > MAX_DEPTH) return;
      const node = unwrap(rawNode);
      switch (node.type) {
        case "ObjectExpression":
          for (const p of node.properties) {
            if (p.type === "SpreadElement") {
              check(p.argument, depth + 1);
              continue;
            }
            const name = propName(p.key, p.computed);
            if (name !== null) {
              const secret = manifestSecretOf(name);
              if (isDenied(name)) {
                context.report({ node: p.key, messageId: "deniedField", data: { name } });
              } else if (secret !== undefined) {
                context.report({ node: p.key, messageId: "manifestSecret", data: { name, secret } });
              }
            }
            check(p.value, depth + 1);
          }
          return;
        case "MemberExpression": {
          if (isProcessEnv(node)) {
            context.report({ node, messageId: "processEnv" });
            return;
          }
          if (isEnvObject(node.object)) {
            const name = propName(node.property, node.computed);
            if (name !== null && isSecretEnvName(name)) {
              context.report({ node, messageId: "envSecret", data: { name } });
            }
            return;
          }
          // A chain on a value: `process.env.X.trim().length`.
          const obj = unwrap(node.object);
          if (obj.type === "MemberExpression" || obj.type === "CallExpression") {
            check(obj, depth + 1);
          }
          return;
        }
        case "Identifier": {
          if (isProcessEnvName(node)) {
            context.report({ node, messageId: "processEnv" });
            return;
          }
          const init = initOf(node);
          if (init) {
            check(init, depth + 1);
            return;
          }
          const env = destructuredEnvOf(node, depth);
          if (env?.kind === "env") {
            context.report({ node, messageId: "processEnv" });
          } else if (env?.kind === "prop" && isSecretEnvName(env.name)) {
            context.report({ node, messageId: "envSecret", data: { name: env.name } });
          }
          return;
        }
        case "TemplateLiteral":
          for (const e of node.expressions) check(e, depth + 1);
          return;
        case "ArrayExpression":
          for (const e of node.elements) check(e?.type === "SpreadElement" ? e.argument : e, depth + 1);
          return;
        case "SpreadElement":
          check(node.argument, depth + 1);
          return;
        case "ConditionalExpression":
          check(node.consequent, depth + 1);
          check(node.alternate, depth + 1);
          return;
        case "LogicalExpression":
        case "BinaryExpression":
          check(node.left, depth + 1);
          check(node.right, depth + 1);
          return;
        case "AwaitExpression":
          check(node.argument, depth + 1);
          return;
        case "CallExpression": {
          const c = unwrap(node.callee);
          const cObj = c.type === "MemberExpression" ? unwrap(c.object) : null;
          const fn =
            c.type === "Identifier"
              ? c.name
              : c.type === "MemberExpression" && cObj?.type === "Identifier"
                ? `${cObj.name}.${propName(c.property, c.computed) ?? ""}`
                : "";
          if (
            fn === "JSON.stringify" ||
            fn === "String" ||
            fn === "Object.assign" ||
            fn === "Object.entries" ||
            fn === "Object.values" ||
            fn === "Buffer.from"
          ) {
            for (const a of node.arguments) check(a, depth + 1);
            return;
          }
          // A method of a value returns (a part of) that value: `process.env.STRIPE_KEY.trim()`,
          // `key.toString()`. A method of process.env itself (`hasOwnProperty`) is not its value.
          if (c.type === "MemberExpression" && c.object.type !== "Super" && !isEnvObject(c.object)) {
            check(c.object, depth + 1);
          }
          return;
        }
        default:
          return;
      }
    };

    return {
      ImportDeclaration(node) {
        if (node.source.value !== "@ruum/log") return;
        for (const s of node.specifiers) {
          if (s.type === "ImportDefaultSpecifier") loggers.add(s.local.name);
          else if (s.type === "ImportNamespaceSpecifier") namespaces.add(s.local.name);
          else {
            const imported = s.imported.type === "Identifier" ? s.imported.name : String(s.imported.value);
            if (imported === "log" || imported === "default") loggers.add(s.local.name);
            if (imported === "createLogger") factories.add(s.local.name);
          }
        }
      },
      VariableDeclarator(node) {
        if (node.id.type === "Identifier" && node.init && (isFactoryCall(node.init) || isLogger(node.init))) {
          loggers.add(node.id.name);
        }
      },
      CallExpression(node) {
        // createLogger({ fields }) and logger.child(fields) carry fields too.
        if (isFactoryCall(node)) {
          for (const a of node.arguments) check(a, 0);
          return;
        }
        const c = unwrap(node.callee);
        if (c.type !== "MemberExpression") return;
        const method = propName(c.property, c.computed);
        if (method === null) return;
        const obj = unwrap(c.object);
        const isConsole = isIdent(obj, "console") && CONSOLE_METHODS.has(method);
        const isRuum = LOG_METHODS.has(method) && isLogger(obj);
        if (!isConsole && !isRuum) return;
        for (const a of node.arguments) check(a, 0);
      },
    };
  },
};

export default rule;
