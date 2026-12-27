#!/usr/bin/env bash
# `nami image`: container images of a Node.js, a Python (with a C extension), a Go and a Rust project,
# a script and a static site, each made in a clean container without a container runtime. They run in
# rootless podman (or Docker) with a read-only root as an unprivileged user, end at SIGTERM, come out
# the same in a second container, have no secret in them, and go to a registry and back. The second
# container also makes the Mac test's images (tests/mac/image.sh), whose digests are the same there.
# usage: tests/image.sh [catalog: a channel's address (default: nami's) or index.json.xz]
#   With a file, there's no ARM catalog beside it: NAMI_TEST_INDEX_ARM names one, else ARM is skipped.
#   NAMI_BIN: the nami to test (default: target/release/nami). KEEP=1: leave the containers and files.
set -euo pipefail
cd "$(dirname "$0")/.."
PATH="$PWD/tests/lib:$PATH"   # docker, or rootless podman where there is none
catalog=${1:-https://namios.dev/menu/nixos-unstable}
bin=$(realpath "${NAMI_BIN:-target/release/nami}")
# (Images are big, and /tmp is often memory.)
base=${XDG_CACHE_HOME:-$HOME/.cache}
mkdir -p "$base"
out=$(mktemp -d "$base/nami-image-test.XXXXXX")
chmod 777 "$out"
id=nami-image-$$
port=$((20000 + $$ % 20000))
fails=0
ok() { echo "  ok   $1"; }
bad() { echo "  FAIL $1"; fails=$((fails + 1)); }
check() { if eval "$2" >"$out/said" 2>&1; then ok "$1"; else bad "$1"; sed 's/^/       /' "$out/said" | tail -25; fi; }
clean() {
  docker rm -f "$id-a" "$id-b" "$id-registry" "$id-private" "$id-run" >/dev/null 2>&1 || true
  for p in node python go rust script site; do docker rmi -f "nami-image-test-$p:1" >/dev/null 2>&1 || true; done
  # (Files in it are the containers' users'.)
  docker run --rm -v "$out":/out ubuntu:24.04 sh -c 'rm -rf /out/* /out/.[!.]*' >/dev/null 2>&1 || true
  rm -rf "$out"
}
[ -n "${KEEP:-}" ] || trap clean EXIT

mounts=(-v "$bin":/new/nami:ro -v "$PWD":/src:ro -v "$out":/out -e NAMI_CATALOG="$catalog")
case $catalog in
  http*) ;;
  *) mounts+=(-v "$(realpath "$catalog")":/i.xz:ro); mounts[7]="NAMI_CATALOG=/i.xz" ;;
esac
if [ -n "${NAMI_TEST_INDEX_ARM:-}" ]; then mounts+=(-v "$(realpath "$NAMI_TEST_INDEX_ARM")":/arm.xz:ro -e NAMI_FOR_INDEX=/arm.xz); fi
arm=1; case $catalog in http*) ;; *) [ -n "${NAMI_TEST_INDEX_ARM:-}" ] || arm= ;; esac

echo "== making them, in a clean container"
# (The host's network: the registry is on this computer's localhost.)
docker run -d --name "$id-a" --privileged --network host "${mounts[@]}" -e ARM="$arm" ubuntu:24.04 sleep infinity >/dev/null
docker exec "$id-a" bash /src/tests/image-inner.sh make ada || fails=$((fails + 1))

echo "== the same again, in another container, by someone else in another folder"
docker run -d --name "$id-b" --privileged "${mounts[@]}" ubuntu:24.04 sleep infinity >/dev/null
docker exec "$id-b" bash /src/tests/image-inner.sh again grace || fails=$((fails + 1))
for p in node python go rust script site; do
  check "$p: the same digest ($(cut -c1-19 "$out/a/$p.digest" 2>/dev/null))" "[ -s $out/a/$p.digest ] && cmp $out/a/$p.digest $out/b/$p.digest"
done

