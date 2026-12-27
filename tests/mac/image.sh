#!/bin/sh
# `nami image` on a Mac (tests/mac/e2e.sh runs it), and the same on Linux (tests/image.sh does): one
# project of prebuilt packages and static files, as an image for Linux on ARM, on x86_64, and on
# both. There's no container runtime here, so what's in the archives is checked by
# tests/mac/image-check.py, and that their digests are image-digests.json's: the same on a Mac and on
# Linux. A project whose app would be compiled for another computer is refused.
# The catalogs are index-<system>.json here: nixpkgs' of one release, each package in cache.nixos.org.
# After a change to how images are written, tests/image.sh says the new digests to put there.
# usage: tests/mac/image.sh <new folder>   (nami in PATH, its catalog's release with Linux's beside it)
set -eu
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$1"; dir=$(cd "$1" && pwd)
fail() { echo "FAIL: nami image: $*"; exit 1; }
unset SOURCE_DATE_EPOCH || true

mkdir -p "$dir/shop/public"
cd "$dir/shop"
printf '<!doctype html>\n<title>Shop</title>\n<h1>Ada%ss shop</h1>\n' "'" > public/index.html
printf 'STRIPE=hunter2\n' > .env
cat > project.nami <<'EOF'
from nixpkgs import {
	jq
	static-web-server
}

project shop {
	packages {
		jq
		static-web-server
	}
	environment {
		GREETING "hello"
	}
	tasks {
		start "static-web-server --root public --port 8080"
	}
}
EOF
for arch in arm x86; do
  nami image --arch $arch -o "$dir/$arch.tar" 2> "$dir/$arch.log" || { cat "$dir/$arch.log"; fail "--arch $arch"; }
  cat "$dir/$arch.log"
  grep -q 'left out   .env' "$dir/$arch.log" || fail "it doesn't say .env is left out"
done
nami image --locked --arch x86,arm -o "$dir/both.tar" 2> "$dir/both.log" || { cat "$dir/both.log"; fail "--arch x86,arm"; }
grep -q aarch64-linux nami.lock && grep -q x86_64-linux nami.lock || fail "nami.lock doesn't have both kinds of computer's packages"
python3 -I "$here/image-check.py" "$here/image-digests.json" "$dir/arm.tar" "$dir/x86.tar" "$dir/both.tar" || fail "what's in the archives"

# A Go program would be compiled for Linux on ARM: refused, before anything is downloaded for it.
mkdir -p "$dir/tool"
cd "$dir/tool"
printf 'module example.org/ada/tool\n\ngo 1.23\n' > go.mod
printf 'package main\n\nfunc main() {}\n' > main.go
printf 'from nixpkgs import go\n\nproject tool {\n\tpackages {\n\t\tgo\n\t}\n}\n' > project.nami
if nami image --arch arm -o "$dir/tool.tar" > "$dir/tool.log" 2>&1; then cat "$dir/tool.log"; fail "a Go project was made for another computer"; fi
cat "$dir/tool.log"
grep -q 'nami builds on the kind of computer it.s for: run `nami image` on Linux on ARM' "$dir/tool.log" || fail "it doesn't say why"
! grep -q fetching "$dir/tool.log" && [ ! -e "$dir/tool.tar" ] || fail "it began anyway"
echo "ok: nami image"
