# Container images

## Make an image

`nami image` makes a container image of the project in the current folder.

`project.nami`

```hcl
from nixpkgs import nodejs

project shop {
  packages {
    nodejs 24
  }
  tasks {
    start "node server.js"
  }
}
```

```sh
nami image
```

```text
✓ shop.tar
  sha256:5a33ee2a32c15b7727e205e3d0ef5b916c54f2dc02834abcc55b3407fc5a5637
  linux/amd64 · 81 MB compressed · 237 MB unpacked · 28 layers
  starts     node server.js  (the task start)
  as         user 65532 in /app
  app        8 files, 9 KB  (built as `nami bundle` builds it: Node.js (package.json))
  packages   nodejs 24.22.3, and the 32 they need
  largest    nodejs-slim 24.22.3 87 MB, icu4c 78.3 42 MB, glibc 2.44-94 36 MB, lief 1.0.0 14 MB
  left out   .env: a file of environment variables, which may be secret

  Run it: docker load -i shop.tar && docker run --rm --read-only --tmpfs /tmp shop:latest
```

`shop.tar` is an OCI archive. Docker, Podman and containerd load it. nami writes it without a container runtime, a Dockerfile or root. The packages are the builds in `nami.lock`.

```sh
nami image --tag shop:1.2 --load             # into the local Docker, or Podman if there is no Docker
nami image --push ghcr.io/ada/shop:1.2       # to a registry
nami image --dry-run                         # list every file and store path; write no image
```

## Contents

| Part | What it is |
|---|---|
| Packages | The project's `packages` and everything they need, in `/nix/store`. |
| App | The project's own files, in `/app`. |
| `/etc` | `passwd`, `group`, `nsswitch.conf` and CA certificates. |
| `/tmp`, `/home/app` | Empty folders. |

nami leaves out packages that only build or check code, and names them: compilers and build tools (`rustc`, `cargo`, `go`, `gcc`, `cmake`), linters, debuggers, and libraries. A library or runtime that the built app refers to is in the image, listed or not. `--with git` keeps a package nami would leave out. `--without ripgrep` leaves one out. The packages of the project's services are not in the image.

`python3` is 145 MB unpacked, so the image of a Python script is about 98 MB compressed.

There is no shell in the image. `--shell` adds bash and coreutils, `/bin/sh` and `/usr/bin/env`.

## The app's files

nami uses the first of these that the project has:

