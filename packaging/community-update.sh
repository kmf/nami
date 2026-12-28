#!/bin/sh
# The community packages' list (menu/community.json): public GitHub repos with the topic
# nami-packages, each package read, built and checked, then the list signed with the catalog
# key and put next to the catalog's channels, where `nami search` finds it. Beside it, signed
# too, community-failed.json: each package left out, at which commit, the step that failed
# (read, build or checks) and its last lines of output, for `nami package status`.
#
# How it runs: on GitHub's runners, daily (.github/workflows/community.yml), in three jobs.
#   STEP=discover no secrets, no one's code: finds the repos (packaging/community-discover.py,
#                 with the workflow's own read-only token, without those in
#                 packaging/community-blocked) and leaves them in WORK/repos.tar, whose SHA-256
#                 the next steps are given (REPOS_SHA256).
#   STEP=test     no secrets: builds and checks each new or changed one with nami in a scratch
#                 store (`nami catalog community --build`), and leaves WORK/community.json
#                 and WORK/community-failed.json.
#                 Packages are people's code: they're built in nami's sandbox and their
#                 checks run in it too, as nobody; nami itself runs as root of a user
#                 namespace, never as root, and nothing of the publishing is in this job.
#                 It ends after TEST_TIME, with what it has tested by then.
#   STEP=list     no secrets, builds nothing: the list, read again from the discovery's files and
#                 the live, signed list. Only which packages passed is taken from
#                 WORK/community.json, so nothing else that job says is in it. Beside it, the
#                 failures of the packages that list has as failed: the step, and what the test
#                 job says was printed, cleaned and cut (community-discover.py's --failed-of).
#                 ONLY_BLOCKED=1: the live list again, without what's in community-blocked.
#   STEP=pictures no secrets: what each new or changed plugin for namiOS looks like, in
#                 WORK/plugins (packaging/plugin-pictures.py). Without it, or when it fails, the
#                 list is published all the same. PREVIEW: the program that draws.
#   STEP=publish  in the `catalog` environment: signs WORK/list.json and WORK/list-failed.json with the
#                 catalog key (KEY_FILE), checks them as a nami that trusts only its own keys
#                 would, and uploads them with their signatures (deploy-r2.sh's COMMUNITY_ONLY), then the
#                 site's package search again (packaging/search-update.sh).
# By hand: each STEP in turn, publish with KEY_FILE and ENV_FILE as catalog-update.sh's.
# Without a key, STEP=publish stops before signing (DRY_RUN=1: before uploading).
#
# The list before (BASE_URL/menu/community.json) is where a repo at the same commit
# keeps its entries: it isn't downloaded or built again. ALL=1: all of them are.
# usage: STEP=discover|test|pictures|list|publish [WORK=~/.cache/nami-community] [BASE_URL=https://namios.dev]
#        [STORE_ROOT=WORK/root] [MOUNT_STORE=1] [REPOS_SHA256=...] [ALL=1] [ONLY_BLOCKED=1] [TEST_TIME=270m]
#        [KEY_FILE=...] [ENV_FILE=...] [DRY_RUN=1] [NAMI=target/release/nami] packaging/community-update.sh
set -eu
cd "$(dirname "$0")/.."
WORK=${WORK:-$HOME/.cache/nami-community}
BASE_URL=${BASE_URL:-https://namios.dev}
NAMI=${NAMI:-$PWD/target/release/nami}
BLOCKED=${BLOCKED:-$PWD/packaging/community-blocked}
mkdir -p "$WORK"
# nami with a store of its own (STORE_ROOT, a folder), as root of a user namespace: never as
# root, never in the computer's own store. MOUNT_STORE=1 (a runner, whose /nix is an empty
# folder) mounts that store's nix/ at /nix in a mount namespace of nami's alone, so what
# packages build with finds its libraries where they were built to be; nami itself must then
# not come from /nix (built with rustup's cargo).
scratch_nami() {
  r=$1; shift
  case $r in /|"") echo "STORE_ROOT is a folder of its own: community packages are never built in the computer's store"; exit 1 ;; esac
  [ "$(id -u)" != 0 ] || { echo "community packages are never built as root: run this as a user"; exit 1; }
  mkdir -p "$r/nix"
  if [ -n "${MOUNT_STORE:-}" ]; then
    # shellcheck disable=SC2016
    ${LIMIT:-} unshare -rm sh -c 'mount --rbind "$1/nix" /nix && shift && NAMI_ROOT=/ exec "$@"' sh "$r" "$NAMI" "$@"
  else
    NAMI_ROOT=$r ${LIMIT:-} unshare -r "$NAMI" "$@"
  fi
}
# The live list in $1, or none when there isn't one yet; any other failure ends this, as
# packages listed now would be gone from the next list. $2: another file beside it.
live_list() {
  rm -f "$1" "$1.sig"
  from=$BASE_URL/menu/${2:-community.json}
  code=$(curl -sS -w '%{http_code}' "$from" -o "$1" 2>/dev/null) && got=0 || got=$?
  case $got:$code in
    0:200|0:000) curl -fsS "$from.sig" -o "$1.sig" ;;
    0:404|37:*) rm -f "$1" ;;
    *) echo "couldn't fetch the live ${2:-list} ($code)"; return 1 ;;
  esac
}
# Signed by a key nami has (LIVE_KEY: another's, for tests).
signed() { NAMI_ROOT=$(mktemp -d) "$NAMI" catalog verify "$1" ${LIVE_KEY:+--key "$LIVE_KEY"}; }
# The discovery's files, exactly as it left them (REPOS_SHA256, from its job, not from an artifact
# another job could have replaced).
repos() {
  [ -n "${REPOS_SHA256:-}" ] || return 0
  echo "$REPOS_SHA256  $WORK/repos.tar" | sha256sum -c --quiet || { echo "repos.tar isn't the discovery's"; exit 1; }
  rm -rf "$WORK/repos" "$WORK/previous.json" && tar -C "$WORK" -xf "$WORK/repos.tar"
}
catalog() {
  [ -n "${NO_BUILD:-}" ] || [ -e "$1/nix/var/nami/state/catalog/index.json" ] || [ -e "$1/nix/var/nami/index.json" ] || scratch_nami "$1" update --from "$BASE_URL/menu/nixos-unstable" >/dev/null
}
discover() {
  live_list "$WORK/previous.json"
  [ -z "${ALL:-}" ] || rm -f "$WORK/previous.json"
  prev=; [ -e "$WORK/previous.json" ] && prev="--previous $WORK/previous.json"
  rm -rf "$WORK/repos"
  # shellcheck disable=SC2086
  python3 -I packaging/community-discover.py --out "$WORK/repos" --blocked "$BLOCKED" $prev ${FIXTURE:+--fixture "$FIXTURE"}
  files=repos; [ -e "$WORK/previous.json" ] && files="repos previous.json"
  # shellcheck disable=SC2086
  tar -C "$WORK" -cf "$WORK/repos.tar" $files
}
case ${STEP:-} in
  discover) discover ;;
  test)
    repos
    [ -e "$WORK/repos/repos.json" ] || discover
    prev=; [ -e "$WORK/previous.json" ] && prev="--previous $WORK/previous.json"
    # The token is for the search alone: nothing after this sees it.
    unset GITHUB_TOKEN GH_TOKEN
    # A store of its own, with the live catalog: what packages build with.
    root=${STORE_ROOT:-$WORK/root}
    catalog "$root"
    # NO_BUILD=1: only read each (to try the rest quickly).
    build=--build; [ -z "${NO_BUILD:-}" ] || build=
    rm -f "$WORK/community.json" "$WORK/community-failed.json"
    export NAMI_BUILD_TIMEOUT="${NAMI_BUILD_TIMEOUT:-30m}" NAMI_MAX_DOWNLOAD="${NAMI_MAX_DOWNLOAD:-2G}"
    LIMIT="timeout -k 60 ${TEST_TIME:-270m}"
    # shellcheck disable=SC2086
    scratch_nami "$root" catalog community --repos "$WORK/repos/repos.json" --out "$WORK/community.json" --failed "$WORK/community-failed.json" $prev $build ||
      { [ -e "$WORK/community.json" ] && echo "it ended early: what it hadn't tested stays as it's listed now"; }
    ;;
  list)
    live_list "$WORK/live.json"
    [ ! -e "$WORK/live.json" ] || signed "$WORK/live.json"
    # What failed before. Without it the list is made all the same: those packages' output is gone.
    { live_list "$WORK/live-failed.json" community-failed.json && { [ ! -e "$WORK/live-failed.json" ] || signed "$WORK/live-failed.json"; }; } ||
      { echo "the live community-failed.json can't be used"; rm -f "$WORK/live-failed.json"; }
    rm -f "$WORK/list.json" "$WORK/list-failed.json"
    if [ -n "${ONLY_BLOCKED:-}" ]; then
      [ -e "$WORK/live.json" ] || { echo "there is no live list to take packages off"; exit 1; }
      cp "$WORK/live.json" "$WORK/list.json"
    else
      [ -e "$WORK/community.json" ] || { echo "no $WORK/community.json: run STEP=test first"; exit 1; }
      repos
      root=${STORE_ROOT:-$WORK/root}
      catalog "$root"
      prev=; [ -e "$WORK/live.json" ] && prev="--previous $WORK/live.json"
      # shellcheck disable=SC2086
      scratch_nami "$root" catalog community --repos "$WORK/repos/repos.json" --out "$WORK/list.json" $prev --tested "$WORK/community.json"
    fi
    # Without what's blocked, the entries kept from the live list too, and saying what is and why.
    python3 -I packaging/community-discover.py --take-off "$WORK/list.json" --blocked "$BLOCKED"
    now=; [ -n "${ONLY_BLOCKED:-}" ] || now="--tested $WORK/community-failed.json --repos $WORK/repos/repos.json"
    # shellcheck disable=SC2086
    python3 -I packaging/community-discover.py --failed-of "$WORK/list.json" --previous "$WORK/live-failed.json" $now --out "$WORK/list-failed.json"
    ;;
  pictures)
    # Of the packages the test passed, from the discovery's files. nami plugin preview runs
    # nothing of theirs; a plugin that can't be drawn is listed without a picture.
    repos
    rm -rf "$WORK/plugins"
    # shellcheck disable=SC2086
    python3 -I packaging/plugin-pictures.py --list "$WORK/community.json" --repos "$WORK/repos/repos.json" --base "$BASE_URL" --out "$WORK/plugins" -- ${PREVIEW:-nami-gui plugin preview}
    ;;
  publish)
    [ -e "$WORK/list.json" ] && [ -e "$WORK/list-failed.json" ] || { echo "no $WORK/list.json and list-failed.json: run STEP=list first"; exit 1; }
    python3 -I -c 'import json,sys; l=json.load(open(sys.argv[1])); assert l["format"] == 1 and isinstance(l["recipes"], list)' "$WORK/list.json"
    if [ -z "${KEY_FILE:-}" ]; then
      echo "no KEY_FILE: the list is made and read, and not signed or uploaded"
      exit 0
    fi
    site=$WORK/site && rm -rf "$site" && mkdir -p "$site/menu"
    cp "$WORK/list.json" "$site/menu/community.json"
    cp "$WORK/list-failed.json" "$site/menu/community-failed.json"
    [ ! -d "$WORK/plugins" ] || python3 -I packaging/plugin-pictures.py --take "$WORK/plugins" --out "$site/menu/plugins"
    # Signed as the catalog is (publish.sh's sign: a scratch root whose keys folder has the key).
    keys=$(mktemp -d) && trap 'rm -rf "$keys"' EXIT
    name=$(cut -d: -f1 "$KEY_FILE")
    cp "$KEY_FILE" "$keys/$name.secret"
    troot=$(mktemp -d) && mkdir -p "$troot/nix/var/nami" && ln -s "$keys" "$troot/nix/var/nami/keys"
    for f in community.json community-failed.json; do
      if [ "$(id -u)" = 0 ]; then NAMI_ROOT=$troot "$NAMI" catalog sign "$site/menu/$f" --key "$name" >/dev/null
      else NAMI_ROOT=$troot unshare -r "$NAMI" catalog sign "$site/menu/$f" --key "$name" >/dev/null; fi
    done
    rm -rf "$troot"
    for f in community.json community-failed.json; do NAMI_ROOT=$(mktemp -d) "$NAMI" catalog verify "$site/menu/$f"; done
    [ -z "${DRY_RUN:-}" ] || { echo "dry run: signed and checked, not uploaded"; exit 0; }
    if [ -n "${ENV_FILE:-}" ] && [ -e "$ENV_FILE" ]; then set -a; . "$ENV_FILE"; set +a; fi
    COMMUNITY_ONLY=1 sh packaging/deploy-r2.sh "$site"
    sh packaging/search-update.sh
    ;;
  *) echo "STEP=discover, test, pictures, list or publish"; exit 1 ;;
esac
