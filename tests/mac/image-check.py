#!/usr/bin/env python3
"""Checks OCI archives `nami image` made, as a registry and a container runtime would, and that no
file in them is another system's: every blob is what its name says, each layer's diff_id is its tar's
hash, programs are ELF for the image's processor, and nothing is a Mach-O file. Then their digests
are the ones expected, a JSON object by the archive's name.
usage: image-check.py <digests.json> <archive.tar>...
"""
import gzip
import hashlib
import io
import json
import os
import sys
import tarfile

expected_file, *archives = sys.argv[1:]
MACHINE = {"arm64": 183, "amd64": 62}
MACHO = {bytes.fromhex(m) for m in ("feedface", "feedfacf", "cefaedfe", "cffaedfe")}


def sha(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def blobs_of(path):
    with tarfile.open(path) as t:
        files = {m.name: t.extractfile(m).read() for m in t if m.isfile()}
    assert json.loads(files["oci-layout"]) == {"imageLayoutVersion": "1.0.0"}
    blobs = {}
    for name, data in files.items():
        if name.startswith("blobs/sha256/"):
            assert sha(data) == "sha256:" + name.rsplit("/", 1)[1], f"{path}: {name} isn't what it's named after"
            blobs[sha(data)] = data
    return json.loads(files["index.json"]), blobs


def check_image(what, manifest, blobs, used):
    def get(descriptor):
        data = blobs[descriptor["digest"]]
        assert len(data) == descriptor["size"], f"{what}: a size isn't right"
        used.add(descriptor["digest"])
        return data

    config = json.loads(get(manifest["config"]))
    arch = config["architecture"]
    assert config["os"] == "linux" and len(config["rootfs"]["diff_ids"]) == len(manifest["layers"])
    seen, programs = set(), 0
    for layer, diff_id in zip(manifest["layers"], config["rootfs"]["diff_ids"]):
        data = gzip.decompress(get(layer))
        assert sha(data) == diff_id, f"{what}: a layer's diff_id isn't its tar's hash"
        for m in tarfile.open(fileobj=io.BytesIO(data)):
            assert m.mtime == 1 and m.uid in (0, 65532), f"{what}: {m.name}: its time or owner"
            assert "~nix~case~hack~" not in m.name, f"{what}: {m.name} has a Mac's name"
            seen.add(m.name)
            if not m.isfile():
                continue
            head = data[m.offset_data:m.offset_data + 20]
            assert head[:4] not in MACHO, f"{what}: {m.name} is a Mac's program"
            if head[:4] == b"\x7fELF":
                machine = int.from_bytes(head[18:20], "little")
                assert machine == MACHINE[arch], f"{what}: {m.name} is for ELF machine {machine}, not {arch}'s"
                programs += 1
    c = config["config"]
    assert c["Entrypoint"][0].startswith("/nix/store/") and c["Entrypoint"][0].lstrip("/") in seen, c
    assert c["Entrypoint"][1:] == ["--root", "public", "--port", "8080"] and c["User"] == "65532:65532", c
    assert "GREETING=hello" in c["Env"] and {"app/public/index.html", "etc/passwd", "etc/ssl/certs/ca-certificates.crt"} <= seen
    assert not {"app/.env", "app/project.nami", "app/nami.lock"} & seen and programs > 5
    print(f"{what}: linux/{arch}, {len(manifest['layers'])} layers, {len(seen)} files, {programs} programs and libraries")
    return arch, sorted({n.split("/")[2] for n in seen if n.startswith("nix/store/") and n.count("/") >= 2})


digests, paths, problems = {}, {}, []
for a in archives:
    name = os.path.basename(a).removesuffix(".tar")
    index, blobs = blobs_of(a)
    [top] = index["manifests"]
    digests[name] = top["digest"]
    used = {top["digest"]}
    body = json.loads(blobs[top["digest"]])
    images = body["manifests"] if "manifests" in body else [top]
    archs = []
    for d in images:
        assert len(blobs[d["digest"]]) == d["size"]
        used.add(d["digest"])
        arch, has = check_image(name, json.loads(blobs[d["digest"]]), blobs, used)
        assert d["platform"] == {"architecture": arch, "os": "linux"}, d["platform"]
        archs.append(arch)
        assert paths.setdefault(arch, has) == has, f"{name}: other store paths than the image for {arch} alone"
    assert archs == {"arm": ["arm64"], "x86": ["amd64"], "both": ["amd64", "arm64"]}[name], (name, archs)
    assert used == set(blobs), f"{name}: blobs nothing names: {set(blobs) - used}"

expected = json.load(open(expected_file)) if os.path.exists(expected_file) else None
# (The store paths first: another list is another catalog, the same one another way of writing it.)
if expected is None or paths != expected["paths"]:
    problems.append("the store paths aren't the expected ones")
if expected is None or digests != expected["digests"]:
    problems.append("the digests aren't the expected ones")
if problems:
    print("; ".join(problems) + f". This makes {os.path.basename(expected_file)}:")
    print(json.dumps({"digests": digests, "paths": paths}, indent=1))
    sys.exit(1)
print("the digests are the expected ones: " + ", ".join(f"{n} {d[:19]}" for n, d in digests.items()))
