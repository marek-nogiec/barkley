# Barkley

[Website](https://nogiec.org/barkley/) ·
[Downloads](https://github.com/marek-nogiec/barkley/releases/latest) ·
[Source code](https://github.com/marek-nogiec/barkley)

[![Buy Me a Coffee](https://img.shields.io/badge/Buy_Me_a_Coffee-marocreates-FFDD00?logo=buymeacoffee&logoColor=000000)](https://www.buymeacoffee.com/marocreates)

A tiny Alfred-style launcher for macOS 26+ with a Liquid Glass UI, written in Rust (AppKit via
`objc2`). It sits in the menu bar. Double-tap ⌘ (or press ⌥Space), type, hit Enter.

Everything it can do comes from plugins: small programs that turn what you type into a list of rows.
Plugins can be shell scripts or Rust binaries. The bundled ones (web search, bookmarks, units,
audio devices, kill, empty trash, reboot, restart, Barkley's own settings) are ordinary plugins, built the same way
you'd build your own.

## Install

Download the latest `Barkley-*-arm64.zip` from [Releases](https://github.com/marek-nogiec/barkley/releases/latest) (Apple Silicon, macOS 26+),
unzip it and move `Barkley.app` to `/Applications`. Releases are not notarized, so the first launch
needs one of these:

```sh
xattr -dr com.apple.quarantine /Applications/Barkley.app
```

or right-click → **Open** the first time.

Double-tap ⌘ needs Accessibility permission, and Barkley asks for it on first launch. ⌥Space works
without any permission.

To start Barkley when you log in, tick menu-bar icon → **Launch at Login** (or `config` → **Launch at Login**). It then shows up in
System Settings → General → Login Items.

## Using it

| Key | Does |
|---|---|
| double-tap ⌘ / ⌥Space | toggle the panel |
| ↑ ↓ or hover | move the selection |
| Enter / click | run the selected row |
| ⌘1 … ⌘9 | run that row (hold ⌘ to see the numbers) |
| Esc / click outside | hide |
| keyword + Space or Tab (`c `) | pin the input to that plugin: its name shows as a pill and you type without the prefix |
| ↓ on an empty input | the installed plugins with their icons; moving to one puts its keyword in the input, and Enter, → or Space pins it (↑ from the first leaves the list) |
| a plugin's own trigger + Space or Tab (`h ` in some plugin) | enter that part of it ([modes](#modes)): another pill, and you type without the prefix |
| ⌫ on an empty input | step back: remove a quote, take back a queued message, then one pill at a time |
| ← on an empty input | one pill back: from a chat to where you opened it, out of a mode, then to plain search |
| Drop files on the panel in a chat | attached to your next message, shown as chips under the text (✕ on hover removes one) |
| ⌘V in a chat with a copied file or image | attached the same way (copied text still pastes as text) |
| → at the end of the input, on a row that opens a chat | opens it, like Enter |
| ⇧⇥ in a Herdr chat | cycles Claude's mode (shown under the input) |
| 1–9 in a chat showing choices (e.g. Claude's permission menu) | picks that answer at once |
| Tab or → in a chat's empty input | takes the suggested message (Claude Code's proposed prompt, shown dimmed) |
| ⌃C | clear the input |
| Shift-Enter / ⌥-Enter | new line in the input (it grows to about 6 lines) |
| ↑ / ↓ in a chat | select a paragraph or code block; Esc deselects |
| ⌘C / ⌘R on a selected block | copy it / quote it in your next reply |
| ↑ or ⌫ in an empty chat input | take back a message queued while the reply is being written, to edit it |

Bundled plugins:

| Type | Plugin | Does |
|---|---|---|
| `g rust lang` | Web search | Opens a Google search. Any query nothing else matched also gets a "Search Google for …" row. |
| `b kl`, `b panel` | Bookmarks | Opens the URL you saved under that alias. `b` alone lists them all, plus **Edit bookmarks**. See [Bookmarks](#bookmarks). |
| `10 km to mi`, `100 f in c`, `2 gb to mb` | Units | Converts length, mass, volume, temperature and data. Enter copies the number. |
| `audio`, `audio out`, `audio in airpods` | Audio | Lists input/output devices and switches the default. Also lists paired Bluetooth headphones that aren't connected; Enter connects them. Needs Bluetooth permission (asked on first use). |
| `kill slack` | Kill | Lists matching processes; Enter quits the selected one (SIGTERM). |
| `c why is the sky blue`, `c` | Claude | Asks Claude in a chat inside the panel. The chat grows upward above the input; Enter sends a follow-up. Conversations keep running when the panel hides. `c` alone lists them with a status dot (writing, failed, unread reply), and typing filters them by their text; Enter reopens one. Needs [Claude Code](https://claude.com/claude-code) installed and signed in. See [Claude](#claude). |
| `h`, `h barkley` | Herdr | The Claude Code terminals of the Herdr app, grouped by space, with their status. Enter opens one as a chat: its transcript above the input, what you type goes to that Claude, and its permission prompts show as rows to answer. See [Herdr](#herdr). |
| `empty trash`, `trash` | Empty Trash | Shows how many items are in the Trash; Enter empties it. Asks Finder, so macOS asks for Automation permission once. |
| `reboot` | Reboot | Restarts the Mac. Apps quit normally first, so unsaved work can stop it. Goes through System Events, so macOS asks for Automation permission once. |
| `restart bt`, `restart audio`, `restart wifi`, `restart network` | Restart | Turns Bluetooth or Wi-Fi off and on, restarts Core Audio, or cycles every connected network link (Wi-Fi and wired) and flushes DNS. Audio and network ask for your password. `restart` alone lists all four. |
| `config`, `config hotkey` | Config | Barkley's settings, each with its value. Enter or → on one shows its choices; a pick applies at once. See [Config](#config). |

## Config

Type `config ` for the settings: default plugin, hotkey (press the new shortcut), double-tap ⌘,
launch at login, how chats look, and each plugin's on/off, keyword and `restore`. Typing filters the
choices, and where any value works (a weight, an opacity, a colour, a keyword, a folder) you can type
it. ← or ⌫ on an empty input goes back. Changes apply at once and are saved in the file below, with
your comments kept. A plugin's `env` can only be changed in the file.

`~/Library/Application Support/Barkley/config.toml` is created on first run. Open it from the
menu-bar icon → **Open Config File**; after editing it, **Reload Config & Plugins** applies the changes.
Set `BARKLEY_CONFIG` to use another file.

```toml
default_plugin = ""        # keyword the panel opens in, e.g. "h"; ⌫ or ← on an empty input leaves it

[hotkey]
double_cmd = true          # needs Accessibility
chord = "alt+space"        # "" disables; e.g. "cmd+shift+space"

[chat]                     # how chats look; every line is optional, these are the defaults
font = "New York"          # reply font family, e.g. "Charter", "Avenir Next"
weight = 400               # 100 (thin) to 900 (black); fonts without it use the closest
bold_weight = 700          # **bold** text
text_opacity = 0.54        # 0–1; the glass brightens text, so 0.54 reads as 85% of full
glass_opacity = 0.9        # 0 (clear) to 1 (solid)
glass_color = ""           # "#rrggbb" tint; "" = charcoal in dark mode, light in light mode

[plugins]
dir = "~/Library/Application Support/Barkley/plugins"

# Per-plugin overrides, keyed by plugin folder name (bundled or yours)
[plugin.web-search]
keyword = "s"              # "" removes the keyword
env = { BARKLEY_SEARCH_URL = "https://duckduckgo.com/?q={query}", BARKLEY_SEARCH_NAME = "DuckDuckGo" }

[plugin.audio]
enabled = false

[plugin.claude]
restore = false            # start over when the panel reopens instead of returning to the open chat
```

Reopening the panel starts over: in `default_plugin`, or in plain search without one. In a plugin with
`restore = true` it returns to where you were instead: the same page or chat, search and unsent text.
Claude and Herdr have it on; set it for any plugin here.

A folder in your plugins dir with the same name as a bundled plugin replaces the bundled one.

### Bookmarks

`~/Library/Application Support/Barkley/bookmarks.toml` is created on first `b`. Open it with
`b` → **Edit bookmarks**. Edits apply on the next query, no reload needed.

```toml
kl = "https://kleszcz.com.pl/"
panel = { url = "https://kleszcz.com.pl/panel/app", title = "Kleszcz panel" }
```

An exact alias ranks first, then aliases starting with what you typed, then titles and URLs
containing it. To keep the file elsewhere (e.g. dotfiles), set
`[plugin.bookmarks.env] BARKLEY_BOOKMARKS_FILE = "~/dotfiles/bookmarks.toml"`. Change the
keyword with `[plugin.bookmarks] keyword = "…"`.

### Claude

`c <question>` starts a conversation on Sonnet at medium effort through your local Claude Code
CLI (`claude`), so it uses your own Claude sign-in and needs no API key. Each conversation is one
`claude` process that can search and read the web (no other tools), with nothing saved to
`claude --resume`. They end when Barkley quits.

`c` alone also lists the Claude desktop app's Code sessions (not archived ones), grouped by project
like `h`: projects by their latest session, two sessions each (more when you type), every word you
type matching the title or project. The dot says working (here or in the app), failed, or a reply
you haven't seen. Enter opens one read-only, from its transcript. Sending a message continues it:
Barkley runs `claude --resume` in the session's folder with its model, effort and permission mode,
and the turn goes into the same transcript, so the app shows it once it reloads that session.
Barkley won't send while the app is working on that session. A project's name is a row too: Enter
on it starts a new Claude Code session in that folder with your first message.

In a conversation, Enter sends, ⌫ on an empty field goes back to the list, Esc hides. Change the
model or effort of quick questions in config.toml:

```toml
[plugin.claude.env]
BARKLEY_CLAUDE_MODEL = "opus"     # default "sonnet"
BARKLEY_CLAUDE_EFFORT = "low"     # default "medium"
BARKLEY_CLAUDE_FAST = "1"         # fast mode; only some models (Opus) support it
BARKLEY_CLAUDE_TOOLS = "WebSearch,WebFetch,Read"  # tools it may use without asking
```

### Herdr

`h` lists the Claude Code terminals of the Herdr app, grouped by space (project) in the app's
order, with a status dot (working, waiting on you, done). Typing filters them by title and
space. A space's name is a row too: Enter on it starts a fresh Claude in a new tab of that space
(in its folder, without switching Herdr's window to it) and opens it here. Enter on a chat opens it: the conversation shows as a chat, refreshed while Claude works, and Enter
sends what you type with `hc send`. What you send while Claude works goes straight to Claude
Code, which queues it until the turn ends, so the queue doesn't depend on Barkley. ↑ or ⌫ in the
empty input takes queued messages back to edit: Barkley presses ↑ in Claude's terminal, reads
the text from its input box, and backspaces the box empty (never Esc or ⌃C, which would stop
Claude). When Claude shows a menu (a permission request, "trust this folder?"), the chat shows
the question and its answers as rows: pick one, or press its number. Barkley moves Claude's
cursor there with `hc keys` and presses Enter. Until it's answered, nothing else is sent.

The transcript comes from Claude Code's session file, found through the terminal's process and
Claude's own `~/.claude/sessions/<pid>.json`. Older Claude Code versions don't write that, so
their chat shows the terminal instead. Barkley finds `hc` and `herdr-app` in `~/.local/bin`; set
`BARKLEY_HERDR_BIN_DIR` under `[plugin.mini-herdr.env]` if they live elsewhere.

## Plugins

### What can be a plugin

A plugin gets the typed text and answers with up to a few rows. Each row has a title, subtitle,
icon, and one action: **open a URL**, **copy text**, or **run a command**. Anything that fits that
shape works:

- **Lookups:** convert, calculate, look up a word or a timezone, generate a UUID or password.
- **Search:** your repos (`gh repo list`), projects on disk, bookmarks, Homebrew formulae, docs.
- **Control:** quit a process, switch audio output, toggle dark mode, connect a VPN, run a script.
- **Launch:** open a project in your editor, open a URL with the query filled in.

Beyond rows, a plugin can return a [view](#views): text, bubbles, spinners and lists above or below
the input, refreshed while work is in progress. Not a fit (yet): images and previews, or work that
keeps running in the background with nothing typed. A command started by `run` can do
anything once it's launched, though. If it fails, Barkley reopens with its last stderr line.

### Add one in two minutes

A plugin is a folder in `~/Library/Application Support/Barkley/plugins/` (menu bar → **Open
Plugins Folder**) with a `manifest.toml` and an executable. Here's the whole bundled
[`kill`](plugins/kill) plugin, which quits processes by name:

`kill/manifest.toml`:

```toml
name = "Kill"
keyword = "kill"
run = "./run.sh"
```

`kill/run.sh` (then `chmod +x run.sh`):

```sh
#!/bin/sh
# `kill <name>`: list matching processes; Enter quits the selected one (SIGTERM).
ps -axco pid=,comm= | LC_ALL=C awk '
  function json(s) { gsub(/\\/, "\\\\", s); gsub(/"/, "\\\"", s); return s }
  BEGIN { q = tolower(ENVIRON["BARKLEY_QUERY"]); printf "{\"items\":[" }
  { pid = $1; name = $0; sub(/^ *[0-9]+ /, "", name) }
  q != "" && index(tolower(name), q) {
    printf "%s{\"title\":\"%s\",\"subtitle\":\"PID %s\",\"verb\":\"Quit\",", sep, json(name), pid
    printf "\"icon\":{\"symbol\":\"xmark.octagon\"},\"action\":{\"type\":\"run\",\"cmd\":\"/bin/kill\",\"args\":[\"%s\"]}}", pid
    sep = ","
  }
  END {
    if (q == "") printf "{\"title\":\"Quit a process\",\"subtitle\":\"Type part of its name\",\"icon\":{\"symbol\":\"xmark.octagon\"}}"
    print "]}"
  }'
```

Save it under another folder name and keyword to make your own, then menu bar → **Reload Config &
Plugins**. Test it outside Barkley with `BARKLEY_QUERY=finder ./run.sh`. There's also a simpler starter in
[`plugins/example-echo`](plugins/example-echo).

### How a plugin is called

Barkley runs the executable with the query (keyword stripped) as `argv[1]` and as `$BARKLEY_QUERY`,
from inside the plugin folder, and reads JSON from stdout:

```json
{"items": [
  {"title": "Copy me",   "subtitle": "…", "action": {"type": "copy", "text": "hello"}},
  {"title": "Open site", "action": {"type": "open_url", "url": "https://example.com"}},
  {"title": "Run it",    "action": {"type": "run", "cmd": "/usr/bin/say", "args": ["hi"]}},
  {"title": "Info only", "score": 5, "icon": {"symbol": "info.circle"}, "tag": "Current"},
  {"title": "Custom art", "icon": {"path": "icon.png"}}
]}
```

| Field | |
|---|---|
| `title` | Required. |
| `subtitle` | Smaller text under the title. With line breaks (`\n`) each line gets its own, and the row grows to fit. |
| `action` | `open_url` (`url`), `copy` (`text`) or `run` (`cmd`, `args`). Without it the row is info only. |
| `icon` | `{"symbol": "<SF Symbol name>"}` or `{"path": "<image relative to the plugin folder>"}`. |
| `score` | Higher ranks first. Without it, rows keep the order you printed them in. |
| `verb` | Label next to ↩ on the selected row (default: Open / Copy / Run). |
| `tag` | Short label at the right edge, e.g. "Current". |
| `group` | Rows with the same group sit together under a header with its name, e.g. a project. Groups keep the order they first appear in. |
| `header` | `true`: this row is its `group`'s header. It looks like the group name, but you can select it and press Enter, e.g. to start something new in that project. It stays first in its group. |
| `markdown` | `true`: the subtitle has inline markup (`**bold**`, `*italic*`, `` `code` ``). |
| `depth` | Nesting in a tree of rows (default 0): a row belongs to the closest row above with a smaller depth, and is drawn indented with connecting lines. |
| `status` | A coloured dot in the icon column (on the icon's corner if there is one): `idle` grey, `running` green and pulsing, `waiting` orange (needs you), `done` blue, `error` red. |

A non-zero exit, invalid JSON or a timeout shows a red error row, and the process group gets killed
at `timeout_ms`.

### `manifest.toml`

```toml
name = "Echo"
keyword = "echo"     # optional, unique (a clash leaves out the later plugin, or keeps a fallback without its keyword); without it the plugin sees every keyword-less query
run = "./run.sh"     # relative to the plugin folder, exec'd directly (needs chmod +x)
icon = "hand.wave"   # optional; for the plugin list (↓): an SF Symbol name, or an image file in the folder
description = "Says hello"  # optional; one line under its name in the plugin list
timeout_ms = 1500    # optional, default 1500
fallback = false     # optional; true = also answers queries nothing else matched
persistent = false   # optional; see "Persistent mode"
restore = false      # optional; true = reopening the panel returns to where you were in this plugin
max_results = 9      # optional; the most rows a search by its keyword shows, default 9 (a long list scrolls)
[[modes]]            # optional, see "Modes"
keyword = "l"
name = "Loud"
[env]                # optional; config.toml's [plugin.<folder>.env] overrides it
GREETING = "hi"
```

Each keyword belongs to one plugin: a second plugin claiming it isn't loaded, and the menu shows
why. Plugins without a keyword run on every query, so keep them fast and return no rows when the text
isn't for them (units does this). A plugin typed by its keyword alone (`audio`) gets an empty query.

### Rust plugins

Use Rust when there's real logic or a system API. The
[`barkley-plugin`](crates/barkley-plugin) crate has the protocol types and a `run()` that handles
both one-shot and persistent mode:

```toml
# Cargo.toml
[dependencies]
barkley-plugin = { git = "https://github.com/marek-nogiec/barkley" }
```

```rust
use barkley_plugin::Item;

fn main() {
    barkley_plugin::run(|query| {
        if query.is_empty() {
            return vec![Item::new("Type some text to convert")];
        }
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        [
            ("UPPER", query.to_uppercase()),
            ("lower", query.to_lowercase()),
            ("snake_case", words.join("_")),
            ("kebab-case", words.join("-")),
        ]
        .into_iter()
        .map(|(style, text)| Item::new(&text).subtitle(style).symbol("textformat").copy(&text))
        .collect()
    });
}
```

`cargo build --release`, copy the binary into a plugin folder next to a manifest with
`run = "./your-binary"`, and reload.

**Shell or Rust?** Shell is fine for building a string or wrapping a CLI (web search starts in
~4 ms). Rust starts in ~2 ms and is the better choice for parsing, ranking or calling macOS APIs.

### Persistent mode

With `persistent = true`, Barkley starts the plugin once with `BARKLEY_PERSISTENT=1` and keeps it
running. Each query arrives as a line on stdin, `{"id": 7, "query": "…"}`, and the plugin answers
with one line, `{"id": 7, "items": […]}`. Use it when startup is expensive. The audio plugin does,
because CoreAudio's handshake costs ~80 ms per process. A timeout or crash kills the process, and it
restarts on the next query. `barkley_plugin::run` does all of this for you.

### Views

`items` is shorthand for a list of rows under the input. A plugin can return a `view` instead, with
element trees for the regions `above` and `below` the input. Barkley sizes and animates the panel
around them: `above` grows it upward and keeps the newest content in sight, `below` grows it down.
A `list` that is the whole `below` region is the selectable result list.

```json
{"view": {
  "above": {"type": "column", "children": [
    {"type": "bubble", "align": "trailing", "child": {"type": "text", "text": "Why is the sky blue?"}},
    {"type": "text", "text": "Because of **Rayleigh** scattering.", "markdown": true},
    {"type": "spinner", "label": "Thinking…"}
  ]},
  "placeholder": "Reply…", "busy": true, "refresh_ms": 120
}}
```

| Element | |
|---|---|
| `list` | `items`: rows, as above. |
| `column` | `children`, stacked top to bottom, `gap` points apart (default 12). |
| `row` | `children` side by side, `gap` points apart (default 12), centred on each other. Each gets the width that's left, so put text or a column last. |
| `text` | `text`; `style` `body` / `secondary` / `error` / `reading` (the serif New York, larger, roomy lines; chat messages use it); `align` `leading` / `trailing`; `markdown: true` renders `**bold**`, `*italic*` and `` `code` ``. |
| `code` | `text` in a monospaced, tinted box (e.g. a snippet). |
| `bubble` | A tinted rounded box around `child`, at most ¾ wide; `align` as for text. |
| `quote` | `child` with an accent bar on its left. |
| `message` | One chat message, drawn the same in every plugin: `from` `user` (a bubble on the right; leading `> ` lines show as a quote) or `assistant` (selectable paragraphs and fenced code blocks); `text`. |
| `tool` | One tool call in a chat, drawn the same in every plugin: `name`, `detail` (e.g. the command or query), `result` (its first line shows under it), `error`, `running` (a spinner instead). |
| `image` | A picture from a file: `path` (absolute, or relative to the plugin folder), `width` in points (default its own size), `align`. Scaled down to fit, with rounded corners. In a chat, your messages show attached images this way. |
| `spinner` | Activity indicator with an optional `label`. |
| `divider` | A hairline. |

`text` and `code` take `selectable: true`: the arrow keys then reach them (when there are no rows),
⌘C copies their text, and ⌘R quotes them in the next submit, sent as `> ` lines above what you
typed. Unknown elements show a short note, so a plugin built for a newer Barkley still loads.

View fields: `placeholder` for the input, `busy` (spinner in the input bar), `refresh_ms` (ask again
after that long; how progress and streaming show up), `scope` (below), `recall: true` (there's queued
text: ↑ or ⌫ in the empty input sends `"event": "recall"`, and the plugin hands the text back), `input`
(replaces the input's text, e.g. what a recall took back), `footer` (a small line under the input, e.g.
a mode) and `keys` (keys the plugin handles, e.g. `["shift+tab"]`: pressing one sends
`"event": "key"` with `"key": "shift+tab"`) and `suggestion` (a proposed next message, shown in the empty
input; Tab or → puts it in the input).

For menus inside a scope: `menu: true` selects the first row and lets Enter or → run the selected one
even with text typed (which then filters, instead of being submitted). `record: true` sends the next
shortcut pressed as `"event": "key"` with e.g. `"key": "alt+space"`; Barkley's own hotkeys are off
meanwhile. `done: true` closes the scope, back to where it was opened from. `reload: true` says the
plugin changed `config.toml`, so Barkley applies it. The [Config](plugins/config) plugin uses all four.

#### Modes

A plugin can have parts with their own trigger: subfeatures, settings, one kind of result. List them
in the manifest, nested as deep as you need:

```toml
[[modes]]
keyword = "h"
name = "Heroes"      # its pill

[[modes.modes]]      # inside Heroes
keyword = "s"
name = "Settings"
```

While the input is pinned to the plugin, `h` + Space (or Tab) enters Heroes, then `s` + Space enters
Settings. The plugin gets the text without the triggers, and where it was typed in `"modes"`:
`{"id": 9, "query": "axe", "modes": ["h"]}`, or `$BARKLEY_MODES` (`h s`) for one-shot plugins.
Every step in is a pill: the plugin, its modes, then each row you opened. With more than one, they
sit on their own line above the input.

**Scopes.** A row with `{"type": "enter", "scope": "c1"}` hands the input to its plugin. Until you
leave (← or ⌫ on an empty input, or hiding the panel, unless the plugin has `restore = true`), each request carries `"scope": "c1"`: typing
sends `"event": "query"` and Enter, with no row selected, `"event": "submit"`. The row's title becomes
a pill. A row in a scope can open another one; stepping back returns to the first. `"submit": "text"`
on the action sends that text straight away. A view's `scope` moves the input to another scope, e.g.
from `"new"` to the conversation the plugin just created. Requests look like
`{"id": 8, "query": "…", "scope": "c1", "event": "submit"}`; refreshes use `"event": "refresh"`.
Files dropped on the panel come with the submit as `"files": ["/abs/path", …]`;
`barkley_plugin::chat` has helpers to carry them in a message (`with_files`, `split_files`) and to
read one for a model (`attachment`: an image as base64, or text).
Scopes need persistent mode to keep state; one-shot plugins get `$BARKLEY_SCOPE` and `$BARKLEY_EVENT`.
`barkley_plugin::run_view` handles both modes. The [Claude](plugins/claude) plugin is a full example.

### Shipping a plugin with Barkley

Bundled plugins live in [`plugins/`](plugins). Add a folder there with its `manifest.toml`. For a
Rust plugin, also add its crate to `members` in the root `Cargo.toml`. `scripts/bundle.sh` copies
each folder (minus `src/`, `tests/` and `Cargo.toml`) into `Barkley.app/Contents/Resources/plugins/`,
builds Rust plugins and puts their binary next to the manifest, and signs them. Folders named
`example-*` are templates and aren't shipped.

## Development

```sh
scripts/bundle.sh          # release build → target/Barkley.app
open target/Barkley.app
```

`scripts/bundle.sh --debug` builds a debug bundle instead. To see logs, run
`target/Barkley.app/Contents/MacOS/Barkley` directly.

**Signing (one-time):** run `scripts/dev-cert.sh`. It creates a self-signed "Barkley Dev"
code-signing identity in its own keychain (`~/Library/Keychains/barkley-dev.keychain-db`), and
`bundle.sh` signs with it from then on. The signature stays the same across rebuilds, so macOS keeps
the Accessibility grant. To use a real identity instead, set `BARKLEY_SIGN_ID="Apple Development: …"`.
Without either, the app is signed ad-hoc and loses the grant on every rebuild.

**Icon:** `assets/AppIcon.svg` is the source. `scripts/make-icon.sh` renders
`AppIcon.png`/`AppIcon.icns` (needs librsvg and iconutil). Both are checked in, so normal builds need
neither.

**Layout:**

- `crates/barkley-core`: query parsing, dispatch and ranking (nucleo), settings, and the plugin runner (one-shot and persistent). No AppKit, fully unit-tested.
- `crates/barkley-plugin`: the SDK for writing plugins in Rust.
- `crates/barkley-app`: the macOS shell: status item, `NSPanel`, hotkeys, actions, and the background-query → main-queue bridge.
- `plugins/*`: the bundled plugins.

**Checks:**

```sh
cargo fmt --all --check && cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo deny check
```

Debug builds also take a smoke hook. After `scripts/bundle.sh --debug`, running
`BARKLEY_SMOKE="10 km to mi" target/Barkley.app/Contents/MacOS/Barkley` opens the panel, runs the
query through the real UI, logs the rows and exits. It takes keyboard focus, so don't type while it
runs.

CI runs the same checks on every pull request. Every merge to `main` publishes the app as a GitHub
release (`v<version>-r<run>`), and the website in [`docs/`](docs) is redeployed to GitHub Pages with the
new download link (`scripts/prepare-pages.sh`). `assets/og.html` is the source for the social preview
image `docs/og.png`.

## Contributing and security

Contributions, especially new plugins, are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md). Report
suspected vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
