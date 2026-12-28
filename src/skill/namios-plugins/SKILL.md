---
name: namios-plugins
description: Write a plugin for namiOS, an item in the bar with a panel, a widget on the desktop or a page in Settings. Use it when someone wants their own information or controls in namiOS's bar, on its desktop or in Settings.
---

# Plugins for namiOS

A plugin is a folder with a `plugin.nami`, in nami's language, inside a package that installs it. It says which data there is and what is shown of it. namiOS fetches the data, keeps it up to date and draws the view. There is no colour, font, size or layout to set. Loading and errors are drawn by namiOS too.

## The loop

1. `nami plugin new "Next departures"` makes a package, in `packages/` of the git repository you are in if it has that folder, else here. Add `--widget` for the desktop in place of the bar.

   ```
   next-departures/package.nami          installs the plugin; write its sentence on the first line
   next-departures/plugin/plugin.nami    the plugin
   next-departures/plugin/functions/     your own functions, if any
   next-departures/plugin/test/          recorded data
   ```

2. Write `plugin.nami`, and `test/fetch.json` or `test/run.json` if it gets data.
3. `nami plugin check next-departures` reads it, runs it everywhere it shows and uses every control once. An error has the line and what to write there. Fix until it passes.
4. `nami plugin preview next-departures --screenshot out.png` draws the widget if it has one, else the bar with its panel, else the page in Settings. `--place bar`, `widget` or `settings` picks one. Look at each place it has. `--both` makes `out-light.png` and `out-dark.png`. `--event "Title=value"` uses a control first (again for another; for a button or row, `--event "Title"`; for one in a `for`, `--event "Item > Title"`). It also prints the view and the state as text. `--json` prints its places and access in place of the view.
5. Look at the picture. Is the first thing the most useful one? Is something said twice? Fix, and go back to 3.

`check` asks no host, and runs the plugin's own programs only against stand-ins. `preview` runs none of them. Both use the recorded answers (see Test data).

## An example

```
from std import {
	fetch
	list
	time
}

plugin "Next departures" {
	about "Departures from one stop."
	places {
		bar
		settings
	}
	every "60s"
	data {
		stop "9001"
		reply fetch.json "https://api.example.com/v1/departures?stop={stop}" {
			departures list {
				line text
				destination text
				at time
				platform text optional
			}
		}
		now time.now
		ahead list.from reply.departures at now
		soon list.first ahead 8
		next list.item soon 1
		wait time.until next.at
	}
	view {
		section {
			for d in soon {
				data {
					left time.until d.at
				}
				row "{d.line} {d.destination}" left {
					detail d.platform
				}
				empty "No departures in the next hour."
			}
		}
		section {
			choice "Stop" stop {
				options {
					"9001" "Central"
					"9002" "Harbour"
				}
			}
		}
	}
	bar {
		icon "clock"
		text "{next.line} {wait}"
	}
}
```

- One thing to a line: a name, then its values, then maybe a block `{ }`. Quotes around text, none around names and numbers. Indent with tabs. `//` starts a comment.
- `places`: `bar` is an item in the bar, whose panel shows the view. `widget` is a widget on the desktop. `settings` is a page in Settings with the view. One or more of them. A plugin with only a widget needs no `view`.
- `every`: how often the data is read again, from `"30s"` to a day. `"60s"` if not said. Nothing runs between two readings while the view is closed. A widget covered by windows isn't read.

## data

Each line has a name and one of these:

- **A plain value**: `stop "9001"`, `minutes 25`, `loud true`, or `ends none` for "nothing yet". A control or a `set` can change it. It is remembered.
- **One function's answer**: `soon list.first ahead 8`. The function is followed by its arguments, with no parentheses or commas. It is worked out again when something it uses changes. It can't be `set`.
- **A text of others**: `label "{stop}, {count}"`.

A call can't be inside another call, and there are no operators. Give each step a line and a name:

```
used math.multiply hours rate
total math.round used 2
```

The order of lines doesn't matter. A name has small letters, digits and `-`. `next.at` is a field of a block. In a text, only a name goes in `{ }`: `"{next.line}"`. `{{` is a brace.

