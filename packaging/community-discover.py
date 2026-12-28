"""The repos the community packages' list is made from: public GitHub repos with the
topic nami-packages (or, for now, nami-recipes, its first name), each at its default branch's newest commit, its files unpacked
for `nami catalog community` to read, build and check (packaging/community-update.sh).

  repos.json  [{"repo": "owner/name", "commit": "<40 hex>", "committed": "2026-12-01",
                "stars": 12, "license": "MIT" | null, "description": "..." | null,
                "dir": "<its files>" | null}]

A repo at the same commit as in the list before (--previous) gets no "dir": it isn't
downloaded, and its entries stay as they were. Forks, archived and private repos, and
repos bigger than MAX_KB, are left out, and so are those in --blocked (packaging/community-blocked)
and what's past the limits below: one person's repos, or one repo's files, never fill the
runner. Repos listed before come first.

GitHub's API, gently: the search asks for a page every SEARCH_PAUSE seconds (its limit is
30 a minute with a token), and every request waits when GitHub says the hour's allowance
is used up. GITHUB_TOKEN (on GitHub's runners: the workflow's own token, which reads
public repos only) is used when it's set; nothing else is.

For tests, --fixture <dir> reads <dir>/search.json (GitHub's search answer, items only)
and each repo's files from <dir>/<owner>-<name>/, and asks GitHub nothing.

usage: python3 -I packaging/community-discover.py --out <dir> [--previous community.json]
                  [--blocked <file>] [--fixture <dir>] [--max-repos N]
       python3 -I packaging/community-discover.py --take-off community.json --blocked <file>
       python3 -I packaging/community-discover.py --failed-of community.json --out <file>
                  [--tested <file> --repos <dir>/repos.json] [--previous <file>]
"""
import argparse
import datetime
import gzip
import io
import json
import os
import re
import shutil
import sys
import tarfile
import time
import unicodedata
import urllib.error
import urllib.request

API = "https://api.github.com"
# The topic, and its first name, still taken for now.
TOPICS = ["nami-packages", "nami-recipes"]
SEARCH_PAUSE = 2.5
MAX_KB = 50_000
MAX_REPOS = 1000
MAX_PER_OWNER = 20
# A repo's tarball, all that's in it unpacked, and what's kept of it; and that of all repos.
MAX_DOWNLOAD = 60 << 20
MAX_UNPACKED = 400 << 20
MAX_KEPT = 20 << 20
MAX_FILES = 5000
# The same for a repo with a package that builds from the repo's other files (`source ../..`).
MAX_KEPT_WHOLE = 100 << 20
MAX_FILES_WHOLE = 20_000
MAX_ALL = 4 << 30


def read_most(r, most):
    data = r.read(most + 1)
    if len(data) > most:
        raise ValueError(f"more than {most >> 20} MB")
    return data


def request(url, accept="application/vnd.github+json"):
    headers = {"Accept": accept, "User-Agent": "nami-community-index", "X-GitHub-Api-Version": "2022-11-28"}
    token = os.environ.get("GITHUB_TOKEN")
    if token and url.startswith(API):
        headers["Authorization"] = "Bearer " + token
    for attempt in range(5):
        try:
            with urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=60) as r:
                left = r.headers.get("X-RateLimit-Remaining")
                if left is not None and int(left) < 5:
                    wait_until(r.headers.get("X-RateLimit-Reset"))
                return read_most(r, MAX_DOWNLOAD)
        except urllib.error.HTTPError as e:
            if e.code in (403, 429) and (e.headers.get("X-RateLimit-Remaining") == "0" or e.headers.get("Retry-After")):
                if e.headers.get("Retry-After"):
                    time.sleep(min(int(e.headers["Retry-After"]), 300))
                else:
                    wait_until(e.headers.get("X-RateLimit-Reset"))
                continue
            if e.code >= 500 and attempt < 4:
                time.sleep(5 * (attempt + 1))
                continue
            raise
        except urllib.error.URLError:
            if attempt < 4:
                time.sleep(5 * (attempt + 1))
                continue
            raise
    raise RuntimeError("GitHub kept refusing " + url)


def wait_until(reset):
    if not reset:
        time.sleep(60)
        return
    wait = max(0, int(reset) - int(time.time())) + 2
    print(f"GitHub's allowance is used up: waiting {wait}s", file=sys.stderr)
    time.sleep(min(wait, 3700))


