// Static check for untrusted text shown without `shownName` or `revealHidden` (card NAMESHOW).
//
// In src/app/, src/pages/ (outside src/pages/databases/) and src/components/, every untrusted
// name, title, address or message that goes onto the screen (JSX children, text attributes,
// `t()`/`tr()` values, `toast()`, `setNotice()`, `Menu`/`Tabs` item labels, and `document.title`)
// must pass through `shownName()` or `revealHidden()`. Values sent to the server, edited in form
// controls (`value`, `initial`), copied (`CopyField`), or compared stay raw.
//
// Add `// shown-name-ignore: <reason>` on the line or the line before for an expression that is
// already safe and cannot be recognised statically.
//
// Run: node scripts/check-shown-names.mjs (part of `npm run lint`). Exit code 1 lists each break.
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import ts from 'typescript'

const web = path.dirname(path.dirname(fileURLToPath(import.meta.url)))

/** JSX attributes whose values are shown or read to people. */
const DISPLAY_PROPS = new Set([
  'title',
  'aria-label',
  'ariaLabel',
  'placeholder',
  'alt',
  'label',
  'hint',
  'message',
  'confirmLabel',
  'caption',
  'heading',
  'legend',
  'asideLabel',
  'rootPickLabel',
  'text',
  'note',
])

/** Property names that always hold untrusted text from a person, agent, app or space. */
const UNTRUSTED_PROPS = new Set([
  'display_name',
  'inviter_display_name',
  'on_behalf_of_display_name',
  'tenant_name',
  'email_masked',
  'used_by_name',
  'target_name',
  'app_name',
  'user_agent',
  'app_host',
  'issue_title',
  'suggestion_reason',
  'email',
])

/** Two-segment property suffixes (`*.node.name`, `*.content.title`, ...) that hold untrusted text. */
const UNTRUSTED_SUFFIXES = new Set([
  'node.name',
  'tenant.name',
  'content.title',
  'content.body',
  'folder.name',
])

/** Direct `<receiver>.<prop>` paths on well-known untrusted values. */
const UNTRUSTED_PAIRS = new Set([
  'tenant.name',
  'node.name',
  'folder.name',
  'space.name',
  'agent.name',
  'apiKey.name',
  'domain.host',
  'domain.error',
  'record.message',
  'record.route',
  'record.template',
  'tpl.name',
  'tpl.description',
  'full.description',
  'report.route',
  'report.browser',
  'report.screen',
  'ev.route',
  'ev.browser',
])

/** Methods that preserve untrusted characters instead of marking them. */
const PASSTHROUGH_METHODS = new Set(['trim', 'trimStart', 'trimEnd', 'slice', 'substring', 'join', 'replace', 'replaceAll', 'split'])

function walkFiles(dir, out = []) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name)
    if (e.isDirectory()) walkFiles(p, out)
    else out.push(p)
  }
  return out
}

const inside = (f, dirs) => dirs.some((d) => f === d || f.startsWith(d + path.sep))

function unwrap(node) {
  let cur = node
  while (cur && (ts.isParenthesizedExpression(cur) || ts.isAsExpression(cur) || ts.isNonNullExpression(cur))) {
    cur = cur.expression
  }
  return cur
}

function isUntrustedAccess(node) {
  if (!ts.isPropertyAccessExpression(node)) return false
  const prop = node.name.text
  if (UNTRUSTED_PROPS.has(prop)) return true
  const recv = unwrap(node.expression)
  if (ts.isPropertyAccessExpression(recv)) {
    if (UNTRUSTED_SUFFIXES.has(`${recv.name.text}.${prop}`)) return true
  }
  if (ts.isIdentifier(recv)) {
    if (UNTRUSTED_PAIRS.has(`${recv.text}.${prop}`)) return true
  }
  return false
}

/**
 * Returns raw untrusted property accesses reachable as direct display output of `node`.
 * Conditions of `?:` and the left side of `&&` are skipped; function calls are treated as
 * boundaries unless they are plain string transforms (`trim`, `slice`, `join`, `String`, ...).
 */
function rawUntrusted(node, out = []) {
  const cur = unwrap(node)
  if (!cur) return out
  if (isUntrustedAccess(cur)) {
    out.push(cur)
    return out
  }
  if (ts.isConditionalExpression(cur)) {
    rawUntrusted(cur.whenTrue, out)
    rawUntrusted(cur.whenFalse, out)
    return out
  }
  if (ts.isBinaryExpression(cur)) {
    const op = cur.operatorToken.kind
    if (op === ts.SyntaxKind.AmpersandAmpersandToken) {
      rawUntrusted(cur.right, out)
    } else if (op === ts.SyntaxKind.BarBarToken || op === ts.SyntaxKind.QuestionQuestionToken || op === ts.SyntaxKind.PlusToken) {
      rawUntrusted(cur.left, out)
      rawUntrusted(cur.right, out)
    }
    return out
  }
  if (ts.isTemplateExpression(cur)) {
    for (const span of cur.templateSpans) rawUntrusted(span.expression, out)
    return out
  }
  if (ts.isElementAccessExpression(cur)) {
    rawUntrusted(cur.expression, out)
    return out
  }
  if (ts.isCallExpression(cur)) {
    if (ts.isIdentifier(cur.expression) && cur.expression.text === 'String' && cur.arguments.length > 0) {
      rawUntrusted(cur.arguments[0], out)
      return out
    }
    if (ts.isPropertyAccessExpression(cur.expression) && PASSTHROUGH_METHODS.has(cur.expression.name.text)) {
      rawUntrusted(cur.expression.expression, out)
      return out
    }
  }
  return out
}

