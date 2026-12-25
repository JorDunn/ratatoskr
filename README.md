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
native toasts and turns on do-not-disturb during a recording. History exists
in memory only. A restart clears it. See the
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
hand, once. `notifications.toml` keeps its name, place and settings.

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

`notifications.toml`. The daemon reads this file by hand, key by key —
never through Rust's `#[derive(Deserialize)]`. One bad setting drops to
its own default and prints one warning; every other setting in the
file still applies. A missing file gives every default with no warning.
A file the parser cannot read at all gives every default with one
warning. A bad config never stops the daemon from starting.

**Resolution chain** (first match wins; an environment variable set to the
empty string counts as unset):

1. `$SAOLA_CONFIG_DIR`
2. `$XDG_CONFIG_HOME/saola`
3. `~/.config/saola`

The path resolved this way, plus `notifications.toml`, names the file.

### Schema

The daemon watches the config directory while it runs. Edit
`notifications.toml`, and the change takes effect at once, with no
restart. An edit the parser cannot read gives one warning and changes
nothing — the daemon keeps the config it had before the edit.

```toml
# Do not disturb by default at startup (toggle at runtime from the
# notification centre or the control D-Bus interface).
dnd-default = false

# Maximum number of notifications kept in the in-memory history. Oldest
# entries drop first once the cap is reached.
history-cap = 100

# Let a critical-urgency notification show as a toast even while manual
# do-not-disturb is on. Never applies to auto-DND while saola-capture is
# recording — a critical toast is never burned into a screencast.
critical-bypasses-dnd = true

# Reserved for a future release — per-app notification rules are not read
# yet.
# [apps]
```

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
shows that an operator asked to dismiss the notification.

**Properties**

Each property below sends the standard D-Bus `PropertiesChanged` signal
at each time its value changes.

- `NotificationCount: u` — The number of notifications in history at this
  time. This is the number the saola-panel indicator shows as a badge.
  History holds at most `history-cap` notifications (see Schema, above).
  When history holds `history-cap` notifications, one saved notification
  drops out each time a new notification comes in. Then this number stops
  rising.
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
