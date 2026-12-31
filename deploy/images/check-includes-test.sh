#!/usr/bin/env bash
# Tests of deploy/images/check-includes.py (card OPS-7) on a small fixture workspace in a
# temporary folder: it accepts a good tree, skips test-only code, comments and dev-dependencies,
# and refuses each gap (a folder that no COPY brings, a .dockerignore entry, a read of a
# build-dependency, a read that is not a plain literal, a missing file, a COPY to another place).
#
#   deploy/images/check-includes-test.sh
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/check-includes.py"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
fails=0
ok() { printf 'PASS  %s\n' "$1"; }
bad() { printf 'FAIL  %s\n' "$1"; fails=$((fails + 1)); }

# The fixture: app -> lib (path dependency through the workspace table), lib -> gen (a
# build-dependency), app -> devonly (a dev-dependency, never in the image build).
fixture() {
  rm -rf "$T/r"
  mkdir -p "$T/r"/{crates/app/src,crates/lib/src/sub,crates/gen/src,crates/devonly/src,data,assets,docs,img,.github/workflows}
  cd "$T/r"
  cat >Cargo.toml <<'EOF'
[workspace]
members = ["crates/*"]
[workspace.dependencies]
lib = { path = "crates/lib" }
EOF
  cat >crates/app/Cargo.toml <<'EOF'
[package]
name = "app"
[dependencies]
lib.workspace = true
[dev-dependencies]
devonly = { path = "../devonly" }
EOF
  cat >crates/lib/Cargo.toml <<'EOF'
[package]
name = "lib"
[build-dependencies]
gen = { path = "../gen" }
EOF
  printf '[package]\nname = "gen"\n' >crates/gen/Cargo.toml
  printf '[package]\nname = "devonly"\n' >crates/devonly/Cargo.toml
  echo '{}' >data/a.json
  echo 'x' >assets/b.txt
  echo 'doc' >docs/c.md
  echo 'gen' >img/g.txt
  cat >crates/app/src/main.rs <<'EOF'
const A: &str = include_str!("../../../data/a.json");
// include_str!("../../../docs/c.md") in a comment does not count.
/* nor include_bytes!("../../../docs/c.md") in a block comment */
const S: &str = "include_str!(\"../../../docs/c.md\") in a string does not count";
const R: &str = r#"include_str!("../../../docs/c.md") in a raw string neither"#;
fn main() {}
#[cfg(test)]
mod tests {
    const D: &str = include_str!("../../../docs/c.md");
    fn f() { let _ = '{'; }
}
const B: &[u8] = include_bytes!(
    "../../../assets/b.txt"
);
EOF
  cat >crates/lib/src/lib.rs <<'EOF'
#[cfg(test)]
mod tests;
#[cfg(test)]
mod sub;
#[cfg(all(test, unix))]
const T: &str = include_str!("../../../docs/c.md");
#[cfg(not(test))]
pub const N: &str = include_str!("../../../data/a.json");
EOF
  echo 'const D: &str = include_str!("../../../docs/c.md");' >crates/lib/src/tests.rs
  echo 'const D: &str = include_str!("../../../../docs/c.md");' >crates/lib/src/sub/mod.rs
  echo 'pub const G: &str = include_str!("../../../img/g.txt");' >crates/gen/src/lib.rs
  echo 'const D: &str = include_str!("../../../docs/c.md");' >crates/devonly/src/lib.rs
  printf 'target\ndocs\n' >.dockerignore
  cat >img.Dockerfile <<'EOF'
FROM rust:1 AS build
WORKDIR /src
# A comment line.
COPY Cargo.toml ./
COPY crates crates
COPY data data
COPY assets assets
COPY img img
RUN --mount=type=cache,target=/src/target \
    cargo build --release --locked -p app && \
    install -D target/release/app /out/app
FROM scratch
COPY --from=build /out/app /app
EOF
  cat >.github/workflows/images.yml <<'EOF'
jobs:
  build:
    strategy:
      matrix:
        include:
          - { image: app, file: img.Dockerfile }
    steps:
      - with:
          file: ${{ matrix.file }}
EOF
}

# expect NAME CODE PATTERN: runs the check in the fixture; it must exit with CODE and, when
# PATTERN is not empty, print a line matching it.
expect() {
  local name="$1" want="$2" pat="$3" rc=0 out
  out="$(python3 "$CHECK" --root "$T/r" 2>&1)" || rc=$?
  if [[ $rc != "$want" ]]; then
    bad "$name: exit $rc, wanted $want; output:"$'\n'"$out"
  elif [[ -n "$pat" ]] && ! grep -Eq -- "$pat" <<<"$out"; then
    bad "$name: no line matching $pat; output:"$'\n'"$out"
  else
    ok "$name"
  fi
}

fixture
expect "a good tree (test code, comments, strings and dev-dependencies skipped)" 0 '3 crates, 4 compile-time reads'

fixture
sed -i.bak '/^COPY assets assets$/d' img.Dockerfile
expect "a folder that no COPY brings (multi-line include_bytes!)" 1 '^FAIL  img\.Dockerfile \(stage build, crate app\): crates/app/src/main\.rs:12: reads assets/b\.txt, which no COPY'

fixture
sed -i.bak '/^COPY img img$/d' img.Dockerfile
expect "a read of a build-dependency" 1 'crate gen\): crates/gen/src/lib\.rs:1: reads img/g\.txt'

fixture
printf 'data\n' >>.dockerignore
expect "a .dockerignore entry" 1 'reads data/a\.json, which \.dockerignore leaves out'

fixture
printf '!data\n' >>.dockerignore
expect "a .dockerignore exception keeps the file" 0 ''

fixture
sed -i.bak 's|^COPY data data$|COPY data elsewhere|' img.Dockerfile
expect "a COPY to another place" 1 'reads data/a\.json, which no COPY of the stage puts at /src/data/a\.json'

fixture
sed -i.bak -e '/^COPY img img$/d' -e 's|^FROM scratch$|COPY img img\nFROM scratch|' img.Dockerfile
expect "a COPY after the build" 1 'reads img/g\.txt, which no COPY of the stage puts at /src/img/g\.txt before the build'

fixture
sed -i.bak 's|^FROM scratch$|WORKDIR /other\nRUN cargo build -p gen\nFROM scratch|' img.Dockerfile
expect "each build with its own WORKDIR" 1 'reads img/g\.txt, which no COPY of the stage puts at /other/img/g\.txt before the build'

fixture
echo 'pub const E: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/x"));' >>crates/lib/src/lib.rs
expect "an argument that is not a plain literal" 1 'not a plain string literal'

fixture
echo 'pub const M: &str = include_str!("../../../data/missing.json");' >>crates/lib/src/lib.rs
expect "a missing file" 1 'no such file in the repository \(data/missing\.json\)'

fixture
sed -i.bak 's/-p app/--workspace/' img.Dockerfile
expect "a cargo build without -p" 2 'without -p'

if [[ $fails != 0 ]]; then
  echo "check-includes-test: $fails failed" >&2
  exit 1
fi
echo "check-includes-test: all passed"
