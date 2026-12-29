#!/usr/bin/env bash
# Collects pg_dump 17 for the image of ruum-server (card DS-4), in a stage of its Dockerfile:
#
#   bash ruum-server-pg-dump.sh <out>
#
# <out> gets, at their places in the image: the program; the shared libraries that it needs, but for
# those that distroless/cc-debian12 has (BASE); and for each package that a file came from its licence
# (/usr/share/doc/<package>/copyright) and its record in /var/lib/dpkg/status.d, where distroless
# keeps its own packages. The scan of the image reads these records: without them it would not see
# a hole in one of the libraries.
set -euo pipefail
out="${1:?the folder to fill}"
program=/usr/lib/postgresql/17/bin/pg_dump
# The packages of the base image. A library of another one is copied.
BASE=" libc6 libssl3 libgcc-s1 libstdc++6 "

apt-get update -qq
# The fixes of Debian and PostgreSQL that came after the pinned image. A new major version is not
# possible: the package is postgresql-client-17.
apt-get upgrade -y -qq --no-install-recommends >/dev/null
[[ "$("$program" --version)" == "pg_dump (PostgreSQL) 17."* ]]

# The package that a file belongs to. The path in the list of files can be the one before the move of /lib
# to /usr/lib.
package_of() {
  local f
  for f in "$1" "$(realpath "$1")" "${1#/usr}" "/usr$1"; do
    dpkg-query -S "$f" 2>/dev/null | head -n1 | cut -d: -f1 | grep . && return
  done
  echo "no package has $1" >&2
  return 1
}

declare -A packages=()
copy() {
  local package
  package="$(package_of "$1")"
  [[ "$BASE" != *" $package "* ]] || return 0
  packages[$package]=1
  # The file under the name that the loader looks for.
  install -D -m "$(stat -Lc %a "$1")" "$(realpath "$1")" "$out$2"
}
copy "$program" "$program"
libraries="$(ldd "$program" | awk '$2 == "=>" { print $3 }')"
[[ -n "$libraries" && "$libraries" != *not* ]]
while read -r library; do
  copy "$library" "$(dirname "$(realpath "$library")")/$(basename "$library")"
done <<<"$libraries"

for package in "${!packages[@]}"; do
  install -D -m 0644 "/usr/share/doc/$package/copyright" "$out/usr/share/doc/$package/copyright"
  mkdir -p "$out/var/lib/dpkg/status.d"
  dpkg-query -s "$package" >"$out/var/lib/dpkg/status.d/$package"
done
printf '%s\n' "${!packages[@]}" | sort
du -sh "$out"
