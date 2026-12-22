# One workspace controller

The bundled [version 1 controller](../../remuda-node/src/workspace/controllers/workspace.lua)
keeps native session and Drive sidebar preferences. On an explicit Review, it
opens the reader with document focus. Opening a reply or a TUI Inbox item
captures the controller for the first Review of that message. No document is
read until the user chooses its link.

Set `REMUDA_WORKSPACE_LUA` to one absolute local file before launching the Browser
or either TUI. Edits apply on the next action. An explicit per-action environment
variable takes precedence, including when its path is invalid. Existing scripts
keep their original boolean globals. The same flag is available on `event`.

```lua
if event.kind == "session.open" then return "session.open_chat" end
if event.kind == "drive.open" then return "document.focus" end
if event.kind == "notification.open" then return "notification.session_chat" end
if event.kind == "review.begin" then return "review.compose" end
if event.kind == "review.ready" then return "review.document_only" end
return "default"
```

Only eligible native actions dispatch these events. Each accepts only its own
results. A pending Review keeps its original script until completion.

## Editing the built-in modules

For development, start the existing GUI or TUI with an absolute directory.

```sh
export REMUDA_WORKSPACE_LUA_DIR="$PWD/remuda-node/src/workspace/controllers"
```

Edit the Lua sources and repeat an action. For example, change
`tree_indent_px` in `workspace.lua` and reopen the workspace, or change
`restore_origin` to `show_list` in `conversation.lua` and open a new notification.
An open route retains its snapshot. The directory is read per decision, so
finish saving related files before trying a change. Per-action overrides
and `REMUDA_WORKSPACE_LUA` take precedence. Missing or oversized modules
fall back to the built-in set. The same restricted VM runs both versions.

## Portable Browser distribution

Each Browser release also builds a `.tar.gz` for the same target and build.
Extract the complete directory and keep `bin/` and `share/remuda/workspace/`
together. Replace or roll back the whole directory as a unit. The single-file
updater still uses the standalone executable with embedded defaults.

The portable host reads the seven modules once at startup from its own
installation. It rejects missing files, incompatible BUILD values and failed
initial Lua evaluation. BUILD checks compatibility only. Verify the release
asset digest before extracting and use a trusted installation directory.
The daemon's Lua tools, execution guards and terminal keybindings are unchanged.

To build a local distribution from the repository root on a Unix host,
use a fixed build ID for the host and its resources.

```sh
export REMUDA_VERSION=0.1.0 REMUDA_BUILD=local
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --manifest-path remuda-browser/tui/Cargo.toml --features remuda/workspace-dist
app="$CARGO_TARGET_DIR/debug/remuda-tui"
scripts/package-workspace.sh "$app" "$REMUDA_VERSION+$REMUDA_BUILD" tui.tar.gz
tar -xzf tui.tar.gz
remuda-tui/bin/remuda-tui --internal-workspace-check
```

For desktop GUI use `gui` and `remuda-gui` in place of `tui` and `remuda-tui`.
After a Lua-only edit repeat the packaging and extraction steps with the
same host. New host APIs or event fields require a Rust build.

## Stateful workflows

For a single-file override, put the complete script at the path selected by `REMUDA_WORKSPACE_LUA`.
Keep the first two lines exactly as shown.

```lua
-- remuda-workspace:1
-- controller:1
```

Each event starts a fresh restricted Lua environment. The host supplies
`state` (initially `"idle"`), `event.kind` and the relevant boolean. Return
`{state = "reading", command = "wait"}` or another entry from the table.
State names use 1–48 ASCII letters, digits or underscores. The host reserves
`stopped` for faults. Files without the controller marker keep the v1
single-action interface above.

| Event | Available fact | Allowed commands |
| --- | --- | --- |
| notification.open | compact | open_thread, open_overview, confirm_thread |
| notification.confirmed | confirmed | open_thread |
| thread.ready | ready | load_message, wait |
| message.loaded | can_reply | wait, focus_draft |
| review.begin | wide | review.read, review.confirm, review.cancel, native |
| review.confirmed | confirmed | review.read |
| review.ready | ready | review.focus_chat, review.focus_document, review.document_only, review.side_by_side |
| review.closed, review.failed, review.cancelled | finished | review.restore_origin, review.resume_draft |
| review.returned | resume | wait, focus_draft |
| message.back | back | restore_origin, show_list |

