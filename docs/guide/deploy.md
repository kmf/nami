# Deploy to servers

`nami deploy` applies the servers' folders of a [config repo](config-repos.md) over SSH. It runs on your computer (Linux or macOS). A server needs an SSH login and nami. There is no central server.

`nami deploy` is experimental. It is tested in virtual machines with Ubuntu 24.04 and Debian 12, not on ARM servers, Fedora or RHEL.

```sh
nami deploy --plan        # what would change on every server
nami deploy web1 web2     # these servers
nami deploy web           # every server whose files list the set shared/web.nami
nami deploy               # every computer in the repo, after listing them and asking
nami deploy status        # commit, drift and failed units of every server
```

## The repo

Each folder at the top of the repo with a `system.nami` is a server. The folder's name is the server's SSH host. This is a complete repo for three servers:

```txt
nami-config/
├── shared/
│   ├── system.nami    # what every server has
│   └── web.nami       # a set for the web servers
├── web1/
│   ├── system.nami
│   └── nami.lock      # written by nami deploy
├── web2/
│   ├── system.nami
│   └── nami.lock
└── db1/
    ├── system.nami
    └── nami.lock
```

`shared/system.nami`

```hcl
from nixpkgs import htop

system {
  packages {
    htop
  }
  files {
    /etc/ssh/sshd_config.d/10-nami.conf {
      content `
        PasswordAuthentication no
        `
      restarts {
        "ssh.service"
      }
    }
  }
}
```

`shared/web.nami`

```hcl
from nixpkgs import caddy

setup web {
  packages {
    ./system.nami
    caddy
  }
  services {
    site {
      run "caddy run --config /etc/site/Caddyfile"
      /etc/site/Caddyfile `
        :8080
        respond "ok"
        `
    }
  }
}
```

`web1/system.nami`

```hcl
system web1 {
  packages {
    ../shared/web.nami
  }
}
```

`web2/system.nami` is the same with the name `web2`.

`db1/system.nami`

```hcl
from nixpkgs import valkey

system db1 {
  packages {
    ../shared/system.nami
    valkey
  }
  services {
    store {
      run "valkey-server --dir /var/lib/store --save 60 1"
    }
    backup {
      script `
        valkey-cli --rdb /var/lib/backup/store.rdb
        `
      at "daily"
    }
  }
}
```

`system.nami` supports the same keys as on [one computer](system-nami.md). Keys that a server's distribution controls, such as `users`, are listed as warnings in the plan and left out. People's folders (`web1/ada/`) and `shared/home/` are not sent.

## SSH

nami runs the `ssh` program of your computer with your `~/.ssh/config`:

`~/.ssh/config`

```txt
Host web1
  HostName 203.0.113.11
  User root

Host web2
  HostName 203.0.113.12
  User ada

Host db1
  HostName 10.0.0.5
  User root
  ProxyJump web1
```

- `--ssh-config <file>` selects another configuration file, for example in CI.
- nami does not ask for passwords and does not read keys. A key with a passphrase must be in `ssh-agent`.
- An unknown host key is refused. Connect once with `ssh web1` to check and accept it.
- Agent forwarding and port forwardings are off for these connections.

### Permissions

The login must be root, or an administrator (group `sudo`, `wheel` or `admin`) who needs no password for nami:

| Login | Used |
|---|---|
| root | Directly |
| An administrator with `sudo` or `doas` without a password | `sudo -n`, `doas -n` |
| An administrator on a server without polkit | nami's daemon |

If the server asks an administrator for a password, allow the one command `nami deploy` runs:

`/etc/sudoers.d/nami-deploy`

```txt
ada ALL=(root) NOPASSWD: /nami/bin/nami deploy-server *
```

This gives `ada` root access through nami: a deployment can change any file and service. nami checks the permissions of every server before it changes one.

### Install nami on a server

If nami is missing on a server, or too old, `nami deploy` asks whether to install it. `--install-nami` installs it without asking. The server downloads nami with the [installer](install.md), which checks nami's signature. This requires root or `sudo`.

## Deploy

```sh
nami deploy web
```

