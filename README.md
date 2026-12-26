# Ratatoskr

The notification system for Midgard, a Linux desktop environment built in
Rust (iced 0.14 + zbus) that targets the
[niri](https://github.com/YaLTeR/niri) Wayland compositor. One binary serves
three roles: the freedesktop notification daemon
(`org.freedesktop.Notifications`), the toast popup stack, and the
notification centre.

The program and the package are called `ratatoskr`. The package also installs
`midgard-notifications`, an alias for the program. Use the alias when another
app starts this one: it stays the same if the program gets a new name. Up to
version 0.2.0 this project was called `saola-notifications`; see "Moving from
saola-notifications," below.

## Status

In use: the maintainer runs it on a real niri session in place of mako. All
planned features work: the freedesktop notification daemon, the toast stack,
the notification centre, and a bridge that turns saola-capture signals into
native toasts and turns on do-not-disturb during a recording. History is kept
on disk and is still there after a restart; see "What is stored," below. See the
[releases page](https://github.com/JorDunn/ratatoskr/releases) for versions.
The user interface follows the
[Midgard style guide](https://github.com/JorDunn/libmidgard/blob/libmidgard-v2.4.0/design/MIDGARD-STYLE-GUIDE.md);
no one has measured the result against it.
[PLAN.md](PLAN.md) has the staged build plan. [AGENTS.md](AGENTS.md) has agent
conventions. [docs/REVIEW-v0.1.md](docs/REVIEW-v0.1.md) has the version 0.1
review.

## Building

```bash
cargo build
cargo build --release
```

Standard `cargo build`/`cargo test`/`cargo clippy --all-targets -- -D
warnings`/`cargo fmt --check` — see [AGENTS.md](AGENTS.md)'s Commands
section for the full verify sequence CI runs.

The build needs a C compiler (`cc`): SQLite is compiled from source into the
program. The system does not need SQLite.

## Running

```bash
cargo run --release
```

This command needs a niri compositor session and a D-Bus session bus.
The daemon asks to own the name `org.freedesktop.Notifications`, the
standard name every notifying app calls. When another notification
daemon — mako or dunst — owns that name first, this daemon writes a log
line and keeps running under its own name only. The control interface,
the capture bridge, and the toast and centre surfaces work either way. A
second copy of this daemon exits at once with a normal exit code,
instead of fighting the first copy for its own bus name,
`io.nodetwo.Midgard.Notifications1`.

For a packaged install, `contrib/systemd/midgard-notifications.service`
is a `systemd --user` unit. The unit starts the daemon under a niri
session only (see the unit file for the exact rule), and restarts the
daemon after a failure. `contrib/aur/PKGBUILD` builds and installs the
program, its alias, the unit, and a link that turns the unit on with no
extra step.

### Moving from saola-notifications

Nothing here reads the old names or turns off the old unit. Do these steps by
hand, once. The settings have moved since: see "Moving from
notifications.toml," below.

1. Turn off the old unit. This also stops the old daemon, which would
   otherwise keep `org.freedesktop.Notifications` for itself:

   ```bash
   systemctl --user disable --now saola-notifications.service
   ```

2. Replace the old program.
   - **Arch package:** build and install the new package with `makepkg -si`.
     When pacman says that `ratatoskr` and `saola-notifications` are in
     conflict and asks to remove the old one, answer yes. The default answer
     is no, and it cancels the install.
   - **By hand:** run `cargo uninstall saola-notifications`, delete
     `~/.config/systemd/user/saola-notifications.service`, install the new
     program, and copy `contrib/systemd/midgard-notifications.service` into
     the same folder. Point its `ExecStart` at your program.

3. Turn on the new unit:

   ```bash
   systemctl --user daemon-reload
   systemctl --user enable --now midgard-notifications.service
   ```

   With the Arch package, `start` is enough in place of `enable --now`: the
   package already starts the unit at each login.

4. Change the old name where you wrote it yourself: a `spawn-at-startup` line
   or key binding in your niri config, a
   `~/.config/systemd/user/saola-notifications.service.d` folder (rename it to
   `midgard-notifications.service.d`), or a `RUST_LOG` filter
   (`saola_notifications=debug` is now `ratatoskr=debug`).

### Isolated tests (nested niri)

To try the daemon without a real session, run niri inside a window.
Point the daemon and a test tool such as `notify-send` or `busctl` at
one shared D-Bus session bus:

```bash
niri &                                  # a niri window opens; its own log names its Wayland socket
export WAYLAND_DISPLAY=wayland-2        # whatever that log printed
export MIDGARD_STATE_DIR=$(mktemp -d)   # not your real history
dbus-run-session -- bash -c '
  ./target/release/ratatoskr &
  notify-send "Hello" "A test notification"
  niri msg layers                       # lists layer-shell surfaces this daemon created
'
```

`niri msg layers` shows only that a surface exists, and where. It does
not show what, if anything, the surface draws. See "A known
limitation," below.

## Theme

Toasts and the notification centre follow the Midgard theme and light or dark
mode. Choose them in `~/.config/midgard/theme.toml` (see the style guide,
"Configuration"). A change applies while the daemon runs. One exception: a
theme with another font family needs a restart, because the default font is
set once at start-up. A theme that cannot be loaded leaves the running theme
in place and writes one warning to the log. Without a `theme.toml`, the theme
is Index.

## Configuring

The settings are the `[notifications]` table of
`~/.config/midgard/config.toml`. All Midgard apps share that file, and each
reads its own table.

**Where the file is** (the first file that exists is read; files are not
merged):

1. `config.toml` in the Midgard config folder: `$MIDGARD_CONFIG_DIR`, else
   `$XDG_CONFIG_HOME/midgard`, else `~/.config/midgard`.
2. `midgard/config.toml` in each folder of `$XDG_CONFIG_DIRS` (default
   `/etc/xdg`).

`theme.toml` is in the same folder.

### Schema

```toml
[notifications]
# Do not disturb at start-up (toggle at runtime from the notification centre
# or the control D-Bus interface). An edit applies at the next start.
dnd-default = false

# Maximum number of notifications kept in history, from 0 (no history, and
# what is stored on disk is deleted) to 1000. Oldest entries drop first once
# the cap is reached. A higher number is reduced to 1000, with a warning.
history-cap = 100

# Let a critical-urgency notification show as a toast even while manual
# do-not-disturb is on. Never applies to auto-DND while saola-capture is
# recording — a critical toast is never burned into a screencast.
critical-bypasses-dnd = true

# [notifications.apps] is reserved for per-app rules and is ignored for now.
```

### History limits

History has two firm limits:

- It never holds more than 1,000 notifications. `history-cap` sets a lower
  number.
- It drops notifications older than 30 days. It does this at start-up and when
  a new notification arrives, not on a timer, so an idle daemon may hold an old
  entry until then.

A lower `history-cap` saved while the daemon runs drops the oldest entries at
once. `0` empties history.

### What is stored

History is saved on disk, so the notification centre still shows it after a
restart of the daemon or the computer.

- **What:** the app name, title, body, urgency and arrival time of each
  notification in history. This is the text as the app sent it, without
  encryption, and it can be private. Pictures and buttons are not stored, so a
  restored notification shows neither. A notification that its app marks as
  transient (a volume change, for example) is never stored; the centre shows it
  until the daemon stops.
- **Where:** `ratatoskr/state.db` in the Midgard state folder:
  `$MIDGARD_STATE_DIR`, else `$XDG_STATE_HOME/midgard`, else
  `~/.local/state/midgard`. Only your user can read the folder.
- **For how long:** as long as it is in history (see "History limits," above).
- **How to clear it:** use "Clear all" in the notification centre, or call
  `DismissAll()`. To delete one notification, click it in the centre. Deleted
  text is overwritten in the files, not only marked as deleted. Text that an
  app replaced with an update can stay in `state.db-wal` until the next
  notification is deleted or the daemon starts again.
- **How to turn it off:** set `history-cap = 0`. This deletes what is stored,
  at once or at the next start, and the centre then stays empty. There is no
  setting that keeps history in memory only.

  **Check the log after you edit `config.toml`.** A `history-cap` that is not
  a valid number counts as the default, 100, and so does the whole file when it
  has a syntax error at start-up, also one in another app's table. With `0`
  set, notifications are then stored again. With a cap above 100 set, all but
  the newest 100 are deleted for good. The daemon logs a warning.

If a change cannot be written (the disk is full, or another program holds the
database), the daemon logs a warning and tries again: with the next change, and
once a minute until it works. If it stops before that, the change is lost. A
notification you deleted is then still on disk, and is back in the centre at
the next start.

If the database cannot be used, the daemon logs one warning and keeps history
in memory until it stops. A damaged database is moved to
`state-damaged-1.db` (or the next free number) in the same folder, and a new
one is made. The daemon never deletes that file, and clearing history does not
change it. Delete it by hand.

The daemon's log is separate: it has the app name and title of each
notification, and clearing history does not remove them from the system
journal.

### Changes and mistakes

The daemon watches the file while it runs. Save it, and `history-cap` and
`critical-bypasses-dnd` apply with no restart.

- A bad value falls back to its own default, with one warning. The other
  settings still apply.
- No file, or no `[notifications]` table, gives every default with no warning.
- A file that is not valid TOML gives one warning. At start-up the daemon uses
  the defaults. A running daemon keeps the settings it has.

A warning is logged once, not on every save. A bad config never stops the
daemon from starting.

### Moving from notifications.toml

`notifications.toml` is no longer read. Do these steps once:

1. Find your old file: `$SAOLA_CONFIG_DIR/notifications.toml`, else
   `$XDG_CONFIG_HOME/saola/notifications.toml`, else
   `~/.config/saola/notifications.toml`.
2. Add a `[notifications]` table to `~/.config/midgard/config.toml`, and copy
   your lines under it. The key names are the same. An `[apps]` table becomes
   `[notifications.apps]`.
3. Delete `notifications.toml`. While it exists, the daemon logs one line
   about it at start-up. The daemon never changes or deletes it.
4. If you set `$SAOLA_CONFIG_DIR`, set `$MIDGARD_CONFIG_DIR` in its place. It
   also moves the theme files: `theme.toml` is read from that folder.

## Architecture, for contributors

One process, `iced_layershell::build_pattern::daemon`, booting with zero
surfaces and spawning `Toasts` or `Centre` on demand. One tokio runtime
shared by iced and zbus. Full binding rules — surface geometry, the D-Bus
bridge shape, name-claim posture, the module pattern, resilience rules, and
the zero-hardcoded-style rule with its theme-gap protocol — live in
[AGENTS.md](AGENTS.md); that document, not this README, is the source of
truth for contributing code. The staged build plan and its frozen
external contracts (`org.freedesktop.Notifications`,
`io.nodetwo.Midgard.Notifications1`, the consumed
`io.nodetwo.Midgard.Capture1` signals) are in [PLAN.md](PLAN.md).

### `org.freedesktop.Notifications` (frozen contract)

This is the standard freedesktop notification-daemon interface. Every
notifying app speaks this interface now — `notify-send`, web browsers,
chat clients — no matter which desktop it runs on. This daemon serves
the interface as the freedesktop specification defines it. This
section names only the exact values this daemon returns, not the full
specification.

The daemon serves this interface at the object path
`/org/freedesktop/Notifications`. It serves this interface only while
it owns the matching bus name (see "Running," above, for the other
case).

- `GetCapabilities() -> as` — Returns the list `["body", "actions",
  "icon-static", "persistence"]`. This daemon does not support
  `body-markup`. An app may send Pango or HTML markup in a
  notification's body text. This daemon removes that markup before
  it shows the text.
- `GetServerInformation() -> (ssss)` — Returns `("Midgard Notifications",
  "Midgard", <this daemon's version number>, "1.2")`. The first value says what
  this daemon does. It is not the program's name, so an app that matches on
  it keeps working if the program gets a new name. The value `"1.2"`
  names the version of the freedesktop specification this daemon
  implements. This value does not change with the daemon's version
  number.
- `Notify(...) -> u` — Accepts a new notification and returns its `id`.
  When a caller sets `replaces_id` to an `id` in use, this daemon
  returns that same `id`.
- `CloseNotification(u id)` — Removes one notification, named by `id`,
  from the toast stack, and sends `NotificationClosed(id, 3)`.
- `NotificationClosed(u id, u reason)` — A signal this daemon sends
  each time a notification leaves the toast stack. `reason` is `1`
  when the notification's timeout ran out, `2` when an operator
  dismissed it by hand (a card click, an action pill, or a dismissal
  through `io.nodetwo.Midgard.Notifications1`), or `3` after a
  `CloseNotification` call.
- `ActionInvoked(u id, s action_key)` — A signal this daemon sends
  when an operator picks one of a notification's action pills, or
  clicks a card that carries a `"default"` action.

### `io.nodetwo.Midgard.Notifications1` (frozen contract)

`io.nodetwo.Midgard.Notifications1` is the control interface for the saola-panel
indicator. `contrib/notifications/README.md` is the fixed contract file
for this interface; this section and that file must always agree. This
part of the document gives the method names, the property names, and the
correct output for each one. Get agreement from Jordan before you make a
name or an output here different. Other software uses this interface at
this time.

The daemon controls this interface at the object path
`/io/nodetwo/Midgard/Notifications1`.

**Methods**

- `ToggleCentre()` — Open the notification centre when it is closed. Close
  the notification centre when it is open.
- `OpenCentre()` — Open the notification centre. Do not act when the
  notification centre is open.
- `CloseCentre()` — Close the notification centre. Do not act when the
  notification centre is closed.
- `SetDnd(b)` — Set manual do-not-disturb to the value `b`. This command
  does not set auto-DND. Auto-DND is the do-not-disturb condition that
  starts with no command from an operator, while saola-capture records
  the screen.
- `Dismiss(u id)` — Remove one notification, named by `id`, from the toast
  stack and from history. If no notification has that `id`, this command
  does not act. This command gives no error.
- `DismissAll()` — Remove all notifications from the toast stack and from
  history.

Each dismissal through this interface sends a `NotificationClosed(id, 2)`
signal from `org.freedesktop.Notifications`. This interface sends one
signal for each notification it removes. The value `2` in this signal
shows that an operator asked to dismiss the notification. A notification
restored from an earlier run gets no signal, because its `id` is no longer in
use. `DismissAll()` removes such notifications too. `Dismiss` cannot name one.

**Properties**

Each property below sends the standard D-Bus `PropertiesChanged` signal
at each time its value changes.

- `NotificationCount: u` — The number of notifications in history at this
  time. This is the number the saola-panel indicator shows as a badge.
  History holds at most `history-cap` notifications (see Schema, above).
  When history holds `history-cap` notifications, one saved notification
  drops out each time a new notification comes in. Then this number stops
  rising. The number includes notifications restored from earlier runs, so it
  can go up soon after start-up with no new notification. It can also go down
  with no dismissal: when notifications older than 30 days are dropped, or
  when a lower `history-cap` is saved.
- `DndActive: b` — This property is `true` when do-not-disturb applies at
  this time, from `DndManual` or from an active saola-capture recording.
- `DndManual: b` — This property is `true` when an operator sets
  do-not-disturb, through `SetDnd` or through the toggle in the
  notification centre.
- `CentreOpen: b` — This property is `true` when the notification centre
  is open at this time.

## A known limitation

Inside a nested niri window, the toast and the notification centre draw no
visible frame. `niri msg layers` still lists them. Do visual checks on a real
niri session.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at
your option.
