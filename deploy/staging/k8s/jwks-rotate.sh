#!/usr/bin/env bash
# The key set to publish for one of the runtime API's key sets (card RT-SEC, backlog T-276), and
# whether a key rotation runs:
#
#   k8s/jwks-rotate.sh <new jwks> <live jwks or empty> <signing jwks or empty> [keep]
#
# - <new jwks>: the set of the key that signs after this platform step (k8s/ed25519-jwks.sh of
#   the seed in the settings), one key.
# - <live jwks>: the set in the ConfigMap ruum/ruum-runtime-api-jwks now (empty: none yet).
# - <signing jwks>: the set of the key that signs now (k8s/ed25519-jwks.sh of the seed in the
#   live Secret; empty: no Secret yet, a first install).
# - keep: the signers changed their key less than a token's life ago, so tokens of every live key
#   may still be valid: no live key is dropped (k8s/apply.sh signers_settled). At most 4 keys: a
#   rotation that would need more is refused (wait 20 minutes, then run it again).
# All are public values (no seed). Prints one JSON line:
#   {"jwks": <the set to publish>, "rotating": true|false, "kid": "<the new key's kid>"}
# - No rotation (the new key signs already, or a first install): the new key and at most one
#   other key of the live set (the key of the last rotation: its tokens still pass until they
#   expire).
# - A rotation (another key signs now): the new key and the key that signs now, nothing older (without keep).
#   k8s/apply.sh publishes this set first, waits until every runtime API and core process logged the new
#   kid ("the key sets are loaded", crates/ruum-runtime-api/src/keys.rs), and only then gives the
#   signers the new key: the new key is accepted before it signs (tests/run.sh checks the order).
# Exits non-zero on a new set that does not hold exactly one key, and on any set (not empty) that is
# not a list of Ed25519 public keys.
set -euo pipefail
new="${1:?the new key set}"
live="${2-}"
signing="${3-}"
keep="${4-}"
[[ -z "$keep" || "$keep" == keep ]] || { echo "jwks-rotate: the fourth argument is keep or empty" >&2; exit 2; }
jq -nce --argjson new "$new" --arg live "$live" --arg signing "$signing" --arg keep "$keep" '
  def b64url: type == "string" and test("\\A[A-Za-z0-9_-]+\\z");
  def is_key: type == "object" and .kty == "OKP" and .crv == "Ed25519" and (.kid | b64url) and (.x | b64url) and (.x | length) == 43;
  # The keys of a set; an error when any part of it is odd (a dropped key would refuse good tokens).
  def checked: if type == "object" and (.keys | type) == "array" and (.keys | length) > 0 and all(.keys[]; is_key) then .keys else error("a key set is not a list of Ed25519 public keys") end;
  def keys_of($s): if $s == "" then [] else $s | fromjson | checked end;
  ($new | checked) as $n
  | if ($n | length) != 1 then error("the new key set must hold one key") else . end
  | $n[0] as $k
  | keys_of($live) as $l
  | keys_of($signing) as $s
  | (if ($s | length) == 0 then "" else $s[0].kid end) as $now
  | if $now == "" or $now == $k.kid then
      { jwks: { keys: ([$k] + ([$l[] | select(.kid != $k.kid)] | .[0:(if $keep == "" then 1 else 3 end)])) }, rotating: false, kid: $k.kid }
    else
      ([$k, $s[0]]
        + (if $keep == "" then [] else [$l[] | select(.kid != $k.kid and .kid != $now)] end)) as $all
      | if ($all | length) > 4 then error("too many keys whose tokens may still be valid; run the rotation again in 20 minutes") else . end
      | { jwks: { keys: $all }, rotating: true, kid: $k.kid }
    end
'