1. **`build` in `bundle`**: what that command installs ([more](ship-your-app.md#set-the-build-command)).
2. **A task named `build` with `outputs`**: nami runs the task, and takes its outputs.
3. **A project `nami bundle` can build**: `Cargo.toml`, `go.mod`, `package.json`, `pyproject.toml`, `CMakeLists.txt`, `meson.build`, `build.zig` or a `.csproj`. nami builds a copy of the files git tracks. A Node.js app has its `dependencies`, not its `devDependencies`.
4. **Otherwise**: the files git tracks. Without a git repository, all files that `.gitignore` does not list.

A static site, with a task that builds it:

`project.nami`

```hcl
from nixpkgs import {
  hugo
  static-web-server
}

project shop {
  packages {
    hugo
    static-web-server
  }
  tasks {
    build {
      run "hugo --destination dist"
      inputs {
        content/**
        layouts/**
        hugo.toml
      }
      outputs {
        dist/**
      }
    }
    start "static-web-server --root dist --port 8080"
  }
}
```

```sh
nami image --without hugo
```

- **Paths.** A file keeps its path: `dist/index.html` is `/app/dist/index.html`. A program built from `Cargo.toml` or `go.mod` is `/app/bin/<name>`.
- **Go.** With cgo, which is on by default, the program needs glibc (36 MB). `CGO_ENABLED "0"` in `environment` makes a static program.
- **More files.** `--files "templates/**"` adds files of the project. It can be repeated.
- **Never included.** `project.nami`, `nami.lock`, `.nami`, `.git`, `.github`, and secrets.
- **Uncommitted changes** to tracked files are included. A file git does not track is left out and named.

## The command it starts

The image starts the task named `start`. `--run` sets another command. Without either, it starts the app's own program: the program of a Rust or Go project, `bin` or `main` in `package.json`, the entry point in `[project.scripts]`, or the only program in the task's `outputs`.

```sh
nami image --run "node worker.js"
docker run --rm shop:latest --port 9000      # arguments go to the program
```

The program is process 1, with no shell before it, so it receives `SIGTERM` when the container is stopped. The kernel does not end process 1 for a signal it does not handle: handle `SIGTERM`, or use `docker run --init`.

A command with `$PORT`, `&&` or `|` needs a shell. nami reports it. With `--shell`, `node server.js --port $PORT` runs as `exec node server.js --port $PORT`, and the program is still process 1. `npm start` also needs a shell; name the program instead: `node server.js`.

## Run it

The program runs as user and group 65532 in `/app`. The user owns only `/home/app`. The image works with a read-only root file system if the program writes only to `/tmp` or a volume.

```sh
docker run --rm --read-only --tmpfs /tmp --cap-drop ALL -p 8080:8080 shop:1.2
```

`deployment.yaml`

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: shop
spec:
  selector:
    matchLabels: { app: shop }
  template:
    metadata:
      labels: { app: shop }
    spec:
      containers:
        - name: shop
          image: ghcr.io/ada/shop:1.2
          ports:
            - containerPort: 8080
          securityContext:
            runAsNonRoot: true
            readOnlyRootFilesystem: true
            allowPrivilegeEscalation: false
            capabilities:
              drop: [ALL]
          volumeMounts:
            - name: tmp
              mountPath: /tmp
      volumes:
        - name: tmp
          emptyDir: {}
```

## Variables

The image has the project's `environment`. `$NAMI_PROJECT` is `/app` in it, and `$PATH` is the image's. A value with another variable of your computer, such as `$HOME/data`, is left out and named. `--env` sets a variable for the image alone:

```sh
nami image --env NODE_ENV=production
```

## Secrets

Anyone who can pull an image can read everything in it. These are left out, and nami names each one:

- a sealed secret in `environment` ([more](secrets.md))
- a variable whose name ends in `TOKEN`, `PASSWORD`, `SECRET`, `API_KEY` or similar, or whose value is an address with a password in it
- `.env` files, private keys, keystores, and files of passwords such as `.netrc`

The build of a Cargo, Go, Node.js or Python project does not receive them either. nami does not detect a password written inside another file.

Set them when the container runs:

```sh
docker run --rm --env-file prod.env shop:1.2
```

## Push to a registry

```sh
docker login ghcr.io          # or: podman login ghcr.io
nami image --push ghcr.io/ada/shop:1.2
```

nami uses the sign-in Docker or Podman keeps: `~/.docker/config.json`, `~/.config/containers/auth.json` or `$XDG_RUNTIME_DIR/containers/auth.json`, and their credential helpers. It does not store or print them. It sends only layers the registry does not have, over HTTPS. A registry on `localhost` can use HTTP.

In a pipe or a script, `nami image` prints only the digest, and with `--push` the full reference: `ghcr.io/ada/shop@sha256:5a33…`. `--json` prints everything it knows about the image.

### From GitHub Actions

`.github/workflows/image.yml`

```yaml
name: Image
on:
  push:
    branches: [main]
permissions:
  contents: read
  packages: write
jobs:
  image:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: docker/login-action@v3
        with:
          registry: ghcr.io
          username: ${{ github.actor }}
          password: ${{ secrets.GITHUB_TOKEN }}
      - run: curl -fsSL https://namios.dev/install | sh -s -- --no-app
      - run: /nami/bin/nami image --locked --push ghcr.io/${{ github.repository }}:latest
```

The repository's name must be in lowercase letters.

## Other processors

`--arch` takes `x86` or `arm`. With both, one tag has an image for each.

```sh
nami image --arch arm
nami image --push ghcr.io/ada/shop:1.2 --arch x86,arm
```

The packages come ready-built from the catalog for that processor, and `nami.lock` pins them. Nothing is emulated. These need Linux on that processor, for example GitHub's `ubuntu-24.04-arm`:

- an app nami compiles, or a Python project with a `pyproject.toml`
- a package that is not from nixpkgs, or that no binary cache has

A Node.js project, a script and a static site work from any computer. So does a program your own `build` task cross-compiles: nami checks the processor of every program in its `outputs`.

On a Mac, `nami image` makes an image for Linux on the Mac's processor, with the same limits.

## Same digest

The same commit, `nami.lock` and nami version give the same digest on every computer. Files have a fixed date and owner and a fixed order. The image's date is the commit's, or 1970 if tracked files have changed. `SOURCE_DATE_EPOCH` sets another.

This includes apps nami builds from `Cargo.toml`, `go.mod`, `package.json` with a lock file, or `pyproject.toml` with `uv.lock`. For the outputs of your own `build` task, it depends on the task. A native npm package that is compiled when it is installed can differ.

## Layers

Each package of 512 KB or more has its own layer, up to 80. Smaller ones share 8. The app is the last layer. After a change to the app, only that layer is sent. After an upgrade of one package, its layer is sent, and those of the packages that depend on it, because their store paths change too.

Layers are compressed with gzip, which all registries and container runtimes read.

## Labels and package list

The image has the labels and annotations `org.opencontainers.image.title`, `version`, `created`, `revision` and `source`. `revision` is the commit; it is missing if tracked files have changed.

`--sbom shop.spdx.json` writes the image's packages, their versions, hashes and dependencies as SPDX 2.3. It does not list packages from npm, PyPI or crates.io, which are in the project's own lock files.

## Options

| Option | Effect |
|---|---|
| `--tag shop:1.2` | Sets the name and tag. Default: the project's name and `latest`. |
| `-o, --output shop.tar` | Sets the archive to write. |
| `--load` | Loads the image into Docker or Podman. |
| `--push ghcr.io/ada/shop:1.2` | Sends it to a registry. |
| `--run "node server.js"` | Sets the command. |
| `--shell` | Adds a shell. |
| `--env NAME=value` | Sets a variable. |
| `--files "templates/**"` | Adds files of the project. |
| `--with`, `--without` | Keeps or leaves out a package. |
| `--arch x86,arm` | Sets the processors. |
| `--sbom shop.spdx.json` | Writes the package list. |
| `--locked` | Fails instead of changing `nami.lock`. |
| `--dry-run` | Builds the app and lists the contents. |
| `--json` | Prints the result as JSON. |
