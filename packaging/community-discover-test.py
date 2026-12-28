"""Tests of packaging/community-discover.py: python3 -I packaging/community-discover-test.py
(no network)"""
import importlib.util
import io
import json
import os
import tarfile
import tempfile
import unittest

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("discover", os.path.join(here, "community-discover.py"))
d = importlib.util.module_from_spec(spec)
spec.loader.exec_module(d)


def tarball(files):
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w:gz") as t:
        for name, data in files:
            m = tarfile.TarInfo("repo-abc/" + name)
            m.mode = 0o755 if name.endswith(".sh") else 0o644
            if data is None:
                m.type, m.linkname = tarfile.SYMTYPE, "/etc/passwd"
                t.addfile(m)
            else:
                m.size = len(data)
                t.addfile(m, io.BytesIO(data))
    return out.getvalue()


class Discover(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dest = os.path.join(self.tmp.name, "r")

    def tearDown(self):
        self.tmp.cleanup()

    def test_only_package_folders_and_no_links(self):
        d.unpack(tarball([("packages/x/package.nami", b"x"), ("packages/x/link", None), ("src/big", b"y"), ("packages/../../../out", b"z")]), self.dest)
        self.assertEqual([f for _, _, fs in os.walk(self.tmp.name) for f in fs], ["package.nami"])

    def test_a_package_of_its_own_repos_code_gets_the_repo(self):
        files = [("packages/x/package.nami", b"package x {\n\tsource ../..\n}\n"), ("packages/y/package.nami", b"package y {\n\trequires ../x\n}\n"), ("bootstrap.sh", b"#!/bin/sh\n"), ("src/a", b"a"), ("src/link", None), ("../../out", b"z")]
        there = lambda: sorted(os.path.relpath(os.path.join(at, f), self.tmp.name) for at, _, fs in os.walk(self.tmp.name) for f in fs)
        self.assertEqual(d.unpack(tarball(files), self.dest), sum(len(b) for n, b in files if b and ".." not in n))
        self.assertEqual(there(), ["r/bootstrap.sh", "r/packages/x/package.nami", "r/packages/y/package.nami", "r/src/a"])
        self.assertTrue(os.access(os.path.join(self.dest, "bootstrap.sh"), os.X_OK) and not os.access(os.path.join(self.dest, "src/a"), os.X_OK))
        # Too big for that: its package folders are still read.
        was, d.MAX_FILES_WHOLE = d.MAX_FILES_WHOLE, 3
        try:
            d.unpack(tarball(files), self.dest)
        finally:
            d.MAX_FILES_WHOLE = was
        self.assertEqual(there(), ["r/packages/x/package.nami", "r/packages/y/package.nami"])

    def test_what_unpacks_too_big_is_refused(self):
        for limit, files in [("MAX_UNPACKED", [("src/zeros", bytes(3 << 20))]), ("MAX_KEPT", [("packages/x/zeros", bytes(3 << 20))])]:
            was = getattr(d, limit)
            setattr(d, limit, 2 << 20)
            try:
                self.assertLess(len(tarball(files)), 1 << 20)
                self.assertRaises(ValueError, d.unpack, tarball(files), self.dest)
            finally:
                setattr(d, limit, was)
        was, d.MAX_FILES = d.MAX_FILES, 10
        try:
            self.assertRaises(ValueError, d.unpack, tarball([(f"packages/x/{i}", b"") for i in range(11)]), self.dest)
        finally:
            d.MAX_FILES = was
        self.assertRaises(ValueError, d.read_most, io.BytesIO(bytes(11)), 10)

    def test_blocked_and_many_of_one_owner(self):
        names = self.names("eve Steals keys.\ngithub:Bob/bad It mines.\nbob/good/packages/x One of its packages.\nada/x@" + "1" * 40 + " Only once.\n")
        items = [{"full_name": n} for n in ["Eve/a", "bob/bad", "bob/good", "ada/x"] + [f"mal/{i}" for i in range(50)]]
        got = [i["full_name"] for i in d.choose(items, {"ada/x"}, names)]
        self.assertEqual(got[:2], ["ada/x", "bob/good"])
        self.assertEqual(len(got), 2 + d.MAX_PER_OWNER)

    def names(self, text):
        path = os.path.join(self.tmp.name, "blocked")
        with open(path, "w") as f:
            f.write(text)
        return d.blocked(path)

    def test_a_block_says_why_and_its_range(self):
        for bad in ["eve\n", "eve/x@abc Short.\n", "eve@" + "1" * 40 + " An owner has no commits.\n", "eve/x@main Why.\n"]:
            self.assertRaises(ValueError, self.names, bad)
        a, b, c = "a" * 40, "b" * 40, "c" * 40
        was = d.request
        try:
            d.request = lambda url: json.dumps({"status": "ahead", "total_commits": 2, "commits": [{"sha": b}, {"sha": c}]})
            self.assertEqual(d.commits_of(self.names(f"eve/x@{a}..{c} Why.\n")[0]), [a, b, c])
            d.request = lambda url: json.dumps({"status": "diverged", "total_commits": 2, "commits": [{"sha": b}, {"sha": c}]})
            self.assertRaises(ValueError, d.commits_of, self.names(f"eve/x@{a}..{c} Why.\n")[0])
            d.request = lambda url: json.dumps({"status": "ahead", "total_commits": 9, "commits": []})
            self.assertRaises(ValueError, d.commits_of, self.names(f"eve/x@{a}..{c} Why.\n")[0])
        finally:
            d.request = was

    def test_taken_off_the_list(self):
        a, b = "a" * 40, "b" * 40
        entry = lambda repo, name, commit: {"repo": repo, "path": f"packages/{name}", "address": f"github:{repo}/packages/{name}", "commit": commit}
        path = os.path.join(self.tmp.name, "list.json")
        with open(path, "w") as f:
            json.dump({"format": 1, "recipes": [entry("Eve/p", "x", a), entry("bob/p", "x", a), entry("bob/p", "xy", a), entry("cat/p", "x", a), entry("cat/p", "y", b)]}, f)
        self.names(f"# a comment\neve Why.\nbob/p/packages/x Because.\ncat/p@{a} That commit.\n")
        d.take_off(path, os.path.join(self.tmp.name, "blocked"))
        got = json.load(open(path))
        self.assertEqual([r["address"] for r in got["recipes"]], ["github:bob/p/packages/xy", "github:cat/p/packages/y"])
        self.assertEqual(got["blocked"], [{"what": "eve", "reason": "Why."}, {"what": "bob/p/packages/x", "reason": "Because."}, {"what": "cat/p", "commits": [a], "reason": "That commit."}])

    def test_read_again_when_not_all_of_it_was_tested(self):
        r = lambda repo, commit, status="listed": {"repo": repo, "commit": commit, "status": status}
        got = d.unchanged([r("a/a", "1"), r("a/a", "1", "failed"), r("b/b", "1"), r("b/b", "2"), r("c/c", "1", "untested"), r("c/c", "1")])
        self.assertEqual(got, {"a/a": "1"})


if __name__ == "__main__":
    unittest.main()