echo "== running them: a read-only root, no capabilities, unprivileged"
# (A tag of the test's own, taken away at the end.)
# (Up to a minute: the first start reads a new image from a busy disk.)
answers() { for _ in $(seq 240); do curl -fsS "http://127.0.0.1:$port${1:-/}" && return 0; sleep 0.25; done; docker logs "$id-run"; return 1; }
start() { docker rm -f "$id-run" >/dev/null 2>&1 || true; docker run -d --name "$id-run" --read-only --tmpfs /tmp --cap-drop ALL --security-opt no-new-privileges -p "127.0.0.1:$port:8080" "$@"; }
# (Its own exit, 0: one that doesn't get the signal is killed after 20 seconds, with 137. How long
# `docker stop` takes says more of the computer it's on.)
stopped() {
  docker stop -t 20 "$id-run" >/dev/null
  local code; code=$(docker inspect -f '{{.State.ExitCode}}' "$id-run")
  echo "exit code $code"; [ "$code" = 0 ]
}
for p in node python go rust script site; do
  check "$p: loads" "docker load -i $out/a/$p.tar"
  tag=nami-image-test-$p:1
  check "$p: answers, as user 65532" "start $tag && answers | tee $out/$p.answer | grep -q 'Ada.s shop'"
  [ "$p" = site ] || check "$p: its user, folder and process" "grep -q 'uid=65532 pid=1 cwd=/app' $out/$p.answer"
  check "$p: SIGTERM ends it" stopped
  check "$p: answers as another user (--user 4242:4242)" "start --user 4242:4242 $tag && answers | grep -q 'Ada.s shop'"
done
check "node: its variables, and none of the secrets" "start nami-image-test-node:1 && answers /env > $out/env && cat $out/env && grep -qx 'GREETING=hello' $out/env && ! grep -Eq 'hunter2|DB_PASSWORD|STRIPE' $out/env"
check "script: HTTPS, with the certificates in it" "start nami-image-test-script:1 && answers /tls | grep -q StoreDir"
check "python: NumPy's wheel finds the C++ library, and its own C extension runs" "start nami-image-test-python:1 && answers /c | grep -q 'c=42 numpy=6'"
check "no shell in it" "{ docker run --rm --entrypoint /bin/sh nami-image-test-node:1 -c true 2>&1 || true; } | tee /dev/stderr | grep -qi 'no such file'"
check "arguments after the image go to the program" "docker run --rm nami-image-test-go:1 --version | grep -qx 'shop 1.0'"

echo "== a registry, and back"
docker run -d --name "$id-registry" -p "127.0.0.1:$((port + 1)):5000" registry:2 >/dev/null
sleep 2
docker exec -e REGISTRY="localhost:$((port + 1))" "$id-a" bash /src/tests/image-inner.sh push ada || fails=$((fails + 1))
docker run -d --name "$id-private" -p "127.0.0.1:$((port + 2)):5000" -v "$out/a/htpasswd":/htpasswd:ro -e REGISTRY_AUTH=htpasswd -e REGISTRY_AUTH_HTPASSWD_REALM=shop -e REGISTRY_AUTH_HTPASSWD_PATH=/htpasswd registry:2 >/dev/null
sleep 2
docker exec -e REGISTRY="localhost:$((port + 2))" "$id-a" bash /src/tests/image-inner.sh private ada || fails=$((fails + 1))
insecure=; docker --version | grep -qi podman && insecure=--tls-verify=false
# shellcheck disable=SC2086
check "pulled back, it's the same image" "docker pull $insecure localhost:$((port + 1))/ada/shop:1 && docker inspect -f '{{.Digest}} {{.RepoDigests}}' localhost:$((port + 1))/ada/shop:1 | grep -q \$(cat $out/a/node.digest)"
check "and runs" "start localhost:$((port + 1))/ada/shop:1 && answers | grep -q 'Ada.s shop'"
if [ -n "$arm" ]; then
  check "an image for both processors: the registry has an index of two" "curl -fsS -H 'Accept: application/vnd.oci.image.index.v1+json' http://localhost:$((port + 1))/v2/ada/script/manifests/1 | python3 -I -c 'import json,sys; assert [m[\"platform\"][\"architecture\"] for m in json.load(sys.stdin)[\"manifests\"]] == [\"amd64\", \"arm64\"]'"
fi
docker rmi -f "localhost:$((port + 1))/ada/shop:1" >/dev/null 2>&1 || true

echo
[ "$fails" -eq 0 ] && echo "image: all passed" || { echo "image: $fails failed"; exit 1; }
