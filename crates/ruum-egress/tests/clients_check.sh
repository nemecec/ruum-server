#!/usr/bin/env bash
# Real clients with a pod's credential (card EGRESS-1), on the build server (Docker, runsc and the
# internet; not part of `cargo test`): the built proxy with its TLS control listener, and the
# staging test app deploy/staging/testapps/node22-egress in containers.
#
#   crates/ruum-egress/tests/clients_check.sh
#
# 1. `npm ci` installs the app's dependency with HTTPS_PROXY=http://ruum:<credential>@..., with the
#    package registry as the only allowed host; without the credential it fails. The program of
#    the check build (crates/ruum-runtime src/builder/check.rs) gets the answers it wants.
# 2. The app under runsc: its GET /egress answers as deploy/staging/ops/egress-check.sh wants, and
#    the JavaScript of that check finds the credential in the app's process from a `docker exec`
#    (as `kubectl exec` does), with the answers the check wants.
# 3. Another container with the app's credential gets `unknown_source`.
#
# Its containers and network carry the label ruum.test=egress1 and go at the end.
set -euo pipefail
root="$(cd "$(dirname "$0")/../../.." && pwd)"
NODE_IMAGE="${NODE_IMAGE:-node:22-bookworm-slim}"
tmp="$(mktemp -d)"
net="egress1-$$"
pid=""
failed=0
cleanup() {
  [[ -z "$pid" ]] || kill "$pid" 2>/dev/null || true
  docker ps -aq --filter label=ruum.test=egress1 --filter "network=$net" | xargs -r docker rm -f >/dev/null 2>&1 || true
  docker network rm "$net" >/dev/null 2>&1 || true
  docker run --rm -v "$tmp:/t" "$NODE_IMAGE" rm -rf /t/app >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT
check() { if [[ "$2" == "$3" ]]; then echo "PASS $1"; else echo "FAIL $1: got '$2', want '$3'"; failed=1; fi; }

cargo build -q -p ruum-egress --manifest-path "$root/Cargo.toml"
bash "$root/deploy/staging/egress-control-certs.sh" "$tmp"
token="$(openssl rand -hex 24)"
printf '%s' "$token" >"$tmp/token"
port=$((20000 + RANDOM % 5000)) control=$((26000 + RANDOM % 5000))
docker network create --label ruum.test=egress1 "$net" >/dev/null
gw="$(docker network inspect "$net" -f '{{(index .IPAM.Config 0).Gateway}}')"
env -i RUUM_EGRESS_LISTEN="$gw:$port" RUUM_EGRESS_CONTROL="tls://127.0.0.1:$control" \
  RUUM_EGRESS_CONTROL_TOKEN_FILE="$tmp/token" RUUM_EGRESS_CONTROL_CERT_FILE="$tmp/proxy.pem" \
  RUUM_EGRESS_CONTROL_KEY_FILE="$tmp/proxy.pem" RUUM_EGRESS_CONTROL_CLIENT_CA_FILE="$tmp/ca.pem" \
  EGRESS_DENY=10.0.0.0/8 "${CARGO_TARGET_DIR:-$root/target}/debug/ruum-egress" 2>"$tmp/proxy.log" &
pid=$!
sleep 1
# register ID ADDRESS CREDENTIAL ALLOW-JSON: as ruum-server does.
register() {
  curl -sS -o /dev/null -w '%{http_code}' --cacert "$tmp/ca.pem" --cert "$tmp/client.pem" \
    --resolve "ruum-egress-control:$control:127.0.0.1" -H "Authorization: Bearer $token" -H 'Content-Type: application/json' \
    -X PUT "https://ruum-egress-control:$control/v1/networks/$1" -d '{"subnet":"'"$2"'/32","allow":'"$4"',"lease_secs":600,
      "credential_sha256":"'"$(printf '%s' "$3" | sha256sum | cut -d' ' -f1)"'",
      "identity":{"tenant":"0190f0e2-0000-7000-8000-000000000001","app":"0190f0e2-0000-7000-8000-000000000002","deployment":"0190f0e2-0000-7000-8000-000000000003","environment":"live"}}'
}
start() { # start NAME [docker options...] -- COMMAND...: a container that waits; prints its address
  local name="$1" opts=()
  shift
  while [[ "$1" != -- ]]; do opts+=("$1"); shift; done
  shift
  docker run -d --name "$net-$name" --label ruum.test=egress1 --network "$net" --add-host "ruum-egress:$gw" \
    -v "$tmp/app:/app" -w /app "${opts[@]}" "$NODE_IMAGE" "$@" >/dev/null
  docker inspect "$net-$name" -f "{{(index .NetworkSettings.Networks \"$net\").IPAddress}}"
}
cp -r "$root/deploy/staging/testapps/node22-egress" "$tmp/app"
chmod -R a+rwX "$tmp/app"