def search(max_repos):
    items, seen = [], set()
    for topic in TOPICS:
        for it in search_topic(topic, max_repos):
            if it["full_name"] not in seen:
                seen.add(it["full_name"])
                items.append(it)
        time.sleep(SEARCH_PAUSE)
    return items[:max_repos]


def search_topic(topic, max_repos):
    items, page = [], 1
    while len(items) < max_repos:
        q = f"topic:{topic} fork:true is:public"
        url = f"{API}/search/repositories?q={urllib.request.quote(q)}&sort=updated&per_page=100&page={page}"
        got = json.loads(request(url))
        items += got.get("items", [])
        if len(got.get("items", [])) < 100 or page * 100 >= min(got.get("total_count", 0), 1000):
            break
        page += 1
        time.sleep(SEARCH_PAUSE)
    return items[:max_repos]


def newest_commit(full, branch):
    sha = request(f"{API}/repos/{full}/commits/{urllib.request.quote(branch)}", accept="application/vnd.github.sha").decode().strip()
    meta = json.loads(request(f"{API}/repos/{full}/commits/{sha}"))
    return sha, meta.get("commit", {}).get("committer", {}).get("date", "")[:10]


class Unpacked(io.RawIOBase):
    """A gzip's contents, up to MAX_UNPACKED: a small file can unpack to any size."""

    def __init__(self, data):
        self.f, self.left = gzip.GzipFile(fileobj=io.BytesIO(data)), MAX_UNPACKED

    def read(self, n=-1):
        got = self.f.read(min(n if n >= 0 else 1 << 20, 1 << 20))
        self.left -= len(got)
        if self.left < 0:
            raise ValueError(f"unpacks to more than {MAX_UNPACKED >> 20} MB")
        return got


def unpack(data, dest):
    """A codeload tarball's package folders, its top folder stripped; nothing outside dest, no
    links. All of the repo where a package reaches out of packages/, as one that builds its own
    repo's code does. Returns how much it wrote."""
    wrote = unpack_some(data, dest, False)
    if not reaches_out(dest):
        return wrote
    try:
        return unpack_some(data, dest, True)
    except ValueError as e:
        # (Its other packages are still read; the one that needs the rest says it doesn't build.)
        print(f"{os.path.basename(dest)}: only its package folders ({e})", file=sys.stderr)
        shutil.rmtree(dest)
        return unpack_some(data, dest, False)


def reaches_out(dest):
    """Whether a package file there names something above packages/."""
    for at, _, names in os.walk(dest):
        for n in names:
            if n in ("package.nami", "package.nami.yaml", "recipe.nami"):
                with open(os.path.join(at, n), encoding="utf-8", errors="replace") as f:
                    if re.search(r"\.\./\.\.(?![\w.])", f.read()):
                        return True
    return False


def unpack_some(data, dest, whole):
    os.makedirs(dest, exist_ok=True)
    kept = files = 0
    most, most_files = (MAX_KEPT_WHOLE, MAX_FILES_WHOLE) if whole else (MAX_KEPT, MAX_FILES)
    with tarfile.open(fileobj=Unpacked(data), mode="r|") as t:
        for m in t:
            parts = m.name.split("/", 1)
            if len(parts) < 2 or not parts[1]:
                continue
            rel = os.path.normpath(parts[1])
            if rel.startswith("..") or os.path.isabs(rel) or not (m.isfile() or m.isdir()):
                continue
            # Only what the list reads: package folders.
            if not whole and not (rel == "packages" or rel.startswith("packages/") or rel.startswith("examples")):
                continue
            kept, files = kept + m.size, files + 1
            if kept > most or files > most_files:
                raise ValueError(f"its {'files' if whole else 'packages'} are more than {most >> 20} MB or {most_files} files")
            target = os.path.join(dest, rel)
            if m.isdir():
                os.makedirs(target, exist_ok=True)
                continue
            os.makedirs(os.path.dirname(target), exist_ok=True)
            with t.extractfile(m) as src, open(target, "wb") as out:
                shutil.copyfileobj(src, out)
            # (A build runs the repo's scripts, as in the tarball nami installs from.)
            os.chmod(target, 0o755 if m.mode & 0o100 else 0o644)
    return kept


