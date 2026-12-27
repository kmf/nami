"""Tests for closures.py's closures in parts, and uncached.py's sets Hydra
doesn't build: python3 -I index/closures-test.py"""
import contextlib
import hashlib
import importlib.util
import io
import json
import os
import sys
import tempfile
import unittest

here = os.path.dirname(os.path.abspath(__file__))


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(here, file))
    m = importlib.util.module_from_spec(spec)
    argv, sys.argv = sys.argv, [file]
    try:
        spec.loader.exec_module(m)
    finally:
        sys.argv = argv
    return m


closures = load("closures", "closures.py")
uncached = load("uncached", "uncached.py")
sha = lambda text: hashlib.sha256(text.encode()).hexdigest()


class InParts(unittest.TestCase):
    def test_each_part_once_by_its_sha256(self):
        closures.parts = io.StringIO()
        closures.parts_seen.clear()
        drv = {"env": {"name": "ggplot2"}, "outputs": {"out": {"path": "x"}}}
        whole = {"top": "a.drv", "cached": {"c.drv": {"out": "c"}}, "drvs": {"a.drv": drv, "b.drv": {"env": {}}}, "srcs": {"/nix/store/p": "UEFUQ0g="}}
        one = closures.in_parts(whole)
        again = closures.in_parts({**whole, "top": "b.drv"})
        lines = [json.loads(l) for l in closures.parts.getvalue().splitlines()]
        self.assertEqual(len(lines), 3, "a part two closures share is kept once")
        held = dict(lines)
        for h, text in held.items():
            self.assertEqual(sha(text), h)
        self.assertEqual(json.loads(held[one["drvs_by_sha256"]["a.drv"]]), drv)
        self.assertEqual(held[one["srcs_by_sha256"]["/nix/store/p"]], "UEFUQ0g=")
        self.assertEqual((one["top"], one["cached"], again["top"]), ("a.drv", whole["cached"], "b.drv"))
        self.assertNotIn("drvs", one)


class Sets(unittest.TestCase):
    def test_a_set_hydra_doesnt_build_keeps_its_closures(self):
        sets = {"rPackages"}
        self.assertTrue(uncached.in_sets("rPackages.tidyverse", sets))
        self.assertFalse(uncached.in_sets("rPackages", sets))
        self.assertFalse(uncached.in_sets("haskellPackages.foo", sets))
        with tempfile.TemporaryDirectory() as out:
            os.makedirs(os.path.join(out, "drvs"))
            jobs = os.path.join(out, "jobs.jsonl")
            with open(jobs, "w") as f:
                for attr in ("rPackages.tidyverse", "haskellPackages.failed", "lutris"):
                    f.write(json.dumps({"attr": attr, "outputs": {"out": f"/nix/store/x-{attr}"}, "meta": {}}) + "\n")
            parts = {"top": "t.drv", "cached": {}, "drvs_by_sha256": {}, "srcs_by_sha256": {}}
            whole = {"top": "f.drv", "cached": {}, "drvs": {"f.drv": {"outputs": {"out": {"path": "/nix/store/y-f"}}}}, "srcs": {}}
            for attr, c in (("rPackages.tidyverse", parts), ("haskellPackages.failed", whole)):
                with open(os.path.join(out, "drvs", f"{attr}.closure.json"), "w") as f:
                    json.dump(c, f)
            unfree = os.path.join(out, "unfree.tsv")
            open(unfree, "w").close()
            uncached.keep(jobs, out, unfree, sets)
            self.assertEqual(sorted(os.listdir(os.path.join(out, "drvs"))), ["rPackages.tidyverse.closure.json"])

    def test_what_a_mac_compiles(self):
        job = lambda attr, **meta: {"attr": attr, "drvPath": f"/nix/store/{attr}.drv", "system": "aarch64-darwin", "outputs": {"out": f"/nix/store/x-{attr}"}, "meta": meta}
        every = [job("jq"), job("librewolf", hydraPlatforms=[]), job("slack", unfree=True), job("dasher"), job("code-server"), job("tarsnapper"), job("rPackages.abc")]
        row = lambda title, attr: f'''<td> <img src="https://hydra.nixos.org/static/images/x.svg" height="16" width="16" title="{title}" alt="{title}" class="build-status" />        </td>      <td><a class="row-link" href="https://hydra.nixos.org/build/358195400">358195400</a></td>        <td>
          <a href="https://hydra.nixos.org/build/358195400">{attr}.aarch64-darwin</a>        </td> <td>x</td>'''
        page = "".join(row(*r) for r in [("Failed", "dasher"), ("Dependency failed", "quota"), ("Output size limit exceeded", "code-server"), ("Aborted", "opencode"), ("Timed out", "dovecot"), ("Succeeded", "jq")])
        page += '<div id="tabs-inputs">' + row("Succeeded", "dasher")
        said = uncached.outcomes(page, "aarch64-darwin")
        self.assertEqual(said, {"dasher": "Failed", "quota": "Dependency failed", "code-server": "Output size limit exceeded", "opencode": "Aborted", "dovecot": "Timed out", "jq": "Succeeded"})
        every += [job("quota"), job("opencode"), job("dovecot")]

        def decided(ask):
            printed = io.StringIO()
            with contextlib.redirect_stdout(printed), contextlib.redirect_stderr(io.StringIO()):
                uncached.mac(jobs, out, "https://releases.example/x", ask)
            return [l.split("\t")[0] for l in printed.getvalue().splitlines()]

        with tempfile.TemporaryDirectory() as out:
            jobs = os.path.join(out, "jobs.jsonl")
            with open(jobs, "w") as f:
                f.writelines(json.dumps(j) + "\n" for j in every)
            with open(os.path.join(out, "uncached.txt"), "w") as f:
                f.writelines(j["attr"] + "\n" for j in every if j["attr"] != "jq")
            # Not what's cached, unfree or in a set, nor what Hydra failed to build.
            self.assertEqual(decided(lambda release, system: said), ["librewolf", "code-server", "tarsnapper"])
            with open(os.path.join(out, "hydra.txt")) as f:
                why = dict((l.split("\t")[0], l.rstrip("\n").split("\t")[1:]) for l in f)
            self.assertEqual((why["dasher"], why["tarsnapper"]), (["leave out", "Failed"], ["build", "no build of Hydra's"]))
            # Hydra doesn't answer: only what it never builds.
            self.assertEqual(decided(lambda release, system: None), ["librewolf"])


if __name__ == "__main__":
    unittest.main()
