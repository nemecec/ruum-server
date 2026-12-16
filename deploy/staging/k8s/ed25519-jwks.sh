#!/usr/bin/env bash
# The public key set (JWKS) of an Ed25519 seed (card RT-DEPLOY): the seed (32 bytes, base64url,
# with or without padding) comes on stdin, the JWKS goes to stdout. Only the public key leaves:
# the seed is in no argument, environment value or file. The `kid` is the RFC 7638 thumbprint
# (SHA-256 of {"crv":"Ed25519","kty":"OKP","x":"..."}), as ruum_core::apps::workload_tokens::
# Ed25519Key and ruum-gateway compute it, so the runtime API finds the key a token names.
# k8s/apply.sh runs it for the workload key and the gateway's user-token key (the runtime API
# checks tokens with both; it holds no private key). tests/run.sh checks it with the test vector
# of RFC 8037 appendix A. Needs openssl (Ed25519) and base64.
set -euo pipefail
b64url_to_bin() { local s; s="$(tr -d '\n\r =' | tr -- '-_' '+/')"; while (( ${#s} % 4 )); do s+="="; done; printf '%s' "$s" | base64 -d; }
bin_to_b64url() { base64 | tr -d '\n=' | tr '+/' '-_'; }
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
chmod 700 "$tmp"
b64url_to_bin >"$tmp/seed"
[[ "$(wc -c <"$tmp/seed" | tr -d ' ')" == 32 ]] || { echo "ed25519-jwks: the seed is not 32 bytes" >&2; exit 1; }
# PKCS#8 v1 header of an Ed25519 private key (RFC 8410), then the seed.
{ printf '\x30\x2e\x02\x01\x00\x30\x05\x06\x03\x2b\x65\x70\x04\x22\x04\x20'; cat "$tmp/seed"; } >"$tmp/key.der"
openssl pkey -inform DER -in "$tmp/key.der" -pubout -outform DER 2>/dev/null | tail -c 32 >"$tmp/pub"
[[ "$(wc -c <"$tmp/pub" | tr -d ' ')" == 32 ]] || { echo "ed25519-jwks: openssl could not derive the public key" >&2; exit 1; }
x="$(bin_to_b64url <"$tmp/pub")"
kid="$(printf '{"crv":"Ed25519","kty":"OKP","x":"%s"}' "$x" | openssl dgst -sha256 -binary | bin_to_b64url)"
printf '{"keys":[{"kty":"OKP","crv":"Ed25519","x":"%s","kid":"%s","use":"sig","alg":"EdDSA"}]}\n' "$x" "$kid"