Each state owns an event table. Add or replace a handler on the affected
state before dispatch. Other states do not inherit the change. Only the
selected handler runs. An unregistered transition returns no command and
the host stops that flow. Native command allowlists still apply.

For a concrete experiment, change the bundled `notification.open` decision to
`move("pending", "confirm_thread")` and the `message.loaded` decision to
`move("reading", can_reply and "focus_draft" or "wait")`. On the next
notification the GUI prompts before navigation. In a TUI, select an Inbox
row and press Enter a second time to confirm. Esc cancels. The TUI already
has the conversation selected, so the two thread routes share that context.
At thread readiness, `wait` skips the explicit message request. It does not
disable background history refresh.

The first linked Review starts at idle with a separate phase. If both actions
use the same controller, its exit passes the requested draft focus to the
parent as `resume`. The parent chooses whether to focus or keep reading.
Back normally restores the saved workspace. `show_list` first returns to the
thread list. The list is already the TUI origin. Explicit per-action policies
retain independent exit behavior.

Only the native host can read the bound target or focus an eligible draft.
Commands cannot send, change the address, or supply a path. A bad initial
decision falls back to the bundled workflow. A malformed continuation stops
the workflow without replay. Native Back remains available.

## Compose existing panes

Use the following file to stack the conversation above the document after a
successful read. Change `vertical` to `horizontal` to put them side by side.
The named panes keep their native state. Back or Esc returns to the conversation.

```lua
-- remuda-workspace:1
if event.kind == "notification.open" then return "notification.review" end
if event.kind == "review.begin" then return "review.compose" end
if event.kind == "review.ready" and caps.split then
    return {
        version = 1,
        layout = {
            split = "vertical",
            children = {panes.chat, panes.document},
            chat_percent = 45
        },
        focus = panes.document,
        back = "restore_origin"
    }
end
return "default"
```

Version 1 accepts this ordered pair of panes and an integer chat percentage
from 30 to 70. The default is 50. The Browser preserves manually resized
widths. A short window falls back to a horizontal split. A narrow TUI shows
one document. A wide Review can also return `review.focus_chat`,
`review.focus_document`, or `review.document_only`.

The first line may declare the controller version as shown above. Headerless
legacy files remain usable. An unknown declared version, invalid path, or
script failure falls back to native handling. To roll back without restarting,
copy the bundled source or a previous working file over the selected local file.
To disable a controller explicitly, use a local file containing `return "default"`.
Existing requests keep their captured policy. Only local files are loaded.

## Per-action overrides

Start a new Browser process with `REMUDA_BROWSER_SESSION_OPEN_LUA` pointing to an absolute path on a local disk. This experiment uses the process environment, so a Browser already running without it must be closed first. For example, save this as `open.lua` and launch from a shell:

```lua
-- The sidebar opens the eligible session's Conversation.
return "session.open_chat"
```

```sh
REMUDA_BROWSER_SESSION_OPEN_LUA="$PWD/open.lua" remuda-gui
```

Click a running session in the sidebar or focus its row and press Enter. Edit the file to return `"default"` and open the same session again to restore native mode selection. The native preference and compact-layout defaults still apply. The session event exposes `compact`, a boolean indicating the existing compact mobile layout heuristic.

Rust resolves the current session instance and checks that its inbox supports Conversation before consulting the policy. Each activation uses a fresh Lua state with no host API or standard library in the script environment. Source is limited to 16 KiB, Lua memory to 256 KiB and execution to 10,000 VM instructions. A missing file, invalid result, or script failure uses the normal open path. The manual mode buttons and explicit notification destinations still use their own native handlers.

## Implementation sequence

| Step | Lua choice | Rust owns |
| --- | --- | --- |
| 1. Drive file open | Native split or focus the reader after a successful open | Drive grant, origin, revision, result handling and document focus |
| 2. Node details session row | Native selection or open Conversation | Exact row binding and the existing selection-only default |
| 3. TUI session open in Browse mode | Native action or navigate to Conversation | Key dispatch mode, modal priority and instance validation |
| 4. Reply notification presentation | Native destination presentation or another supported view of the same reply | Exact peer, thread and message, authorization and return focus |
| 5. Explicit Review action | Keep the current thread alongside its linked document | Per-step identity and authorization checks, cancellation and error recovery |

