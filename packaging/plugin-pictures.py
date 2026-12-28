#!/usr/bin/env python3
"""The pictures of the community packages' plugins (/plugins), for packaging/community-update.sh.

Each listed package with a plugin gets <out>/<key>-light.png and <key>-dark.png, drawn by
`nami plugin preview` (PREVIEW: the program and its first arguments) from the plugin's test
folder: no program of the plugin's is run and no host is asked. The key is of the package's
address, its commit and LOOK (packaging/packages-data.py picture_key), so one drawn before
(<base>/menu/plugins/<key>-light.png) isn't drawn again. A plugin that can't be drawn is
said, and is listed without a picture.

usage: plugin-pictures.py --list <community.json> --repos <repos.json> --base <url or folder>
                          --out <folder> -- <preview program> [argument...]
       plugin-pictures.py --take <folder> --out <folder>
--take: copies the pictures another job made, and nothing in the folder that isn't one.
"""
import argparse, hashlib, json, os, re, shutil, subprocess, sys, tempfile, urllib.request

# Raise it to draw them all again (the desktop looks different).
LOOK = 1
MOST = 4 << 20


def key(address, commit, look=LOOK):
    return hashlib.sha256(f"{address}@{commit}@{look}".encode()).hexdigest()[:24]


def there(base, name):
    at = f"{base.rstrip('/')}/menu/plugins/{name}"
    if not at.startswith(("https://", "http://")):
        return os.path.exists(at.removeprefix("file://"))
    try:
        with urllib.request.urlopen(urllib.request.Request(at, method="HEAD", headers={"user-agent": "nami-site"}), timeout=30) as r:
            return r.status == 200
    except OSError:
        return False


def inside(top, *parts):
    """The folder `parts` in `top`, or None when it's outside it (a link, a ..)."""
    at = os.path.realpath(os.path.join(top, *parts))
    top = os.path.realpath(top)
    return at if os.path.isdir(at) and at.startswith(top + os.sep) else None


def png(path):
    try:
        with open(path, "rb") as f:
            data = f.read(MOST + 1)
    except OSError:
        return False
    return len(data) <= MOST and data.startswith(b"\x89PNG\r\n\x1a\n")


def take(there, out):
    os.makedirs(out, exist_ok=True)
    n = 0
    for name in sorted(os.listdir(there)):
        at = os.path.join(there, name)
        if re.fullmatch(r"[0-9a-f]{24}-(light|dark)\.png", name) and not os.path.islink(at) and os.path.isfile(at) and png(at):
            shutil.copyfile(at, os.path.join(out, name))
            n += 1
        else:
            print(f"not a plugin's picture: {ascii(name)[:80]}")
    print(f"{n} pictures")


def main():
    if sys.argv[1:2] == ["--take"]:
        p = argparse.ArgumentParser()
        p.add_argument("--take", required=True)
        p.add_argument("--out", required=True)
        a = p.parse_args()
        return take(a.take, a.out)
    p = argparse.ArgumentParser()
    for a in ("--list", "--repos", "--base", "--out"):
        p.add_argument(a, required=True)
    p.add_argument("preview", nargs="+")
    a = p.parse_args()
    with open(a.list) as f:
        packages = json.load(f)["recipes"]
    with open(a.repos) as f:
        dirs = {(r["repo"], r["commit"]): r["dir"] for r in json.load(f) if r.get("dir")}
    os.makedirs(a.out, exist_ok=True)
    drawn = 0
    for r in packages:
        plugin = r.get("plugin")
        if r.get("status") != "listed" or not isinstance(plugin, dict):
            continue
        k = key(r["address"], r["commit"])
        if there(a.base, f"{k}-light.png") and there(a.base, f"{k}-dark.png"):
            continue
        top = dirs.get((r["repo"], r["commit"]))
        folder = top and inside(top, r["path"], str(plugin.get("folder") or ""))
        if not folder:
            print(f"{r['address']}: no picture, its files aren't in this run (ALL=1 fetches them)")
            continue
        with tempfile.TemporaryDirectory() as work:
            try:
                env = {**{v: os.environ[v] for v in ("PATH", "LD_LIBRARY_PATH", "VK_ICD_FILENAMES", "VK_DRIVER_FILES", "FONTCONFIG_FILE") if v in os.environ}, "HOME": work, "XDG_RUNTIME_DIR": work}
                done = subprocess.run([*a.preview, folder, "--both", "--screenshot", f"{work}/p.png"], cwd=work, env=env, capture_output=True, text=True, errors="replace", timeout=120)
                why = done.stderr.strip().splitlines()[-1:] or [f"it ended with {done.returncode}"]
                good = done.returncode == 0 and png(f"{work}/p-light.png") and png(f"{work}/p-dark.png")
            except (OSError, subprocess.TimeoutExpired) as e:
                good, why = False, [str(e)]
            if not good:
                print(f"{r['address']}: no picture: {re.sub(r'[^ -~]', '?', why[0])[:300]}")
                continue
            for look in ("light", "dark"):
                shutil.move(f"{work}/p-{look}.png", os.path.join(a.out, f"{k}-{look}.png"))
            drawn += 1
    print(f"{drawn} plugins drawn")


if __name__ == "__main__":
    main()
