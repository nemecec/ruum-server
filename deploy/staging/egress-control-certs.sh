#!/usr/bin/env bash
# The certificates of the egress proxy's control port (card EGRESS-1; crates/ruum-egress README
# "Control listener"): a certificate authority of its own, one certificate for the proxy and one
# for ruum-server. The authority's key is deleted here, so nobody can make a third certificate;
# new ones need a new authority (README "Internet for apps and builds").
#
#   deploy/staging/egress-control-certs.sh FOLDER
#
# Writes FOLDER/ca.pem (the authority), FOLDER/proxy.pem and FOLDER/client.pem (each a
# certificate and its key). Prints nothing. Used by secrets-init.sh and by the tests.
set -euo pipefail
out="${1:?usage: egress-control-certs.sh FOLDER}"
umask 077
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cat >"$work/c.cnf" <<'CNF'
[req]
distinguished_name = dn
prompt = no
[dn]
CN = ruum egress control
[ca]
basicConstraints = critical,CA:TRUE,pathlen:0
keyUsage = critical,keyCertSign
subjectKeyIdentifier = hash
[proxy]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = serverAuth
subjectAltName = DNS:ruum-egress-control
[client]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = clientAuth
subjectAltName = DNS:ruum-server
CNF
key() { openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1" 2>/dev/null; }
key "$work/ca.key"
openssl req -x509 -new -sha256 -days 3650 -config "$work/c.cnf" -extensions ca -key "$work/ca.key" -out "$work/ca.pem"
for n in proxy client; do
  key "$work/$n.key"
  openssl req -new -sha256 -config "$work/c.cnf" -key "$work/$n.key" -subj "/CN=ruum egress $n" -out "$work/$n.csr"
  openssl x509 -req -sha256 -days 3650 -in "$work/$n.csr" -CA "$work/ca.pem" -CAkey "$work/ca.key" \
    -set_serial "0x$(openssl rand -hex 8)" -extfile "$work/c.cnf" -extensions "$n" -out "$work/$n.crt" 2>/dev/null
  cat "$work/$n.crt" "$work/$n.key" >"$out/$n.pem"
done
cp "$work/ca.pem" "$out/ca.pem"
