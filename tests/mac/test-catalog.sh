#!/bin/sh
# Makes again the parts of the Mac tests' catalog (index-<system>.json, drvs-<system>/) that
# tests/mac/e2e.sh builds from: jq with its build definition (for `extends`), what a package's
# tests run with, and nami-test-hello, free and in no cache: nixpkgs' hello and the zlib in it, each
# under another name, so nothing but a build can give them; and nami-test-nowhere, which nothing
# can. The other entries stay as they are.
# Runs where Nix is, on any system, or with nami:
#   nami run --project index -- sh index/nami-env.sh sh tests/mac/test-catalog.sh <system> <release-url>
# usage: tests/mac/test-catalog.sh aarch64-darwin https://releases.nixos.org/nixpkgs/nixpkgs-27.05pre1151133.c6886d43ba48
#        tests/mac/test-catalog.sh x86_64-darwin https://releases.nixos.org/nixpkgs/26.05-darwin/nixpkgs-darwin-26.05pre1020569.53dc3c6c90f6
set -eu
system=${1:?system} release=${2:?release url}
here=$(cd "$(dirname "$0")" && pwd)
export NIX_CONFIG='experimental-features = nix-command flakes'
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
mkdir "$T/drvs"
cat > "$T/expr.nix" <<N
let pkgs = import (builtins.fetchTarball "$release/nixexprs.tar.xz") { system = "$system"; config.allowAliases = false; };
in {
  inherit (pkgs) jq zlib coreutils gnugrep gnused gawk findutils diffutils;
  # (nixpkgs 26.05, the Intel Macs', builds jq without structured attributes, which extends needs.)
  jq-structured = pkgs.jq.overrideAttrs { __structuredAttrs = true; };
  nami-test-hello = pkgs.hello.overrideAttrs (o: {
    pname = "nami-test-hello";
    buildInputs = (o.buildInputs or [ ]) ++ [ (pkgs.zlib.overrideAttrs { pname = "nami-test-zlib"; }) ];
    env = (o.env or { }) // { NIX_LDFLAGS = "-lz"; };
  });
}
N
nix-eval-jobs --workers 1 --meta --expr "import $T/expr.nix" > "$T/jobs.jsonl"
jq -r 'select(.attr == "nami-test-hello") | [.attr, .drvPath] | @tsv' "$T/jobs.jsonl" > "$T/source.tsv"
jq -r 'select(.attr == "jq-structured") | ["jq", .drvPath] | @tsv' "$T/jobs.jsonl" > "$T/own.tsv"
python3 "$here/../../index/closures.py" --source "$T/source.tsv" "$T"
python3 "$here/../../index/closures.py" --definitions "$T/own.tsv" "$T"
python3 -I - "$T" "$here/index-$system.json" "$here/drvs-$system" <<'P'
import hashlib, json, os, shutil, sys
made, index, drvs = sys.argv[1:]
catalog = json.load(open(index))
os.makedirs(drvs, exist_ok=True)
sha = {}
for n in os.listdir(f"{made}/drvs"):
    shutil.copyfile(f"{made}/drvs/{n}", f"{drvs}/{n}")
    sha[n] = hashlib.sha256(open(f"{drvs}/{n}", "rb").read()).hexdigest()
for j in map(json.loads, open(f"{made}/jobs.jsonl")):
    a, m = j["attr"], j["meta"]
    if a == "jq-structured":
        continue
    e = {"name": j["name"], "outputs": j["outputs"], **{k: m[k] for k in ("description", "homepage", "mainProgram") if m.get(k)}}
    licence = m.get("license")
    licence = licence[0] if isinstance(licence, list) else licence
    if isinstance(licence, dict) and licence.get("spdxId"):
        e["license"] = licence["spdxId"]
    if a == "nami-test-hello":
        e.update(uncached=True, sourceClosure=sha[f"{a}.source.json"])
    if a == "jq":
        e["drv"] = sha["jq.json"]
    catalog[a] = e
# Free, in no cache, and with nothing to build it from: what Hydra failed to build.
catalog["nami-test-nowhere"] = {"name": "nami-test-nowhere-1.0", "outputs": {"out": f"/nix/store/{'0' * 32}-nami-test-nowhere-1.0"}, "uncached": True}
with open(index, "w") as f:
    json.dump(catalog, f, indent=2, ensure_ascii=False)
    f.write("\n")
P
