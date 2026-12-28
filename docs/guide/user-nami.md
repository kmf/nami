# user.nami

## File location and format

`~/.config/nami/user.nami` defines one account's packages, environment and shell. Program settings are files in [home/](#dotfiles) next to it. The format is the same on every distribution and on namiOS.

`~/.config/nami/user.nami`

```hcl
from nixpkgs import {
  ripgrep
  git
}
from aur import google-chrome

user ada {
  packages {
    google-chrome
    ripgrep
    git
  }
  environment {
    EDITOR "nvim"
  }
  aliases {
    ll "ls -la"
  }
}
```

```sh
nami apply
```

Each apply creates a [generation](changes.md) (`change` in nami's output) that you can undo.

A statement is a name followed by a value or a `{ }` block, one per line. Text is written in `"..."` or backticks, and `//` starts a comment. `nami check` reports errors by line. The full syntax is in [The language](language.md).

If `XDG_CONFIG_HOME` is set, the path is `$XDG_CONFIG_HOME/nami/user.nami`. An existing `~/user.nami` is used in place and not moved. `nami config path` prints the path in use.

## Package sources

An import names a package's source and its name there. `{ }` groups several names, and `as` renames a package within the file:

`~/.config/nami/user.nami`

```hcl
from cask import {
  visual-studio-code
  ghostty
}
from nixpkgs import {
  ripgrep
  nodejs
  fish
}
from flathub import org.gimp.GIMP as gimp

user ada {
  packages {
    visual-studio-code
    ghostty
    ripgrep
    nodejs 22  // a version
    fish {
      login-shell true  // its setup
    }
    gimp
  }
}
```

| Source | Import |
|---|---|
| Catalogs | `nixpkgs`, `cask`, `formula`, `appstore`, `flathub`, `aur`, `pypi`, `npm`, `crates`, `go`, `gem`, `dotnet`, `hackage`, `luarocks`, `conda` ([more](conda.md)) |
| A Swift package's repository ([more](language-tools.md#swift-packages)) | `from swift import github.com/nicklockwood/SwiftFormat as swiftformat` |
| A repository's releases ([more](releases.md)) | `from github import sharkdp/bat`, `from gitlab import gitlab-org/cli as glab`, `from forgejo import codeberg.org/mergiraf/mergiraf` |
| nami's own packages, such as `namios` and `printing` | `nami` |
| A local folder | `from ./packages import hello` |
| A GitHub repository | `from github.com/ada/nami-packages import syncthing` |

On the command line, the source is a prefix: `nami install cask:iina` writes the import and lists `iina`. `nami remove iina` removes both.

## Lines for some computers

An `on` block applies to one system, one processor or one computer. The rest of the file applies everywhere:

`~/.config/nami/user.nami`

```hcl
from nixpkgs import ripgrep
from cask import rectangle

user ada {
  packages {
    ripgrep
  }
  on macos {
    packages {
      rectangle
    }
  }
  on host laptop {
    environment {
      SCALE "2"
    }
  }
}
```

An `on` block only adds. Every block is checked on every computer. `nami check --for macos-arm` checks the file as on that system. Conditions, conflicts and the lock file: [Conditions](language.md#conditions).

## Scopes

nami reads three files. The file determines the scope.

| File | Path | Editable by | Contents |
|---|---|---|---|
| `user.nami` | `~/.config/nami/user.nami` | You | Your apps, dotfiles, shell and desktop settings. |
| `system.nami` | `/etc/nami/system.nami` | Administrators | Apps for all users, services, `/etc` files ([more](system-nami.md)). |
| `project.nami` | A project's folder | Anyone with the code | The project's tools, tasks and services ([more](projects.md)). |

| Command | Effect |
|---|---|
| `nami apply`, `nami undo` | Apply your `user.nami`, or undo your last generation, also for administrators. |
| `nami apply --system`, `nami undo --system` | The same for `system.nami`. |
| `nami apply <file>` | Applies only that file. |

## Dotfiles

A `home/` folder next to `user.nami` contains your dotfiles. Each file is linked to the same path in your home: `home/.gitconfig` to `~/.gitconfig`, `home/.config/zed/settings.json` to `~/.config/zed/settings.json`. The files are not listed in `user.nami`.

```sh
nami home adopt ~/.gitconfig ~/.config/fish     # files and folders you have
nami home adopt                                 # what's worth keeping here
```

When a program known to nami writes its settings file, nami moves the file into `home/`. `keep-settings false` disables this. [Dotfiles and program settings](program-settings.md) covers programs that replace the link, secrets, config repos, Stow, and `source` for a file with another name.

## Inline files

Program settings go in `home/`. A short file can also be written inline. A file under a package is removed with the package. Nested settings are serialized to the file's format.

`~/.config/nami/user.nami`

```hcl
from nixpkgs import {
  vim
  alacritty
}

user ada {
  packages {
    vim {
      ~/.vimrc `
        set number
        `
    }
    alacritty {
      ~/.config/alacritty/alacritty.toml {  // settings, written as TOML
        font {
          size 12
        }
      }
    }
  }
  files {
    ~/notes/todo.md `
      - water the plants
      `
  }
}
```

nami serializes settings to JSON, TOML, YAML, INI, gitconfig and `.env`. Any other file, such as a vimrc or a shell script, is written as text. Every path starts with `~/`.

### Program paths

`{program.<command>}` expands to the command's path in your profile, `~/.local/state/nami/profile/bin/<command>`. The path is the same in every generation.

`~/.config/nami/user.nami`

```hcl
from nixpkgs import gopls

user ada {
  packages {
    gopls
  }
  files {
    ~/.config/zed/settings.json {
      lsp {
        gopls {
          binary {
            path "{program.gopls}"
          }
        }
      }
    }
  }
}
```

It expands in text and settings that nami writes. In `system.nami`, it expands to the system profile, `/nix/var/nami/profiles/default/bin/<command>`. Files in `home/` and `source` files are linked or copied byte for byte, without expansion. A plain name (`path "gopls"`) works if the program searches `PATH`.

## Mutable files

An inline file is a read-only link. `mutable true` makes it writable, for a program that saves to its own settings file, such as VS Code.

`~/.config/nami/user.nami`

```hcl
from nixpkgs import vscode

user ada {
  packages {
    vscode {
      ~/.config/Code/User/settings.json {
        mutable true
        content {
          editor.fontSize 14
        }
      }
    }
  }
}
```

Edits from the file and the program are merged by setting. On a conflict, your file wins. `nami home diff` prints the program's changes, and `nami home keep` writes them to your file:

```sh
nami home keep
```

`~/.config/nami/user.nami`

```diff
  from nixpkgs import vscode

  user ada {
    packages {
      vscode {
        ~/.config/Code/User/settings.json {
          mutable true
          content {
-           editor.fontSize 14
+           editor.fontSize 16
+           workbench.colorTheme "Solarized Light"
          }
        }
      }
    }
  }
```

`nami home undo` restores your file's version.

## Environment and aliases

`environment` applies to bash, zsh, fish and the desktop session. `aliases` applies to the three shells.

`~/.config/nami/user.nami`

```hcl
user ada {
  environment {
    EDITOR "nvim"
    PATH "$HOME/.local/bin:$PATH"  // refers to the variable before
  }
  aliases {
    ll "ls -la"
    gs "git status"
  }
}
```

New terminals read them immediately. Apps started from the menu read them after the next login. For a token, use a [secret](secrets.md).

## Shell start-up lines

`shell` contains lines that run at the end of each interactive shell's start-up, such as prompts and plugins.

`~/.config/nami/user.nami`

```hcl
from nixpkgs import {
  starship
  zsh-autosuggestions
}

user ada {
  packages {
    starship
    zsh-autosuggestions
  }
  shell {
    zsh `
      source "$(nami_share zsh-autosuggestions/zsh-autosuggestions.zsh)"
      eval "$(starship init zsh)"
      `
    bash `
      eval "$(starship init bash)"
      `
  }
}
```

`nami_share` resolves a path in a package's `share/`, independent of the package's version. Shell lines from listed package folders run before those in your file. `nami apply` appends one marked line to `~/.bashrc` and `~/.zshrc` and changes nothing else in them:

`~/.zshrc`

```diff
  …
+ [ -r "$HOME/.config/nami/shell.zsh" ] && . "$HOME/.config/nami/shell.zsh"  # added by nami (home.shell)
```

## Login shell

`~/.config/nami/user.nami`

```hcl
from nixpkgs import zsh

user ada {
  packages {
    zsh {  // or fish
      login-shell true
    }
  }
}
```

Terminals open zsh. `chsh` and root are not needed. The account's login shell remains bash, so login still works if zsh is missing.

## Desktop settings

`settings` contains GSettings values, by schema. GNOME and GTK apps store their settings there.

`~/.config/nami/user.nami`

```hcl
from nixpkgs import gnome-text-editor

user ada {
  settings {
    org.gnome.desktop.interface {
      color-scheme "prefer-dark"
      clock-format "24h"
    }
  }
  packages {
    gnome-text-editor {
      org.gnome.TextEditor {  // an app's settings, under the app
        show-line-numbers true
      }
    }
  }
}
```

Every apply sets these values again. To manage a value outside nami, remove it from the file. To find a key, run `dconf watch /` and change the setting in the app. Over SSH, the values are set when your desktop session starts.

KDE, niri and sway store settings in files: use [home/](program-settings.md).

## macOS preferences

On a Mac, `settings` contains macOS preferences, by domain: `com.apple.dock` for the Dock, `NSGlobalDomain` for the ones every app reads.

`~/.config/nami/user.nami`

```hcl
user ada {
  on macos {
    settings {
      NSGlobalDomain {
        KeyRepeat 2
      }
      com.apple.dock {
        autohide true
        autohide-delay 0.0
        orientation "left"
      }
    }
  }
}
```

- **Types**: text, `true` and `false`, integers (`0`) and decimals (`0.0`). Lists and dictionaries are not supported.
- **Changes made elsewhere**: `nami apply` sets the values again. `nami apply --plan` lists the keys that differ.
- **Removed keys**: the next apply restores the value from before nami set it. If another program changed the value since, nami leaves it. The earlier values are in `~/.local/state/nami/defaults.json`.
- **Managed keys**: a key enforced by an administrator is skipped.
- **When it takes effect**: some apps read their preferences only as they start. `killall Dock` restarts the Dock.

To find a key, run `defaults read com.apple.dock` before and after changing the setting in the app.

The domain of an app is its bundle identifier. An app with a settings file has it in [home/](program-settings.md) instead.

In `system.nami`, and in a package, `settings` is left out on a Mac. GSettings schemas such as `org.gnome.*` are left out as well.

## User services

A service in `user.nami` runs as your account, in your session (`systemctl --user`).

`~/.config/nami/user.nami`

```hcl
from nixpkgs import syncthing

user ada {
  packages {
    syncthing
  }
  services {
    syncthing.service  // the package's own unit
  }
}
```

It starts on apply and at each login. To run it while you are logged out, run `loginctl enable-linger` once. Custom services, schedules and the differences on macOS are in [system.nami](system-nami.md#services).

## Edit from the command line

These commands preserve comments and layout.

```sh
nami install ripgrep              # add it and apply
nami config add packages tree     # add it, apply nothing
nami config set environment.EDITOR nvim   # change one value, apply nothing
```

```text
✓ environment.EDITOR is nvim in user.nami · nami apply to use it
```

| Command | Effect |
|---|---|
| `nami config remove packages tree`, `nami config unset environment.EDITOR` | Remove an entry or a value. |
| `nami config get packages` | Prints a value. |
| `nami config set 'files["~/.gitconfig"].user.name' Ada` | Sets a value under a key that contains dots, in brackets. |

With `--system`, the commands edit `system.nami`. The first `nami install` creates `user.nami`, listing the apps you already had.

## Validation

`nami check` validates a file without changing anything. `nami apply` runs it first.

```sh
nami check ~/.config/nami/user.nami
```

```text
/home/ada/.config/nami/user.nami:3: error: fiefox isn't in the catalog (did you mean `firefox`?)
```

The exit code is `4` if there is an error. See also [Editor support](editor.md).

## Merged output

A file can list other files, called sets. `nami show --flat` prints the merged file with the origin of each value.

```sh
nami show --flat ~/.config/nami/user.nami
```

```hcl
user ada {
  packages {
    htop  // work.nami
    ripgrep  // user.nami
  }
}
```

Merge rules are in [Config repos and sets](config-repos.md).