def blocked(path):
    """packaging/community-blocked, a line each: `<what>[@<commit>[..<commit>]] <reason>`."""
    out = []
    for n, line in enumerate(open(path) if path else [], 1):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        m = re.fullmatch(r"(?:github:)?([A-Za-z0-9-]+(?:/[A-Za-z0-9._-]+(?:/[A-Za-z0-9._+/-]+)?)?)(?:@([0-9a-f]{40})(?:\.\.([0-9a-f]{40}))?)?\s+(\S.*)", line)
        if not m or (m[2] and "/" not in m[1]):
            raise ValueError(f"{path}:{n}: write it <owner>[/<repo>[/packages/<name>]][@<commit>[..<commit>]] <why, in a sentence>")
        out.append({"what": m[1], "from": m[2], "to": m[3], "reason": m[4]})
    return out


def commits_of(b):
    """The commits of an entry's range, both ends too: GitHub says which are between them."""
    if not b["to"]:
        return [b["from"]] if b["from"] else []
    repo, found, page = "/".join(b["what"].split("/")[:2]), [b["from"]], 1
    while True:
        got = json.loads(request(f"{API}/repos/{repo}/compare/{b['from']}...{b['to']}?per_page=100&page={page}"))
        if got.get("status") != "ahead":
            raise ValueError(f"{b['what']}: {b['to'][:12]} doesn't come after {b['from'][:12]}")
        found += [c["sha"] for c in got["commits"]]
        if len(found) > got["total_commits"] or not got["commits"]:
            break
        page += 1
    if len(found) != got["total_commits"] + 1 or found[-1] != b["to"]:
        raise ValueError(f"{b['what']}: GitHub didn't list every commit of the range: block the whole package or repo")
    return found


def is_of(what, repo, path=""):
    it, what = f"{repo}/{path}".rstrip("/").lower(), what.lower()
    return it == what or it.startswith(what + "/")


def take_off(path, names):
    """The list at `path` without what's blocked, saying what is and why, for nami."""
    l = json.load(open(path))
    entries = [{"what": b["what"], **({"commits": c} if (c := commits_of(b)) else {}), "reason": b["reason"]} for b in blocked(names)]
    off = lambda r: any(is_of(b["what"], r["repo"], r["path"]) and ("commits" not in b or r["commit"] in b["commits"]) for b in entries)
    gone = [r["address"] for r in l["recipes"] if off(r)]
    l["recipes"] = [r for r in l["recipes"] if not off(r)]
    l["blocked"] = entries
    l["made"] = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    with open(path, "w") as f:
        json.dump(l, f, indent=1, ensure_ascii=False)
    print(f"{len(l['recipes'])} entries, {len(entries)} blocked", *(f"taken off: {a}" for a in gone), sep="\n")


def clean(lines):
    """What a build or a check printed, for a file nami signs: no escape sequences, control
    characters or those that hide or turn text around, 20 lines of 200 letters at most (as
    src/community/failed.rs has it)."""
    out = []
    for l in lines if isinstance(lines, list) else []:
        l = re.sub(r"\x1b(\[[^@-~]*[@-~]?|[\]P_^][^\x07\x1b]*(\x07|\x1b\\)?|.)?", "", str(l).replace("\t", " "))
        l = "".join(c for c in l if unicodedata.category(c) not in ("Cc", "Cf", "Cs", "Zl", "Zp")).rstrip()
        if l:
            out.append(l if len(l) <= 200 else l[:199] + "…")
    return out[-20:]


def failed_of(path, previous, tested, repos, out):
    """What failed, for `nami package status`: only packages the list at `path` has as failed, each
    at its commit there. The step and output of a repo fetched this time are the test job's
    (`tested`, which people's code could have changed), of the others the live file's (`previous`)."""
    read = lambda p, d: json.load(open(p)) if p and os.path.exists(p) else d
    of = lambda l: {(f.get("repo"), f.get("path"), f.get("commit")): f for f in l.get("failures", []) if isinstance(f, dict)}
    l, before, now = json.load(open(path)), of(read(previous, {})), of(read(tested, {}))
    fetched = {(d["repo"], d["commit"]) for d in read(repos, []) if d.get("dir")}
    failures = []
    for r in l["recipes"]:
        if r.get("status") != "failed":
            continue
        f = (now if (r["repo"], r["commit"]) in fetched else before).get((r["repo"], r["path"], r["commit"]), {})
        why, step = str(r.get("reason") or ""), f.get("step")
        if step not in ("read", "build", "checks"):
            step = "read" if why.startswith("doesn't read") else "build" if why.startswith("doesn't build") else "checks"
        failures.append({"repo": r["repo"], "package": r["path"].rsplit("/", 1)[-1], "path": r["path"], "commit": r["commit"], "step": step, "output": clean(f.get("output"))})
    with open(out, "w") as f:
        json.dump({"format": 1, "made": l["made"], "failures": failures}, f, indent=1, ensure_ascii=False)
    print(f"{len(failures)} failed, each with its step")