build_cred="$(openssl rand -hex 32)"
b="$(start build -- sleep 600)"
check "the build is registered over TLS" "$(register build "$b" "$build_cred" '["registry.npmjs.org"]')" 204
npm_ci() { docker exec -e "HTTPS_PROXY=http://$1ruum-egress:$port" -e npm_config_cache=/tmp/npm -e npm_config_fetch_retries=0 "$net-build" npm ci --no-audit --no-fund >"$tmp/npm.log" 2>&1 && echo yes || echo no; }
check "npm ci without the credential fails" "$(npm_ci '')" no
check "npm ci with the credential works" "$(npm_ci "ruum:$build_cred@")" yes
[[ -d "$tmp/app/node_modules/ms" ]] || { cat "$tmp/npm.log"; failed=1; }

# The program of the release's check build (ruum-server build-check) beside that dependency.
sed -n '/^const CHECK: &str = r#"/,/^"#;/p' "$root/crates/ruum-runtime/src/builder/check.rs" |
  sed -e '1s/^const CHECK: &str = r#"//' -e '$d' >"$tmp/app/check.js"
chmod a+r "$tmp/app/check.js"
# It runs as in a build: behind the relay of the build program, which keeps the credential.
relay="$(sed -n '/^function relay(proxy) {/,/^}/p' "$root/crates/ruum-runtime/src/builder/kube.rs")"
docker exec "$net-build" node -e "const http=require('http'),net=require('net');$relay
relay('http://ruum:$build_cred@ruum-egress:$port').then((u)=>{process.env.HTTPS_PROXY=u;process.env.RUUM_BUILD_EGRESS='ruum-egress:$port';
require('child_process').spawn('node',['check.js'],{stdio:'inherit'}).on('close',(c)=>process.exit(c));})"
# "direct open": this Docker network has the internet, so the probe can tell open from closed.
check "the check build's answers" "$(paste -sd';' "$tmp/app/check.txt")" "dependency works;registry 200 -;undeclared 403 allow;metadata 403 allow;anonymous 407 credential;direct open;credential hidden"

# The app: its process has the credential, the container's own environment has not.
app_cred="$(openssl rand -hex 32)"
a="$(start app --runtime runsc --user 10001 -- sh -c "sleep 3; HTTPS_PROXY=http://ruum:$app_cred@ruum-egress:$port NODE_USE_ENV_PROXY=1 exec node server.js")"
check "the app is registered" "$(register app "$a" "$app_cred" '["registry.npmjs.org"]')" 204
sleep 6
page="$(docker exec "$net-app" node -e 'fetch("http://127.0.0.1:8080/egress").then(r=>r.text()).then(console.log)')"
want='{"app":"ruum-node22-egress","dependency":true,"fetch":{"status":200},"declared":{"status":200},"undeclared":{"status":403,"deny":"allow"},"metadata":{"status":403,"deny":"allow"}}'
check "the test app reaches its declared host only" "$page" "$want"
js="$(sed -n "s/^JS_CRED='\(.*\)'\$/\1/p" "$root/deploy/staging/ops/egress-check.sh")"
connect="$(sed -n "s/^JS_CONNECT='\(.*\)'\$/\1/p" "$root/deploy/staging/ops/egress-check.sh")"
register app "$a" "$app_cred" null >/dev/null
got="$(docker exec "$net-app" node -e "$js;$connect" "$gw" "$port" own=registry.npmjs.org:443 none=registry.npmjs.org:443=none \
  metadata=169.254.169.254:443 server=10.244.1.7:443 name=kubernetes.default.svc.cluster.local:443 port=registry.npmjs.org:22 | paste -sd';')"
check "the staging check's probes" "$got" "own 200 -;none 407 credential;metadata 403 address;server 403 address;name 403 address;port 403 port"
start other -- sleep 600 >/dev/null
got="$(docker exec "$net-app" node -e "$js;process.stdout.write(c)" |
  docker exec -i "$net-other" node -e "const c=require(\"fs\").readFileSync(0,\"utf8\").trim();$connect" "$gw" "$port" copied=registry.npmjs.org:443)"
check "another container with the app's credential" "$got" "copied 403 unknown_source"
if grep -qF -e "$app_cred" -e "$build_cred" -e "$token" "$tmp/proxy.log"; then echo "FAIL the proxy's log holds a credential"; failed=1; else echo "PASS the proxy's log holds no credential"; fi
exit "$failed"