Drive comes first because its existing request ticket lets a second action prove the native transition and preserve async ordering. Node Details then reuses session selection. After those two actions established the boundary, TUI reuses the bounded evaluator. Notification routing requires an exact existing thread. Review performs a scoped document read from a visible thread and validates that context before presentation.

## Drive reader focus

Set `REMUDA_BROWSER_DRIVE_OPEN_LUA` to the absolute path of a local policy returning `"document.focus"` or `"default"`. Click a Drive file or open it from the Drive list with the keyboard. The policy can move keyboard focus to the reader once the latest requested document opens successfully. It applies while Drive still holds focus and preserves the native split layout. The decision is made when the file is requested, so edits take effect at the next open. Document links and background results use the native behavior.

The same session policy applies when you click a running row in Node Details. The native behavior there selects the session without attaching the terminal composer.

## TUI Browse

Set `REMUDA_TUI_SESSION_OPEN_LUA` to the absolute path of a local policy returning `"session.open_chat"` or `"default"` before launching the TUI. An unmodified Enter from the session list can open the selected session's Conversation if its instance is current and an inbox is available. The TUI sets `compact` to false. Explicit key bindings, visual selection, permission overlays, terminal focus, and Compose retain their native dispatch.

## Reply notifications

Set `REMUDA_BROWSER_REPLY_OPEN_LUA` to a local policy returning `"notification.session_chat"` to reveal a reply in the selected session's Conversation when that exact source and thread are already open there. Other replies open the existing Threads view. The normal notification path still requests the exact message from its original Inbox.

## Review a linked document

Set `REMUDA_BROWSER_REVIEW_LUA` to a local policy returning `"review.side_by_side"` to use **Review [filename]** in a thread with a Drive link. On a wide workspace, the thread remains visible next to the document. A compact workspace or a default policy uses the normal link behavior.

Rust checks that the exact message from the same Inbox still contains the link. The existing scoped Drive reader performs the read. If the thread changes, the workspace narrows, a newer request replaces the review, or the read is denied, the review stops before displaying the file. The selected message and its draft stay in the existing thread.

### Let Lua decide when to read

In the Browser and both TUIs, put the following in a local file selected by
`REMUDA_BROWSER_REVIEW_LUA`. Replace the first return value with `"review.read"`
for immediate opening, or `"review.cancel"` to decline without reading.

```lua
if event.kind == "review.begin" then return "review.confirm" end
if event.kind == "review.confirmed" then return "review.read" end
if event.kind == "review.ready" then return "review.focus_document" end
if event.kind == "review.closed" or event.kind == "review.failed" then
    return "review.resume_draft"
end
return "review.restore_origin"
```

Choose Open or Cancel in the Browser. In the TUI press d to request a document,
then d again to confirm or Esc to cancel. The pending choice retains its original
script and message. Only `review.read` on confirmation can start the read.
Cancellation before reading can return `review.resume_draft` on `review.cancelled`.
Returning to a reply respects the original message and never sends text.
An unavailable or invalid initial policy uses native link behavior, so this is
a workflow preference. Drive permissions always apply independently.

### Compose the Review panels at completion

The same Review policy can return `"review.compose"` at click time to handle a
second event once the scoped document read succeeds:

```lua
if ready then
    return "review.document_only"
end
if wide then
    return "review.compose"
end
return "default"
```

The click event exposes `wide`. The completion event exposes `ready`, `caps` and
`panes`. The workspace uses the script captured at click time for that read.
Edit the file to change the next Review. At completion, `"review.document_only"`
maximizes the existing document panel. The native Back action returns to the
same conversation and draft. Other results or script errors keep the conversation
alongside the document. The existing `"review.side_by_side"` path makes its
choice at click time.

Rust checks the active thread, message, link and request before calling the
completion policy. Denied, superseded or no-longer-current reads do not call it.

### Terminal workspaces

Both TUIs handle Conversation in the workspace loop while keeping the
session catalog live. The cluster TUI also keeps its peer tree live. F7 switches between Terminal and Conversation.
In the cluster TUI, F6 moves between the session tree and Conversation. The shared
`REMUDA_TUI_SESSION_OPEN_LUA` action also applies to Enter on a current session
row. The unconfigured path retains the native terminal action.