```text
nami-config at 1a2b3c4d5e6f · web1 and web2
web1, web2
  Apps
    ~ caddy 2.10.2 → 2.11.1
  Services
    restart site.service
  …
Deploy to web1, then web2? [y/N] y
→ web1
✓ web1 · change 5 · 14 s
→ web2
✓ web2 · change 8 · 12 s
✓ 2 servers at 1a2b3c4d5e6f in 26 s
```

1. nami reads the commit that is checked out. Uncommitted changes are refused.
2. It sends each server the files that server's `system.nami` needs, over SSH. The servers do not need access to the git host. Remote sets are sent at their pinned commits.
3. Each server computes a [plan](scripts-and-agents.md#plans) against its own state.
4. After you confirm, each server applies its plan by its hash. If the server changed since the plan, it refuses.

The first server is changed alone. The others follow, four at a time. If a server fails, no further server is started:

```text
✗ web1 went back: site.service failed after change 6, so nami went back to change 5
Went back: web1
Not started: web2
error: 0 of 2 servers have 7c8d9e0f1a2b: it failed on web1
```

| Option | Effect |
|---|---|
| `--at-once <n>` | Change `n` servers at a time after the first. Default: 4. |
| `--one-by-one` | Change one server after another. |
| `--keep-going` | Continue with the other servers after a failure, and leave out servers that are not ready. |
| `--yes` | Do not ask. Requires the name of a server or a set. |
| `--dirty` | Deploy the files as they are, with uncommitted changes. The servers' history records it. |

Without a name, `nami deploy` is for every folder in the repo with a `system.nami`, including laptops. It lists each computer it would change and asks:

```text
No server was named, so this changes every computer in the repo that isn't up to date (3):
  db1
  web1
  web2
Deploy to db1, then web1 and web2 together? [y/N]
```

Without a terminal, or with `--yes`, this is refused. `--plan-hash` with the hash of a plan for exactly these computers is accepted.

A server that has the commit's files and no drift is not touched. The computer that runs `nami deploy` is left out if its hostname is a folder in the repo.

## Rollback

A server returns to its previous generation by itself in two cases:

- A service the deployment started or restarted fails, or the server loses its default route ([automatic rollback](changes.md#automatic-rollback)).
- `nami deploy` cannot open a new SSH connection within 60 seconds of the change. This covers errors in sshd, firewall and network configuration.

The change runs in a process of its own on the server. It finishes, or returns, without the SSH connection and without your computer. If `nami deploy` ends before it has confirmed the change (it was killed, or your computer lost its network), the server returns to its previous generation after those 60 seconds. Until then it refuses another deployment and says how many seconds remain. If the server restarts before the deployment is confirmed, it returns to the previous generation at startup. 16 MB of its disk are reserved for the return until then; without that space, the deployment is refused.

The previous files in `/etc/nami` and the `/etc` files the deployment changed are restored, including edits made by hand. Their `reload` commands and `restarts` run again. An action of a script is not undone: a service that changes the network with commands needs an `ExecStopPost` that reverts it.

To revert one server later, run `nami undo --system` on it:

```sh
ssh web1 nami undo --system
```

This also restores the sets and package folders of the previous deployment. The next `nami deploy` applies the repo again.

## Lock files

Each server's `nami.lock` in the repo determines the build of every package. A deployment uses the packages and the catalog in it, and does not change it. The daily update of a deployed server updates nami, not the packages.

If a `nami.lock` lacks a package, `nami deploy` resolves it, writes the file in your working tree and stops:

```text
→ web1: resolving what nami.lock lacks
✓ Wrote web1/nami.lock
  + caddy 2.11.1
error: web1/nami.lock lacked something: it's written now, and nothing was deployed
```

Commit the file and deploy again. Packages are resolved on a server, because each architecture has its own catalog. A new server receives the versions and the catalog of the other servers with the same architecture, so the same package is the same build on each of them. x86_64 and ARM servers can be in one repo.

`--upgrade` writes the lock files anew with the newest packages, and updates pinned remote sets. It deploys nothing:

```sh
nami deploy --upgrade
git commit -am "Newer packages" && nami deploy
```

## Status

```sh
nami deploy status
```

```text
✓ db1   change 3 · 1a2b3c4d5e6f by ada, 2 hours ago
⚠ web1  change 6 · 1a2b3c4d5e6f by ada, 2 hours ago
    ⚠ change 6 is in use, made by sam: the deploy made change 5
    ⚠ /etc/nami-config/web1/system.nami was changed
✓ web2  change 8 · 1a2b3c4d5e6f by ada, 2 hours ago
```

It reports each server's current generation, the deployed commit, who deployed it, the failed systemd units, and differences from the deployment: another generation, changed files in `/etc/nami`, `/etc` files edited by hand, and changed units.

On a server, `nami history --system` and `nami why <package>` name the commit, the repo and who deployed each change.

## Secrets

Sealed [secrets](secrets.md) in `files` are sent sealed. The server decrypts them with its own key when it writes the file, with mode `0600` unless `mode` is set. If a server cannot decrypt a secret it needs, nothing is changed and nami prints the command that grants access:

```text
db1
  ✗ db1 can't open the secrets in /etc/backup.env; nothing was changed
    In the config repo, on a computer that can open them: `nami secret allow db1 age1k8yq…`, then commit
```

Every recipient in `.nami-recipients` can decrypt every secret in that folder and below. To restrict a secret to one server, put a `.nami-recipients` in the server's folder.

Secrets that git sealed in a file of the server's `etc/` folder ([Secrets in settings files](program-settings.md#secrets-in-settings-files)) are decrypted by the server in the same way. `nami secret allow` does not encrypt these files again. Add them to git again afterwards:

```sh
git rm --cached db1/etc/app/app.ini && git add db1/etc/app/app.ini
```

## CI

Review the plan of a commit, then deploy exactly that plan:

```sh
nami deploy --plan --json > plan.json
nami deploy --plan-hash "$(jq -r .hash plan.json)" --json
```

The hash covers the servers, their files and each server's plan. If one of them changed, nothing is changed and the command fails with `plan_changed`. `changed` names the servers if the plan was made on the same computer.

`--plan --json` prints:

| Field | Value |
|---|---|
| `repo`, `commit`, `dirty` | What is deployed. |
| `hash` | The argument of `--plan-hash`. |
| `changes` | Whether a server would change. |
| `servers[]` | `server`, `system`, `plan_hash`, `changes`, `in_use` (the server already has these files), `notes` and `plan`, in the format of [`nami apply --plan --json`](scripts-and-agents.md#plans). A server that is not ready has `error` instead. |

A deployment prints `{"ok": true, "servers": [...]}`. If a server failed, it prints an [error](scripts-and-agents.md#handle-errors) with the same `servers` list. Each has a `result`:

| `result` | Meaning |
|---|---|
| `deployed` | It has the commit. `change` is its generation. |
| `unchanged` | It had the commit already. |
| `went_back` | The change failed or the server lost contact. It has its previous generation, `change`. |
| `failed` | It refused or failed before the change. Nothing was changed on it. |
| `stuck` | The change failed and could not be reverted completely, or it was reverted and the server still refuses new connections. `error` says which. |
| `unknown` | It does not answer. It returns to its previous generation by itself if it was not reached after the change. |
| `not_started` | An earlier server failed. |

## Agents

An agent can run `nami deploy --plan` and `nami deploy status`. To deploy, the [rules for agents](agents.md#what-an-agent-may-change) of every server in `/etc/nami/agents.nami` must allow `system` and each kind of change. Otherwise the command fails with `needs_person` and changes nothing. In the repo, the file is `web1/agents.nami`. Rules in a commit apply after a person has deployed them.

## Supported servers

| Server | Support |
|---|---|
| Ubuntu, Debian, Fedora | Tested, with systemd. Other distributions with systemd are expected to work. |
| Alpine Linux | Packages and `/etc` files. Services need systemd and are left out. |
| x86_64 | Tested |
| ARM | Supported, in the same repo. Not tested. |
| macOS | Not supported as a server |

- Homebrew casks and formulae cannot be deployed: they are not locked before they are installed.
- Packages from the AUR, and registry packages that run code when they are built, need an approval that `nami deploy` cannot give. They are deployed only if the server's `nami.lock` contains them.
- The files sent to a server are limited to 512 MB, or 11 MB through nami's daemon.
