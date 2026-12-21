#!/usr/bin/env bash
# The key set to publish for one of the runtime API's key sets (card RT-SEC, backlog T-276), and
# whether a key rotation runs:
#
#   k8s/jwks-rotate.sh <new jwks> <live jwks or empty> <signing jwks or empty>
#
# - <new jwks>: the set of the key that signs after this platform step (k8s/ed25519-jwks.sh of
#   the seed in the settings), one key.
# - <live jwks>: the set in the ConfigMap ruum/ruum-runtime-api-jwks now (empty: none yet).
# - <signing jwks>: the set of the key that signs now (k8s/ed25519-jwks.sh of the seed in the
#   live Secret; empty: no Secret yet, a first install).
# All are public values (no seed). Prints one JSON line:
#   {"jwks": <the set to publish>, "rotating": true|false, "kid": "<the new key's kid>"}
# - No rotation (the new key signs already, or a first install): the new key and at most one
#   other key of the live set (the key of the last rotation: its tokens still pass until they
#   expire).
# - A rotation (another key signs now): the new key and the key that signs now, nothing older.
#   k8s/apply.sh publishes this set first, waits until every runtime API process logged the new
#   kid ("the key sets are loaded", crates/ruum-runtime-api/src/keys.rs), and only then gives the
#   signers the new key: the new key is accepted before it signs (tests/run.sh checks the order).
# Exits non-zero on a new set that does not hold exactly one key with a kid.
set -euo pipefail
new="${1:?the new key set}"
live="${2-}"
signing="${3-}"
jq -nce --argjson new "$new" --arg live "$live" --arg signing "$signing" '
  def keys_of($s): if $s == "" then [] else ($s | fromjson | .keys // []) | map(select(type == "object" and (.kid | type) == "string" and .kid != "")) end;
  ($new.keys // []) as $n
  | if ($n | length) != 1 or ($n[0].kid | type) != "string" or $n[0].kid == "" then error("the new key set must hold one key with a kid") else . end
  | $n[0] as $k
  | keys_of($live) as $l
  | keys_of($signing) as $s
  | (if ($s | length) == 0 then "" else $s[0].kid end) as $now
  | if $now == "" or $now == $k.kid then
      { jwks: { keys: ([$k] + ([$l[] | select(.kid != $k.kid)] | .[0:1])) }, rotating: false, kid: $k.kid }
    else
      { jwks: { keys: [$k, ([$l[] | select(.kid == $now)] + $s | .[0])] }, rotating: true, kid: $k.kid }
    end
'
