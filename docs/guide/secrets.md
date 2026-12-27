# Secrets

## Add a secret

`secret` before a value marks it as a secret.

`~/.config/nami/user.nami`

```hcl
user ada {
  environment {
    GITHUB_TOKEN secret "ghp_abc123"
  }
}
```

```sh
nami secret seal
```

`~/.config/nami/user.nami`

```diff
  user ada {
    environment {
-     GITHUB_TOKEN secret "ghp_abc123"
+     GITHUB_TOKEN secret "YWdlLWVuY3J5cHRpb24ub3JnL3YxCi0+IFgyNTUxOSBrUnZ1T2pMcXNh…"
    }
  }
```

A sealed value is safe to commit. Sealing preserves comments and layout. A file with an unsealed secret cannot be applied.

Secrets are encrypted with [age](https://age-encryption.org) for every recipient in the repo's `.nami-recipients`. nami decrypts a secret only where it is used, never into `/nix/store`.

## Supported locations

A secret is one value: text or a number. In a settings file, seal only the secret setting.

`~/.config/nami/user.nami`

```hcl
user ada {
  environment {
    API_KEY secret "sk_live_123"
  }
  files {
    ~/.config/rclone/rclone.conf {
      s3 {
        type "s3"
        secret_access_key secret "has # and: in it"
      }
    }
    ~/.netrc {
      content secret "machine example.org login ada password hunter2"
      mode "0400"
    }
  }
}
```

| File | Supported in |
|---|---|
| `user.nami` | `environment` values and `files` |
| `project.nami` | `environment` values, and a service's `environment` and `exports` |
| `system.nami` | `files` |

Each apply writes the secret variables and files of `user.nami` with access for your account only. A project's secrets exist only in the environment of `nami shell`, `nami run` and `nami up` ([Projects](projects.md)).

## Secrets in system.nami

In `/etc/nami/system.nami`, a file in `/etc` can contain secrets. The computer decrypts them with its own key when it writes the file. The file belongs to root with mode `0600`. `owner`, `group` and `mode` change that.

`/etc/nami/system.nami`

```hcl
system {
  files {
    /etc/backup.env {
      content secret "PASSWORD=hunter2"
      mode "0640"
    }
  }
}
```

If the computer cannot decrypt a secret, `nami apply --system` changes nothing and prints the `nami secret allow` command with the computer's public key. nami creates the key, `/nami/keys/age.key`, the first time a file needs it. The decrypted file is on the disk, and never in `/nix/store`.

## Keys

`nami secret key` prints your public key. If there is none, it creates a key pair.

```sh
nami secret key
```

```text
made your key: /home/ada/.config/nami/age.key (back it up; it never goes into git)
age1ql3z7hjy54pw3hyww5ayyfg7zqgvc7w3j2elw8zmrj2kg5sfn9aqmcac8p
```

nami also decrypts with your SSH key, `~/.ssh/id_ed25519` or `id_rsa`. Back up `age.key`: without it or another recipient's key, secrets cannot be decrypted.

## Grant access

`nami secret allow` adds a recipient's public key. Run it in the repo, on a computer that can decrypt the secrets.

```sh
nami secret allow sam age1u8fhn2k5t2f6...    # their `nami secret key`
nami secret allow sam ~/sam.pub              # or their SSH public key
git commit -am "sam can open the secrets" && git push
```

`.nami-recipients`

```diff
  ada age1ql3z7hjy54pw3hyww5ayyfg7zqgvc7w3j2elw8zmrj2kg5sfn9aqmcac8p
+ sam age1u8fhn2k5t2f6...
```

`allow` also re-encrypts every secret for all recipients. `--remove` removes a recipient and lists the secrets they could decrypt, so that you can change each one.

## Edit or read a secret

```sh
nami secret edit user.nami                # opens with secrets shown, seals on save
nami secret show user.nami                # list them
nami secret show user.nami env.GITHUB_TOKEN  # print one
```

An unchanged secret keeps its sealed text, so `git diff` shows only your edits.

## Pre-commit hook

```sh
nami secret hook
```

This installs a git pre-commit hook that refuses a commit with an unsealed secret. In CI, `nami secret check` runs the same check.