A missing value (an optional field, `none`, an item that isn't there) makes what is worked out from it missing. A row, text or detail of a missing value isn't shown.

**A field as an argument**: some functions take a field's name, such as `at` in `list.sort departures at`. That is always the field of the list's items. No line in `data` can have the same name.

**Shapes**: `fetch.json` has a block with the answer's shape. Name only the fields you use: `text`, `number`, `yes-no`, `time`, `duration` (seconds), `bytes`, `{ ... }` for a block, `list` or `map` before one of them, and `optional` after one that can be missing (for a block: `user optional { ... }`). Names are as in the answer, capitals too. For an answer that is a list itself: `fetch.json "https://..." list { ... }`. A `time` is read from ISO dates and Unix seconds. A map is asked with `list.get rates "EUR"`.

**The item with the smallest value**, all of it: `list.sort` by the field, then `list.item sorted 1`. An item without the field is left out by the functions that take one. `list.fill` gives it another field's value first.

**Shown by itself**: a time as `14:05`, a duration as `8 min`, bytes as `1.2 GB`. Keep a time a `time` and don't make text of it.

**Durations** are written `"25m"`, with s, m, h, d or w. For a number that a slider sets, `time.minutes minutes` makes one.

## Functions

Import the module, then call `module.function`. Import only what you use: check stops at an unused one.

```
fetch.json "https://host/path?q={name}" { shape }: what the address answers, as JSON
fetch.text "https://host/path": what the address answers, as text
list.count list: how many items
list.fill list field other: the list, with other's value where field is missing
list.first list 8: the first 8 items
list.from list field value: the items whose field is the value or more, or later
list.get map key: the map's value for that key
list.item list 1: the first item
list.last list 8: the last 8 items
list.max list field: the largest
list.min list field: the smallest
list.rows block: a block of lists of the same length, as a list of items with those fields
list.sort list field: the smallest or earliest first
list.sort-down list field: the largest or latest first
list.sum list field: all of them added
list.until list field value: the items whose field is less than the value, or earlier
list.where list field value: the items whose field is the value
list.without list field value: the items whose field isn't the value
logic.and a b: whether both are true
logic.choose yes-no a b: a when it's true, else b
logic.equal a b: whether they're the same
logic.greater a b: whether a is more than b, or later
logic.less a b: whether a is less than b, or earlier
logic.not a: the opposite
logic.or a b: whether one of them is true
math.add a b
math.divide a b: missing when b is 0
math.multiply a b
math.round a 2: with at most 2 decimals
math.subtract a b: a without b
notify.send "Title" "Text": a notification
text.contains text part: whether the part is in it, in any case
text.number text: the number it's written as, or missing
text.split text ",": the parts as a list
time.after "25m": the time 25 minutes from now. For a number of minutes in data, time.minutes makes it a duration first
time.day time: Mon
time.minutes 25: a number of minutes as a duration
time.count-minutes duration: how many minutes it is, as a number
time.now: the time now
time.since time: how long ago
time.today: midnight, as today began
time.until time: how long until then
```

An address starts with `https://` and a host, written out. Values in `{ }` after that are encoded, `/` too: for `ada/engine` as two parts of a path, use two values. It isn't asked while one of them is missing or `""`. The person is asked to allow each host. There are no headers or keys.

If what you need isn't here, write a function of your own (see Your own functions).

## view

| Component | |
|---|---|
| `section "Title" { ... }` | Components in it. The title is optional. `note "..."`: one quiet line under it. Not in another section. |
| `row "Title" value { ... }` | The value is optional. `detail`, `icon`, `click { }` |
| `switch "Title" name { ... }` | A yes-no. `detail`, `change { }` |
| `choice "Title" name { ... }` | `options { }`: `"value" "Label"` to a line, or the value alone. Or `options name`, a list of texts. `detail`, `change { }` |
| `button "Label" { ... }` | `click { }` is needed. `title` and `detail` stand beside it. `main true` for the one thing the view is for. |
| `text "Words"` | Quiet words. With `{ headline true }`, one large value. |
| `text-field "Title" name { ... }` | `placeholder`, `detail`, `change { }`. A field for a number gives a number. It is used when the typing pauses, or on Enter. |
| `slider "Title" name { ... }` | `min`, `max`, `step`, `unit`, `detail`, `change { }` |
| `progress "Title" value { ... }` | `max` (100), `detail` at its right |
| `chart "Title" list { ... }` | `x` and `y`: fields of its items. `kind line` or `bars`. `unit` |

A control with a plain value of `data` changes it by itself. `change` is for when more happens. With any other value, such as `d.muted` of a list's item, it is needed:

```
switch "Muted" d.muted {
	change {
		audio.set-muted d.id value
	}
}
```

In `change`, `value` is the new value.

```
if ends { ... }
else { ... }
```

`else` is on its own line. `if` takes one name. No is: false, missing, `""` and an empty list. For a comparison, make a line in `data`: `late logic.greater wait 10`.

`for d in soon { ... }` shows its components for each item. It can have a `data { }` of its own for what is worked out from the item. `empty "..."` in it is shown when the list has nothing.

What a click does, in `click`, `change` and `at`, is steps from top to bottom:

- `set name value`, or with one call: `set ends time.after "25m"`. Every step reads the values from before the click.
- A call that does something: `notify.send "Title" "Text"`, or your own function.
- `if name { ... }`

## bar

`icon` and `text`, under 12 characters. `countdown ends` in place of `text` shows what is left until a time, second by second. `if` and `else` work here, around `icon` too: with nothing to show, the item is hidden. What happens at the time is beside `view`:

```
at ends {
	notify.send "Focus" "The break is over."
	set ends none
}
```

Icons: at-sign, battery, bell, bluetooth, calculator, calendar, camera, car, check, clipboard, clock, cloud, cloud-sun, code, compass, computer, contrast, cpu, disk, download, eye, file, flag, folder, gamepad, headphones, heart, history, home, image, info, keyboard, leaf, lightbulb, location, lock, memory, mic, moon, mouse, music, nearby, network, package, pause, people, phone, play, plug, power, printer, privacy, rain, search, server, settings, smile, snow, speaker, star, sticky-note, stop, storm, sun, sync, terminal, text, trash, trophy, unlock, updates, video, volume, wifi, window, zap.

## widget

```
widget {
	size medium
	text "Electricity in {zone}"
	text "{current.price} €/MWh" {
		headline true
	}
	chart "" prices {
		x unix_seconds
		y price
		kind line
	}
}
```

- `size`: `small` is a square, `medium` is twice as wide, `large` is twice as wide and twice as high. `medium` if not said. A plugin has one.
- It has the components of `view`, without `text-field`, `choice` and `slider`: a widget takes no keyboard and nothing is dragged in it. Put those in `view`, with `places settings`.
- Nothing scrolls. `check` says what doesn't fit, with the recorded data. Take the first ones with `list.first`: 5 rows with a `detail` fit in `large` under a headline.
- A small one has room for a line, a headline and a line or a button. Make the headline short: a number and its unit.
- A press beside the controls opens the panel if the plugin has `bar`, else its page in Settings.

## share

Text, a link or an image from another app, through the Share sheet (`Super+S`, or Share… in Files):

```nami
share {
	text word
	link word
}
```

- `text`, `link` and `image`, one or more. Each names a plain text line in `data`, such as `word ""`.
- The plugin is among the apps in the Share sheet when its `share` block takes what is shared. Chosen, its panel opens with the text in that line, in place of what the line had. The plugin needs a `view`, whatever `places` has.
- `text`: the text, up to 64 KB. `link`: a web address alone; without `link` it goes to `text`. `image`: the path of the image's file, for a function of a package that takes a `file`.

## Your own functions

For the computer's own commands, files, or logic that std doesn't have. A folder `functions/<name>` with a `package.nami` and a program:

```
package networks {
	functions {
		wifi {
			run "./wifi"
			returns list {
				id text
				metered yes-no
			}
			access {
				commands {
					nmcli
				}
			}
		}
		set-metered {
			run "./set-metered"
			takes {
				id text
				on yes-no
			}
			access {
				commands {
					nmcli
				}
			}
		}
	}
}
```

In `plugin.nami`: `from ./functions import networks`, then `saved networks.wifi` in `data`, and `networks.set-metered n.id value` in a `change`.

- The program is executable (`chmod +x`), usually `#!/bin/sh`. Each value is an argument of its own, in the order of `takes`. A yes-no is `true` or `false`, a time is Unix seconds, a duration is seconds.
- It prints JSON, or a line for each item with a tab between the fields, in the order of `returns`. Nothing between two tabs is a missing `optional` one. If it fails, namiOS shows the last line of what it wrote to stderr. It runs as the person.
- `run [ "./log" "add" ]` gives the program first words of its own.
- It has these commands: sh, awk, basename, cat, cut, date, dirname, du, env, expr, find, grep, head, ls, mkdir, mv, paste, rm, sed, seq, sleep, sort, stat, tail, tee, touch, tr, uniq, wc, xargs. Others are named in `access { commands { } }`, and the person is asked to allow them. There is no Python unless it is named.
- It has no network. Fetch in the plugin and give the function the value.
- `$HOME` is a folder of the plugin's own that is kept. For a folder or file of the person's, `access { files { folder } }` names the input that holds its path. It can read it, not change it.
- After a click calls a function, the `data` lines of that package are read again.

## Test data

In the plugin's folder `test`:

- `fetch.json`: `{"https://api.example.com/v1/departures": {"departures": []}}`. The key is the start of the address, with what is in `{ }` encoded. The longest that fits is used. Record a real answer, cut to the fields you use.
- `bin/nmcli`: a script in place of a command. Your own programs run for real then, with `$HOME` empty at first, so this is how you test them. A program that needs no named command runs without any of this.
- `run.json`: instead of a run, what a function gives: `{"networks.wifi": [{"id": "a", "metered": true}]}`. JSON, or the text it would print. A key can have arguments: `"networks.wifi home"`. A failure is `{"code": 1, "err": "what it says"}`. One that prints nothing needs `""`.
- `now`: the time it is, in UTC, such as `2026-12-27T14:00:00`. Set it to when you recorded the answers. It is a fixed day without it, so that a picture is the same each time.

## Wording

- Short, precise and technical. Sentence case: "Next departures", not "Next Departures".
- A title is a noun: "Provider". A button is a verb: "Test", "Stop".
- Numbers with units: "8 min", "24 °C", "1.2 GB".
- No exclamation marks, emoji, "please" or praise.
- The plugin's name is above the view already. Don't repeat it as a section's title, and don't explain what the view shows.

## Publishing

`nami plugin check` on the package's folder also says what a published plugin can't have:

- a host at `example.com`, or a host or function with no recorded answer (`fetch.json`, `run.json`: the store's picture is made from them, and no program of the plugin's is run for it)
- a link, a file over 1 MB, or more than 5 MB in all
- a `package.nami` that doesn't install the plugin under the package's name

Use hosts that need no key and allow this use of their data. Name the source and its licence in a `note` if the licence asks for it. No real names in the recorded data. `nami package publish` then takes the package as it is.