When reading a message, use `[` and `]` to select an explicit Drive link and
`d` to open it. A wide terminal can show the conversation and text document
together. Tab changes the active pane, and Esc in the document returns to the
same conversation. Narrow terminals show the document on its own. The same
`REMUDA_BROWSER_REVIEW_LUA` completion policy can request document-only on
wide terminals as well.

The TUI uses the bounded UTF-8 Drive reader. Formats that need graphical
rendering are available through the Browser document viewer.

### Resume an existing reply (opt-in)

Set `REMUDA_BROWSER_REPLY_OPEN_LUA` to the absolute local path of
[resume-reply.lua](resume-reply.lua) before starting either client. The bundled
controller still opens messages for reading. For a comparison, change the
sample's `["message.loaded"] = reply` to `["message.loaded"] = wait` and open the
message again. A running interaction keeps its original script.

The second line `-- controller:2` opts into a scoped reply operation.
On `message.loaded`, Lua receives `event.binding` (none, same, other, unknown),
`delivery` (settled, pending, uncertain), `has_text`, `reply_capable`, `group`,
`attachments` and `attachment_pending`. The controller may wait or request
`resume_draft`. It cannot create a new draft, choose a recipient or send.
The editor checks the current target, text, binding and write state. Lua gets
one of `draft.applied`, `draft.stale` or `draft.denied` and can update its state
with `wait`. No automatic retries. A v1 controller retains its original
`focus_draft` behavior.

To use the same rule after document review, point both
`REMUDA_BROWSER_REPLY_OPEN_LUA` and `REMUDA_BROWSER_REVIEW_LUA` at that file,
or set `REMUDA_WORKSPACE_LUA` alone. Each explicit linked review retains the
message controller when both v2 scripts match. The parent keeps the original
source and each child starts at idle. A newer review or leaving the route
invalidates the previous child. After failure, choosing a link again is a new
user action. No background retry reads a document. On `review.restore_origin` the
parent receives `review.returned` once with fresh draft facts and one of
`event.closed`, `event.failed` or `event.cancelled`. The sample resumes only
after a normal close. A stale view cannot take focus. A different review
script keeps its own behavior and cannot resume the parent controller.

## Re-entering a session and opening a session alert

Use these branches before the final return in a workspace policy.

```lua
if event.kind == "session.open" and event.has_previous_mode then
    return "session.restore_mode"
elseif event.kind == "alert.open" and event.chat_available then
    return "alert.chat"
end
```

The GUI and both TUIs remember up to 64 session mode choices per workspace,
keyed by peer, name and instance. Only booleans reach Lua (compact,
has_previous_mode, was_chat). An unknown mode preserves native behavior.
A session alert in the GUI uses REMUDA_BROWSER_ALERT_LUA or the shared file.
It runs for current Chat-capable destinations, supplies compact, chat_available
and remote, and accepts alert.chat or alert.terminal (the default).
Back returns to the saved workspace. Inbox reply routing is unchanged.

### Drive sidebar

On a file selection, the GUI and cluster TUI call drive.open with
from_sidebar=true. Return document.only to maximize the successful foreground
read, or document.focus to use normal document focus (already the TUI default).
Tab and zoom take precedence over pending layout changes. The local-only TUI
has no general Drive sidebar. Explicit conversation reviews use review.begin.

### Recovery, layout and startup

Use REMUDA_WORKSPACE_LUA or override just one policy family below. These
events return strings. The native behavior remains the fallback.

| Override | Event and facts | Choices |
| --- | --- | --- |
| REMUDA_BROWSER_RECOVERY_LUA | line.failed (uncertain, busy, limited) | line.guide or line.native |
| REMUDA_BROWSER_RECOVERY_LUA | session.ended (has_live) | session.select_live or session.keep_snapshot |
| REMUDA_BROWSER_LAYOUT_LUA | layout.open (touch) | geometry table or legacy preset |
| REMUDA_STARTUP_LUA | startup.options (missing, stopped) | startup.connect or startup.versions |

