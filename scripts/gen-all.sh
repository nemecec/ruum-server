#!/usr/bin/env bash
# Makes every committed file that is generated from contracts/ again (backlog M-188, M-39). Run it
# after a contract change and after a rebase that touched one of these files:
#
#   scripts/gen-all.sh            write the files
#   scripts/gen-all.sh --check    write them, and exit 1 when one of them was out of date
#   scripts/gen-all.sh --rust     also the two files that Rust tests write (needs cargo and
#                                 web/node_modules; on the build server, where web/node_modules is
#                                 not synced, run the tests directly with
#                                 RUUM_WRITE_GALLERY_REFERENCE=1 or RUUM_UPDATE_MATRIX=1 and get
#                                 the files back with run.sh <key> --fetch)
#   scripts/gen-all.sh --list     print the files
#
# Needs node and the web dependencies (web/node_modules: `npm ci` in web/, or a link to another
# checkout's). CI checks the same files one by one; this script finds all of them in one round.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
RUST_FILES=(gallery/reference/app-yaml.md crates/ruum-testkit/permission_matrix.md)
FILES=(web/src/api/schema.d.ts web/src/api/admin-schema.d.ts crates/ruum-api/src/principal_paths.json crates/ruum-mcp/src/tools.json)
case "${1:-}" in
  "" | --check) ;;
  --rust) FILES+=("${RUST_FILES[@]}") ;;
  --list) printf '%s\n' "${FILES[@]}" "${RUST_FILES[@]}"; exit 0 ;;
  *) echo "usage: scripts/gen-all.sh [--check | --rust | --list]" >&2; exit 64 ;;
esac
[[ -x web/node_modules/.bin/openapi-typescript ]] || { echo "gen-all: web/node_modules is missing (npm ci in web/)" >&2; exit 2; }
before="$(cat "${FILES[@]}" | cksum)"
old="$(for f in "${FILES[@]}"; do cksum "$f"; done)"
(cd web && npm run -s gen:api >/dev/null)
node crates/ruum-api/scripts/gen-principal-paths.mjs >/dev/null
node crates/ruum-mcp/scripts/gen-tools.mjs >/dev/null
if [[ "${1:-}" == --rust ]]; then
  RUUM_WRITE_GALLERY_REFERENCE=1 cargo test -q -p ruum-core --lib gallery_reference_is_current
  RUUM_UPDATE_MATRIX=1 cargo test -q -p ruum-testkit --test permissions
fi
if [[ "$(cat "${FILES[@]}" | cksum)" == "$before" ]]; then
  echo "gen-all: ${#FILES[@]} files are up to date"
  exit 0
fi
for f in "${FILES[@]}"; do grep -qxF "$(cksum "$f")" <<<"$old" || echo "gen-all: changed $f"; done
[[ "${1:-}" != --check ]] || { echo "gen-all: commit the changed files" >&2; exit 1; }