def choose(items, known, names):
    """The repos to read: not the blocked ones, those listed before first, and at most
    MAX_PER_OWNER of one owner."""
    out, of = [], {}
    for it in sorted(items, key=lambda it: it["full_name"] not in known):
        full = it["full_name"]
        owner = full.split("/")[0].lower()
        if any(not b["from"] and is_of(b["what"], full) for b in names):
            print(f"{full}: left out (blocked)", file=sys.stderr)
        elif of.get(owner, 0) >= MAX_PER_OWNER:
            print(f"{full}: left out ({owner} has more than {MAX_PER_OWNER})", file=sys.stderr)
        else:
            of[owner] = of.get(owner, 0) + 1
            out.append(it)
    return out


def unchanged(previous):
    """The commit of each repo whose entries all stand as they are: tested, at one commit."""
    commits = {}
    for r in previous:
        commits.setdefault(r["repo"], set()).add(None if r.get("status") == "untested" else r["commit"])
    return {repo: c.pop() for repo, c in commits.items() if len(c) == 1}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out")
    ap.add_argument("--take-off", help="only this: a list, without what --blocked says")
    ap.add_argument("--failed-of", help="only this: what failed of a list, from --tested (with --repos) and --previous, in --out")
    ap.add_argument("--tested")
    ap.add_argument("--repos")
    ap.add_argument("--previous")
    ap.add_argument("--blocked")
    ap.add_argument("--fixture")
    ap.add_argument("--max-repos", type=int, default=MAX_REPOS)
    a = ap.parse_args()
    if a.take_off:
        return take_off(a.take_off, a.blocked)
    if not a.out:
        ap.error("--out says where")
    if a.failed_of:
        return failed_of(a.failed_of, a.previous, a.tested, a.repos, a.out)
    previous = json.load(open(a.previous)).get("recipes", []) if a.previous and os.path.exists(a.previous) else []
    before = unchanged(previous)
    if a.fixture:
        items = json.load(open(os.path.join(a.fixture, "search.json")))
    else:
        items = search(a.max_repos)
    os.makedirs(a.out, exist_ok=True)
    found, total = [], 0
    for it in choose(items, {r["repo"] for r in previous}, blocked(a.blocked)):
        full = it["full_name"]
        if it.get("private") or it.get("archived") or it.get("disabled") or it.get("size", 0) > MAX_KB:
            print(f"{full}: left out (private, archived or too big)", file=sys.stderr)
            continue
        try:
            if a.fixture:
                sha, committed = it["commit"], it.get("committed", "")
            else:
                sha, committed = newest_commit(full, it.get("default_branch") or "HEAD")
        except Exception as e:  # noqa: BLE001 - one repo's trouble leaves the rest
            print(f"{full}: left out ({e})", file=sys.stderr)
            continue
        entry = {
            "repo": full,
            "commit": sha,
            "committed": committed,
            "stars": it.get("stargazers_count", 0),
            "license": ((it.get("license") or {}).get("spdx_id") or None) if (it.get("license") or {}).get("spdx_id") != "NOASSERTION" else None,
            "description": it.get("description"),
            "dir": None,
        }
        if before.get(full) != sha:
            dest = os.path.join(a.out, full.replace("/", "-"))
            shutil.rmtree(dest, ignore_errors=True)
            if a.fixture:
                shutil.copytree(os.path.join(a.fixture, full.replace("/", "-")), dest)
            else:
                try:
                    if total > MAX_ALL:
                        raise ValueError("no room for more repos")
                    total += unpack(request(f"https://codeload.github.com/{full}/tar.gz/{sha}"), dest)
                except Exception as e:  # noqa: BLE001
                    print(f"{full}: left out ({e})", file=sys.stderr)
                    shutil.rmtree(dest, ignore_errors=True)
                    continue
            entry["dir"] = os.path.abspath(dest)
        found.append(entry)
    with open(os.path.join(a.out, "repos.json"), "w") as f:
        json.dump(found, f, indent=1)
    print(f"{len(found)} repos ({sum(1 for e in found if e['dir'])} new or changed)")


if __name__ == "__main__":
    main()