The GUI and both TUIs keep line delivery receipts authoritative. A hint can
explain refusal or uncertainty, never resubmit a line. In the cluster TUI a
live row can be selected while the ended snapshot remains the active view
with input disabled. Layout suggests initial geometry at GUI split creation or cluster TUI document creation. Minimum sizes, explicit review
layouts and manual resizing take precedence. The interactive CLI may show
a connection or version hint in its setup menu. It never chooses an option
or confirms installation on behalf of the user.

#### Layout values from Lua

Set `REMUDA_BROWSER_LAYOUT_LUA` to the absolute path of a local Lua file.
The shared `REMUDA_WORKSPACE_LUA` controller can handle the same event.

```lua
if event.kind == "layout.open" then
    return {
        terminal_percent = event.touch and 55 or 63,
        sidebar_px = 310,
        tree_indent_px = 10,
        divider_px = event.touch and 24 or 9,
        sidebar_divider_px = event.touch and 24 or 7,
        sidebar_cols = 37,
        drive_sidebar_cols = 32,
    }
end
return "default"
```

| Integer field | Accepted values | Where it applies |
|---|---|---|
| terminal_percent | 1–99 | Terminal share of a document split in the GUI and cluster TUI |
| sidebar_px | 208–4096 | Initial GUI session sidebar width, overriding compact_sidebar |
| tree_indent_px | 0–24 | GUI session indentation per level, up to eight levels |
| divider_px | 5–48, touch 20–48 | GUI document divider |
| sidebar_divider_px | 5–48, touch 20–48 | GUI session sidebar divider |
| sidebar_cols | 24–255 | Cluster TUI session tree width in columns |
| drive_sidebar_cols | 24–255 | Cluster TUI Drive tree width in columns |

Each invalid or missing field falls back independently. GUI units are logical
pixels. Both TUI trees are capped at half the screen. Without a suggestion,
the session tree sizes to its contents and Drive uses 28 columns. A missing
terminal percentage preserves the GUI half split and the TUI's native
one-third document width, subject to minimums. Legacy strings `layout.read`,
`layout.equal` and `layout.work` still request 40%, 50% and 60%.

The workspace reads sidebar settings at creation. Reopen the workspace to
pick up external edits. The cluster TUI also reads the terminal percentage
when creating a preview. Rendering and dragging use stored values. Editing
the built-in defaults in `controllers/workspace.lua` requires a rebuild.


### Navigation defaults

The [domain controllers](../../remuda-node/src/workspace/controllers/) define ordinary navigation rules. Override
them with REMUDA_BROWSER_NAVIGATION_LUA or use the shared file. Each event
accepts only its two commands. Invalid choices keep native behavior.

| Event | Boolean fact | Commands |
| --- | --- | --- |
| threads.open | unread_only | threads.unread, threads.all |
| schedule.saved | all | schedule.session, schedule.all |
| document.closed | has_next | document.previous, document.next |
| drive.uploaded | expanded | drive.keep, drive.expand |
| cluster.failed | saved | cluster.list, cluster.edit |
| attachment.failed | has_others | attachment.error, attachment.guide |
| reply.selected | group | reply.focus, reply.stay |
| node.open | remote | node.keep_sidebar, node.dismiss_sidebar |

The GUI owns thread filters, scoped schedule lists, document tabs, composer
focus and node overlays. Only a failed connection to the still-selected saved
mobile profile can offer its edit form. No changes are saved by this event.
Drive expansion is shared with the cluster TUI. Keeping the expansion state
still refreshes the directory. Reply focus never changes the recipient.

### View preferences

At creation, GUI components read workspace.open through the layout policy.
This runs outside the paint and key handling loops. Edit the branch in the
bundled file or put the following before the first event dispatch in a copy
of resume-reply.lua. Reopen the workspace after changing these preferences.

```lua
if event.kind == "workspace.open" then
    return {
        available_first = true,
        unread_first = true,
        participants_only = false,
        compact_sidebar = event.touch,
        confirm_web = true,
        dark = true
    }
end
```

The local node stays first. Connecting and offline peers move after the
other peers. Unread threads move before read ones within loaded history.
The mention menu can restrict suggestions to current participants. This
does not grant or revoke membership. A compact initial sidebar remains
resizable. Confirming a terminal web link uses the native URL prompt.
A saved theme, including System, takes precedence over the dark flag.
Omit dark to follow the system by default. Only Lua booleans are accepted.
