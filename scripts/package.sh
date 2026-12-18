#!/bin/sh
# Builds a locked release `ace`, inspects its dynamic dependencies, and writes a .tar.gz plus a
# SHA-256 checksum file into dist/ (gitignored).
#
# UNVERIFIED: written for Linux (x64/arm64) and macOS (arm64/x64) but never run natively. Only the
# Windows script, scripts/package.ps1, has been proven. The dependency check fails on any shared
# library it does not recognise, so a first run on a new platform is expected to need a review.
#
# Usage: scripts/package.sh [--skip-build] [target-triple]
set -eu

skip_build=0
target=""
for arg in "$@"; do
  case "$arg" in
    --skip-build) skip_build=1 ;;
    -*) echo "unknown option: $arg" >&2; exit 2 ;;
    *) target="$arg" ;;
  esac
done

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
out="${ACE_DIST_DIR:-$root/dist}"

host=$(rustc -vV | sed -n 's/^host: //p')
[ -n "$target" ] || target="$host"
version=$(cargo metadata --locked --no-deps --format-version 1 |
  sed -n 's/.*"name":"ace-cli","version":"\([^"]*\)".*/\1/p')
[ -n "$version" ] || { echo "could not read the ace-cli version from cargo metadata" >&2; exit 1; }
name="ace-$version-$target"

if [ "$skip_build" -eq 0 ]; then
  if [ "$target" = "$host" ]; then
    cargo build --release --locked -p ace-cli
  else
    cargo build --release --locked -p ace-cli --target "$target"
  fi
fi
if [ "$target" = "$host" ]; then release="$root/target/release"; else release="$root/target/$target/release"; fi
exe="$release/ace"
[ -f "$exe" ] || { echo "missing $exe" >&2; exit 1; }

# --- dynamic dependencies ------------------------------------------------------------------------
case "$target" in
  *-linux-*)
    deps=$(ldd "$exe" | awk '{print $1}' | grep -v '^linux-vdso' | sort -u)
    # System libraries every supported Linux provides; anything else must be staged or fails.
    allowed='^(libc\.so\.6|libm\.so\.6|libdl\.so\.2|libpthread\.so\.0|librt\.so\.1|libgcc_s\.so\.1|libstdc\+\+\.so\.6|libssl\.so\.[0-9.]+|libcrypto\.so\.[0-9.]+|ld-linux.*|/lib.*/ld-linux.*)$'
    ;;
  *-apple-darwin)
    deps=$(otool -L "$exe" | tail -n +2 | awk '{print $1}' | sort -u)
    allowed='^(/usr/lib/libSystem\.B\.dylib|/usr/lib/libc\+\+\.1\.dylib|/usr/lib/libiconv\.2\.dylib|/usr/lib/libresolv\.9\.dylib|/System/Library/Frameworks/.*)$'
    ;;
  *) echo "unsupported target: $target" >&2; exit 1 ;;
esac
echo "Dynamic dependencies:"
echo "$deps" | sed 's/^/  /'
unexplained=$(echo "$deps" | grep -Ev "$allowed" || true)
if [ -n "$unexplained" ]; then
  echo "ace links libraries that are neither staged nor expected on the host:" >&2
  echo "$unexplained" >&2
  exit 1
fi

# --- stage ---------------------------------------------------------------------------------------
stage="$out/stage/$name"
rm -rf "$out/stage"
mkdir -p "$stage"
cp "$exe" "$stage/ace"
cp LICENSE THIRD-PARTY-NOTICES.md "$stage/"
if command -v sha256sum >/dev/null 2>&1; then sha() { sha256sum "$@"; }; else sha() { shasum -a 256 "$@"; }; fi
{
  echo "ace $version ($target)"
  echo "commit: $(git rev-parse HEAD)"
  echo "rustc: $(rustc -V)"
  echo "ace sha256: $(sha "$exe" | awk '{print $1}')"
  echo "dynamic dependencies: $(echo "$deps" | tr '\n' ' ')"
} > "$stage/BUILD-INFO.txt"

# --- archive (sorted names, fixed owner and mtime) -----------------------------------------------
epoch=$(git log -1 --format=%ct)
archive="$out/$name.tar.gz"
rm -f "$archive"
if tar --version 2>/dev/null | grep -q 'GNU tar'; then
  (cd "$out/stage" && tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$epoch" -cf - "$name") | gzip -n -9 > "$archive"
else
  (cd "$out/stage" && tar -cf - "$name") | gzip -n -9 > "$archive"
fi
rm -rf "$out/stage"
(cd "$out" && sha "$name.tar.gz" > "$name.tar.gz.sha256")
echo "Wrote $archive ($(wc -c < "$archive") bytes)"
cat "$archive.sha256"
