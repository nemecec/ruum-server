#!/usr/bin/env bash
# The public key set (JWKS) of an Ed25519 seed (card RT-DEPLOY): the seed (32 bytes, base64url,
# with or without padding) comes on stdin, the JWKS goes to stdout. Only the public key leaves:
# the seed is in no argument, environment value or file. It stays in a shell variable of this
# script (not exported) and goes to openssl through a pipe (review of RT-DEPLOY, 4). The `kid`
# is the RFC 7638 thumbprint (SHA-256 of {"crv":"Ed25519","kty":"OKP","x":"..."}), as
# ruum_core::apps::workload_tokens::Ed25519Key and ruum-gateway compute it, so the runtime API
# finds the key a token names. k8s/apply.sh runs it for the workload key and the gateway's
# user-token key (the runtime API checks tokens with both; it holds no private key).
# tests/run.sh checks it with the test vector of RFC 8037 appendix A. Needs openssl (Ed25519)
# and base64.
set -euo pipefail
bin_to_b64url() { base64 | tr -d '\n=' | tr '+/' '-_'; }
# The seed as standard base64 with padding: 32 bytes are 43 base64url characters.
s="$(tr -d '\n\r =')"
[[ "$s" =~ ^[A-Za-z0-9_-]{43}$ ]] || { echo "ed25519-jwks: the seed is not 32 bytes of base64url" >&2; exit 1; }
# (Parameter expansion, not a here-string: bash may keep a here-string in a temporary file.)
s="${s//-/+}"; s="${s//_//}="
n="$(printf '%s' "$s" | base64 -d | wc -c | tr -d ' ')"
[[ "$n" == 32 ]] || { echo "ed25519-jwks: the seed is not 32 bytes" >&2; exit 1; }
# PKCS#8 v1 header of an Ed25519 private key (RFC 8410), then the seed; openssl reads stdin.
x="$({ printf '\x30\x2e\x02\x01\x00\x30\x05\x06\x03\x2b\x65\x70\x04\x22\x04\x20'; printf '%s' "$s" | base64 -d; } |
  openssl pkey -inform DER -pubout -outform DER 2>/dev/null | tail -c 32 | bin_to_b64url)" || x=""
unset s
[[ "$x" =~ ^[A-Za-z0-9_-]{43}$ ]] || { echo "ed25519-jwks: openssl could not derive the public key" >&2; exit 1; }
kid="$(printf '{"crv":"Ed25519","kty":"OKP","x":"%s"}' "$x" | openssl dgst -sha256 -binary | bin_to_b64url)"
printf '{"keys":[{"kty":"OKP","crv":"Ed25519","x":"%s","kid":"%s","use":"sig","alg":"EdDSA"}]}\n' "$x" "$kid"
