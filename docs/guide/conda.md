# Packages from conda-forge

## Install a package

```sh
nami install conda:ffmpeg
nami install conda:libgdal-core@3.13
```

`~/.config/nami/user.nami`

```diff
  from nixpkgs import ripgrep
+ from conda import {
+   ffmpeg
+   libgdal-core
+ }

  user ada {
    packages {
      ripgrep
+     ffmpeg
+     libgdal-core 3.13
    }
  }
```

conda-forge is the only channel. Its package names contain small letters.

A version matches by its parts: `ffmpeg 7` is any 7.x. Without a version, nami installs the newest version whose builds fit together on this computer.

A package without programs, such as a library, is not installed. If a package contains no files, only dependencies (`jupyter`), nami installs the programs of its direct dependencies.

`nami info conda:ffmpeg` shows the version, programs, number of packages and download size. `nami versions conda:ffmpeg` lists the versions. `nami search ffmpeg --source conda` searches package names; conda-forge's index has no descriptions.

## Dependencies

conda-forge builds each package against its own libraries, so a program comes with all its dependencies: ffmpeg is 139 packages. nami selects their builds with resolvo, a SAT solver, from conda-forge's repodata: `depends` and `constrains`, then the highest version, the highest build number and the newest dependencies.

conda describes what a computer provides as virtual packages. nami uses these values:

| Virtual package | Value |
|---|---|
| `__glibc` | The version of nixpkgs' glibc, which the programs run with. The distribution's own glibc is not used. |
| `__osx` | The version of macOS. |
| `__linux` | The version of the running kernel. |
| `__archspec` | `x86_64`, `aarch64` or `m1`: the baseline of the architecture, so `nami.lock` works on other computers. |
| `__cuda` | Absent. Builds that need CUDA are not selected. |

## Environment

Each program and its dependencies are one path in the nami store, separate from every other program's. Only the programs, manual pages (sections 1, 5, 7 and 8) and shell completions of the package itself are linked into your profile.

nami makes the environment in its build sandbox, without network:

1. The archives (`.conda` or `.tar.bz2`) are unpacked in dependency order.
2. The path that each file was built for is replaced with the store path, as conda does it: in text, and in binary files within the same length.
3. On Linux, programs are patched to use nixpkgs' loader, so they run on every distribution, including those with musl. Every library a program loads when it starts must be in the environment. Otherwise nothing is installed and nami names it.
4. On macOS, changed files are signed again, ad hoc.
5. `noarch` Python packages are installed for the environment's Python, with their entry points.
6. Activation scripts (`etc/conda/activate.d`) run once. The variables they set, such as `GDAL_DATA` and `JAVA_HOME`, are set when a program starts, with the environment's `bin` first in `PATH`. `CONDA_PREFIX` is not set.

**Post-link scripts do not run.** conda runs such a script after installation, for example to update the cache of `gdk-pixbuf`. Few packages have one. nami prints the package's name and installs it without the script.

## Verification

Each archive is checked against the SHA-256 in conda-forge's repodata before it is unpacked. The repodata has no signature: it is verified only by TLS. The SHA-256 detects a download that differs from the published one. It does not verify who built the package.

## Pins and updates

`nami.lock` records the address and SHA-256 of every archive, for each system that has the same version:

```json
"conda": {
  "conda:ripgrep": {
    "aarch64-darwin": {
      "version": "16.0.0",
      "packages": [
        {
          "url": "https://conda.anaconda.org/conda-forge/osx-arm64/ripgrep-16.0.0-ha19a7bb_0.conda",
          "sha256": "14728b5cb9fa3b05c74b7eeae3989f455ee2044f49ee5c38a9113106c18403f6"
        }
      ]
    }
  }
}
```

The pins for other systems assume macOS 14, Linux 5.10 and glibc 2.40.

- `nami apply` installs the pinned archives. `nami apply --locked` looks up nothing.
- `nami upgrade` solves again. It updates dependencies even if the program's version is unchanged. If conda-forge cannot be reached, the pins are unchanged and nami prints a message.
- `nami undo` returns to the previous environment.
- With [`keep`](keep.md), every archive is kept by its SHA-256.

To solve, nami downloads the package index of each of the four systems and of `noarch` (2.7 MB together, used for 20 minutes), and a file of a few kilobytes for each package it considers. It keeps those files by their SHA-256.

## Limits

- No other channels, and no packages that need CUDA.
- No environments to activate, and no `conda` command. For a project's Python packages, see [Projects](projects.md).
- `etc/conda/env_vars.d` is not read. nami prints a message if a package has one.
