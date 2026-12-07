#!/usr/bin/env node
// Deterministic builder for the Ruum browser telemetry script (card G-2).
// Usage:
//   node crates/ruum-gateway/browser/build.mjs          # writes dist/script.js
//   node crates/ruum-gateway/browser/build.mjs --check  # verifies dist/script.js matches src/script.js
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const dir = path.dirname(fileURLToPath(import.meta.url))
const srcPath = path.join(dir, 'src', 'script.js')
const distPath = path.join(dir, 'dist', 'script.js')
const BANNER =
  '// Built from crates/ruum-gateway/browser/src/script.js by build.mjs. Do not edit by hand.\n'

const src = fs.readFileSync(srcPath, 'utf8').replace(/\r\n/g, '\n')
const built = BANNER + src

if (process.argv.includes('--check')) {
  const current = fs.existsSync(distPath) ? fs.readFileSync(distPath, 'utf8') : ''
  if (current !== built) {
    console.error('crates/ruum-gateway/browser/dist/script.js is out of date; run node crates/ruum-gateway/browser/build.mjs')
    process.exit(1)
  }
  console.log('browser script build is up to date')
} else {
  fs.mkdirSync(path.dirname(distPath), { recursive: true })
  fs.writeFileSync(distPath, built, 'utf8')
  console.log(`wrote ${distPath} (${Buffer.byteLength(built, 'utf8')} bytes)`)
}