/** Checks one TypeScript/TSX source string and returns a list of problem messages. */
export function checkSource(filePath, text) {
  const sf = ts.createSourceFile(filePath, text, ts.ScriptTarget.Latest, true, filePath.endsWith('.tsx') ? ts.ScriptKind.TSX : ts.ScriptKind.TS)
  const lines = text.split('\n')
  const problems = []
  const reported = new Set()

  const report = (expr, where) => {
    const pos = expr.getStart(sf)
    if (reported.has(pos)) return
    const line = sf.getLineAndCharacterOfPosition(pos).line
    if (/shown-name-ignore/.test(lines[line] ?? '') || /shown-name-ignore/.test(lines[line - 1] ?? '')) return
    reported.add(pos)
    problems.push(`${filePath}:${line + 1}: ${expr.getText(sf)} shown raw ${where} (wrap with shownName() or revealHidden())`)
  }

  const checkExpr = (expr, where) => {
    for (const hit of rawUntrusted(expr)) report(hit, where)
  }

  const checkMenuItems = (node) => {
    if (ts.isPropertyAssignment(node)) {
      const key = node.name.getText(sf).replace(/['"]/g, '')
      if (key === 'label' || key === 'hint') checkExpr(node.initializer, `in menu item ${key}`)
    }
    ts.forEachChild(node, checkMenuItems)
  }

  const visit = (node) => {
    // 1. JSX expression children: <El>{expr}</El>
    if (ts.isJsxExpression(node) && node.expression && node.parent && (ts.isJsxElement(node.parent) || ts.isJsxFragment(node.parent))) {
      checkExpr(node.expression, 'as a JSX child')
    }

    // 2. Display JSX attributes: title, aria-label, ariaLabel, placeholder, alt, label, ...
    if (ts.isJsxAttribute(node) && node.initializer && ts.isJsxExpression(node.initializer) && node.initializer.expression) {
      const attr = node.name.getText(sf)
      const el = node.parent?.parent
      const tag = el && (ts.isJsxOpeningElement(el) || ts.isJsxSelfClosingElement(el)) ? el.tagName.getText(sf) : ''
      if (DISPLAY_PROPS.has(attr) && !(tag === 'UntrustedText' && attr === 'text')) {
        checkExpr(node.initializer.expression, `in prop ${attr}`)
      }
      if (attr === 'items' && (tag === 'Menu' || tag === 'Tabs')) {
        checkMenuItems(node.initializer.expression)
      }
    }

    // 3. t(key, { ... }) and tr(key, { ... }) interpolation values
    if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && (node.expression.text === 't' || node.expression.text === 'tr')) {
      const values = node.arguments[1]
      if (values && ts.isObjectLiteralExpression(values)) {
        for (const prop of values.properties) {
          if (ts.isPropertyAssignment(prop)) {
            checkExpr(prop.initializer, `in ${node.expression.text}() value ${prop.name.getText(sf)}`)
          }
        }
      }
    }

    // 4. toast(expr) and setNotice(expr)
    if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && (node.expression.text === 'toast' || node.expression.text === 'setNotice')) {
      if (node.arguments[0]) checkExpr(node.arguments[0], `in ${node.expression.text}()`)
    }

    // 5. document.title = expr
    if (
      ts.isBinaryExpression(node) &&
      node.operatorToken.kind === ts.SyntaxKind.EqualsToken &&
      ts.isPropertyAccessExpression(node.left) &&
      ts.isIdentifier(node.left.expression) &&
      node.left.expression.text === 'document' &&
      node.left.name.text === 'title'
    ) {
      checkExpr(node.right, 'in document.title')
    }

    ts.forEachChild(node, visit)
  }

  visit(sf)
  return problems
}

/** Checks every screen source file under web/src/ (excluding web/src/pages/databases/). */
export function checkShownNames(root = web) {
  const rootSrc = path.join(root, 'src')
  const dirs = ['app', 'pages', 'components'].map((d) => path.join(rootSrc, d))
  const excluded = [path.join(rootSrc, 'pages', 'databases')]
  const problems = []
  for (const f of walkFiles(rootSrc)) {
    if (!/\.tsx?$/.test(f) || /\.(stories|test)\.tsx?$/.test(f) || f.endsWith('.d.ts')) continue
    if (!inside(f, dirs) || inside(f, excluded)) continue
    const rel = path.relative(root, f)
    problems.push(...checkSource(rel, fs.readFileSync(f, 'utf8')))
  }
  return problems
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const problems = checkShownNames()
  if (problems.length) {
    console.error(problems.join('\n'))
    console.error(`\n${problems.length} raw untrusted display(s) found. Wrap displayed text with shownName() or revealHidden().`)
    process.exit(1)
  }
  console.log('shown names check: ok')
}
