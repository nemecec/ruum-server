# shellcheck shell=bash
# shellcheck disable=SC2034 # the checks that source this file read APP_*
# Calls of the test apps on staging that tell "no place" and "not yet" from a fault (card OPS-12).
# Sourced by the checks in ops/ (runtime-api-check.sh, egress-check.sh, jobs-check.sh, smoke-apps.sh); it
# runs nothing by itself. Works with the bash of a Mac.
#
# A space runs only some apps at once (RUUM_WORKSPACE_MAX_SANDBOXES, 4 on staging). An app that nobody
# calls sleeps after 15 minutes, and its place is free when the platform has seen that. At the release of
# run 46 the checks woke one test app after the other, the last one got "503 the called app is busy", and
# the check called that a fault. So:
# - busy: a 503 with the platform's own text that the space has no place. The check waits until a place is
#   free, at most APP_BUSY_WAIT seconds. Then it says BLOCKED with the reason and prints no success line:
#   it could not look. (The internal gateway has one text for two reasons; the other one is a space over
#   its usage cap, which no wait ends.)
# - any other answer that the check cannot use: the first call to a sleeping app after a rollout can fail
#   once. The check asks again, at most APP_RETRY_WAIT seconds, and a NOTE says so with the first answer.
# Only a status and one of the fixed texts below are printed, never what an app answered. An answer counts only
# when curl got all of it: a page that stops in the middle, or after its time, has a status and maybe the
# text that a check looks for, but it is no answer (review of OPS-12).

APP_BUSY_WAIT="${RUUM_APP_BUSY_WAIT:-1320}"
APP_RETRY_WAIT="${RUUM_APP_RETRY_WAIT:-120}"
APP_POLL="${RUUM_APP_POLL:-15}"
for app_v in "$APP_BUSY_WAIT" "$APP_RETRY_WAIT" "$APP_POLL"; do
  [[ "$app_v" =~ ^[0-9]{1,5}$ ]] || { echo "RUUM_APP_BUSY_WAIT, RUUM_APP_RETRY_WAIT and RUUM_APP_POLL must be numbers" >&2; exit 64; }
done
APP_CURL=() # more options for curl (smoke-apps.sh: -k with an untrusted test CA)
APP_CODE="" APP_BODY=""
APP_BUSY_WHY="its space runs as many apps as it may at the same time (or, for a call from another app, is over its usage cap)"

# app_say TEXT: prints one line, whatever is in the text: a value of an app may hold line breaks, and
# release.sh takes a line of its own as the word of a check (review of OPS-12).
app_say() {
  local text="$*"
  printf '%s\n' "${text//[[:cntrl:]]/ }"
}

# app_whole ARGUMENTS...: curl with these arguments, at most 3 times, until it gets a whole answer. Prints the
# output of that call only; else prints nothing and gives curl's exit status. Only for calls that can be
# sent again.
app_whole() {
  local out rc=0 try
  for try in 1 2 3; do
    [[ $try == 1 ]] || sleep "$APP_POLL"
    rc=0
    out="$(curl -s ${APP_CURL[@]+"${APP_CURL[@]}"} "$@" 2>/dev/null)" || rc=$?
    [[ $rc != 0 ]] || { printf '%s' "$out"; return 0; }
  done
  return "$rc"
}

# app_call SECONDS URL: one GET. Puts the HTTP status (000: no whole answer) and the body into APP_CODE,
# APP_BODY.
app_call() {
  local out
  out="$(curl -s ${APP_CURL[@]+"${APP_CURL[@]}"} --max-time "$1" -w '\n%{http_code}' "$2" 2>/dev/null)" || out=$'\n000'
  APP_CODE="${out##*$'\n'}" APP_BODY="${out%$'\n'*}"
  [[ "$APP_CODE" =~ ^[0-9]{3}$ ]] || APP_CODE=000 APP_BODY=""
}

# app_state CODE BODY: "busy", "starting" or "other". Only the platform's whole answer counts, never a part
# of a body: the gateway's page, or the error object of the runtime API. An app that answers one of
# these texts among others has a fault of its own. (An app could copy a whole answer. While it does, the check waits, then says
# BLOCKED and stops the release; when it answers right later, the NOTE says that it was asked again, as for
# any first call that fails. The test apps do not hold the texts: tests/app-call.sh.) The texts: over_limit and starting in
# crates/ruum-gateway/src/pages.rs, OverLimit and Starting in crates/ruum-runtime-api/src/internal.rs
# (tests/app-call.sh holds them equal).
app_state() {
  local text=""
  [[ "$1" == 503 ]] || { echo other; return; }
  if [[ "$2" == '<!doctype html><meta charset="utf-8"><title>503</title><p>'*'</p>' ]]; then text="${2#*<p>}" text="${text%</p>}"
  else text="$(jq -r 'select(type == "object" and keys == ["error"]) | select(.error | type == "object" and keys == ["code", "hint", "message"] and .code == "unavailable" and .hint == null) | .error.message' <<<"$2" 2>/dev/null)" || text=""; fi
  case "$text" in
    "This app cannot start right now: its space runs the most apps it can at the same time. Try again in a few minutes." | "the called app is busy; try again") echo busy ;;
    "This app is starting. Try again in a moment." | "the called app is starting; try again") echo starting ;;
    *) echo other ;;
  esac
}

# app_busy_note URL: says once that the check waits for a place.
app_busy_note() { printf 'NOTE app call: %s has no place: %s; waiting at most %s s until an idle app sleeps\n' "$1" "$APP_BUSY_WHY" "$APP_BUSY_WAIT"; }

# app_ask SECONDS URL JUDGE: asks until the answer can be used. JUDGE is a function that looks at APP_CODE
# and APP_BODY and prints "ok" (the check can use this answer, good or bad), "busy", "starting" or "other".
# Exit 0: ok, the answer is in APP_CODE and APP_BODY; 1: no answer that can be used; 3: still busy after
# APP_BUSY_WAIT seconds. Prints a NOTE when it asked more than once.
app_ask() {
  local url="$2" judge="$3" began now state first="" tries=0 waits=0 odd_since=""
  began="$(date +%s)"
  while :; do
    app_call "$1" "$url"
    tries=$((tries + 1)) now="$(date +%s)" state="$("$judge")"
    if [[ "$state" == ok ]]; then
      [[ $tries == 1 ]] || printf 'NOTE app call: %s was asked %s times in %s s before it gave an answer to check; its first answer: %s\n' "$url" "$tries" "$((now - began))" "$first"
      return 0
    fi
    [[ -n "$first" ]] || first="$(app_said "$state")"
    if [[ "$state" == busy ]]; then
      odd_since=""
      ((now - began < APP_BUSY_WAIT)) || return 3
      [[ $waits != 0 ]] || app_busy_note "$url"
      waits=1
    else
      odd_since="${odd_since:-$now}"
      ((now - odd_since < APP_RETRY_WAIT && now - began < APP_BUSY_WAIT + APP_RETRY_WAIT)) || return 1
    fi
    sleep "$APP_POLL"
  done
}

# app_said STATE: the last answer in fixed words.
app_said() {
  case "$1" in
    busy) printf 'HTTP %s, no place in its space' "$APP_CODE" ;;
    starting) printf 'HTTP %s, still starting' "$APP_CODE" ;;
    *) printf 'HTTP %s without the expected content' "$APP_CODE" ;;
  esac
}
