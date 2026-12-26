# AGENTS.md — ratatoskr

Notification system for Midgard (called Saola before), a Linux desktop
environment built in Rust (iced 0.14 + zbus) targeting the **niri** Wayland
compositor. The crate, program and package are `ratatoskr`;
`midgard-notifications` is its alias. One binary,
three surfaces of responsibility: the freedesktop notification **daemon**
(`org.freedesktop.Notifications`), the **toast** popup stack, and the
**notification centre**. Every sibling repo reserves this slot explicitly —
saola-capture ships an interim toast renderer waiting to be handed over,
and `libmidgard` carries the notification card styles, motion helpers, and
tokens.

**Keep this file current.** Every PLAN.md stage that changes commands,
architecture, dependencies, or conventions updates this file in the same
stage and says so in its handoff. A stale AGENTS.md is a bug.

> Status: **v0.1 feature-complete, reviewed.**
>
> **2026-12-25 — settings moved to the shared Midgard config file**
> (JorDunn/ratatoskr#16, breaking). They are the `[notifications]` table of
> `~/.config/midgard/config.toml`; `notifications.toml` is no longer read,
> and `src/config_watch.rs` and the direct `inotify` dependency are gone.
> Older entries below describe the old file.
>
> **2026-12-25 — history is kept on disk** (JorDunn/ratatoskr#18), in
> `~/.local/state/midgard/ratatoskr/state.db`, through the `state` feature of
> `midgard-config`. See "History on disk" under Architecture. No one has
> checked a centre with restored entries on a real screen yet.
>
> Work is tracked as GitHub issues in JorDunn/ratatoskr, with this repo's
> settings (board, branches, gate, what needs Jordan) in `docs/DISPATCH.md`.
> PLAN.md is the v0.1 build plan; its binding sections still hold.
>
> **2026-12-25 — the theme is live `libmidgard`**
> (JorDunn/ratatoskr#15). `saola-theme` is gone; `libmidgard-v2.4.0` with the
> `live` feature takes its place. `Daemon` holds an `Arc<Theme>` from
> `midgard::live::initial()` and follows `midgard::live::subscription()`, so
> toasts and the centre restyle when `~/.config/midgard/theme.toml` or the
> system color scheme changes. A changed theme rebuilds `store::Limits` and
> resyncs both surfaces (text sizes change card heights); an equal one does
> nothing; a refused one keeps the running theme and logs a warning. The
> default font is set once at start-up, so another font family needs a
> restart. The default theme is now Index, not the old look (which is
> Classic). The vendored style guide is deleted; dated entries below use its
> section numbers. No one has checked the themes on a real screen yet.
>
> **2026-12-25 — the app is now `ratatoskr`**, with `midgard-notifications`
> as an alias (JorDunn/saola-notifications#5). The systemd user unit is
> `midgard-notifications.service` and starts `/usr/bin/ratatoskr`. Release
> tags are `v<version>`; the old `saola-notifications-v*` tags stay, and
> `release-plz.yml` carried a bridge between the two until v0.3.0 was out;
> the bridge has been removed.
> `GetServerInformation` answers `Midgard Notifications` (vendor `Midgard`, both approved by Jordan), because neither
> the program's name nor its alias goes on D-Bus. Nothing reads an old name. The
> layer-shell namespaces keep theirs: that rule is not decided yet. The
> local checkout folder is still `saola-notifications`.
>
> **2026-12-25 — confirmed on a real screen.** Jordan installed 0.3.1 on a
> real niri session in place of mako. Asked to check a test toast, the panel
> bell opening the centre, and a capture notification, Jordan reported that
> everything seems to work. No one has measured it against the style guide.
>
> **2026-12-25 — the D-Bus names moved to the Midgard names**
> (JorDunn/saola-notifications#4, approved by Jordan):
> `io.saola.Notifications1` is now `io.nodetwo.Midgard.Notifications1`, and
> the consumed `io.saola.Capture1` is now `io.nodetwo.Midgard.Capture1`, with
> object paths to match. There is no fallback to the old names. Release and
> install this together with JorDunn/saola-capture#2 and
> JorDunn/saola-panel#27. `org.freedesktop.Notifications` is unchanged.
>
> **2026-09-06 — the theme pin is `saola-theme-v0.15.0`.** That tag closes
> all nine gaps `docs/UPSTREAM-THEME-DEBT.md` recorded against v0.13.0, and
> every local workaround for them is deleted (see that file's "Closed"
> section for the per-gap API and call site). Three behavioral changes come
> with it: the toast **entrance now eases out** rather than travelling and
> fading linearly (§5's own word, encoded upstream as `motion::ease_out`,
> shared by the slide and the fade); the notification centre's **header row
> is `sizes.hit_target_bar` (40) instead of `sizes.list_row` (38)**, per the
> tag's style guide, so the centre is 2 px taller; and the toast stack's
> **redraw cadence is `motion.frame`** rather than a local 32 ms `const`,
> which is why `toast::Toasts::subscription` now takes `&Theme`. Nothing
> else moved — the other six adoptions are the same recipes, called
> upstream instead of copied locally.
>
> **2026-09-06 (later) — bumped again to `saola-theme-v0.15.0`,** closing
> the two follow-up gaps the v0.14.0 adoption itself surfaced:
> `modules/centre.rs::header_row` now builds its band with the tag's
> `widget::bar_row_container(t, content)` instead of a hand-rolled
> `container(...).height(hit_target_bar)`, and the centre's in-group
> rhythm (`group_height`'s per-card gap, and `group_block`'s header-to-card
> spacing) now names `sizes.notification_centre_card_gap` instead of the
> generic `sizes.gap_tight`. **No pixel moved** — both tokens are 4.0 — this
> only gives the in-group gap its own name so a second consumer of the
> centre's shape does not have to guess which generic token it borrowed.
>
> Stage 10 closed out v0.1:
> `docs/REVIEW-v0.1.md` is the review (silent-failure audit, spec-conformance
> pass, packaging review); `docs/UPSTREAM-THEME-DEBT.md` is finalized with a
> ready-to-send message for the still-unreachable `saola-theme` session;
> `README.md` is rewritten end to end (it had drifted all the way back to
> describing the Stage 1 skeleton). The one real defect this stage found:
> `cargo build --release` failed outright — `Cargo.toml`'s `iced` dependency
> never enabled a rendering backend (`wgpu`/`tiny-skia`), which every prior
> stage's debug-only verify command silently absorbed via `iced_renderer`'s
> own `debug_assertions`-gated fallback. Fixed (both features added, dated
> addendum in `Cargo.toml`) — see the review's finding C-1 for the full
> chain of evidence, including why this likely explains (but does not fully
> explain — see the review) the "no pixels" finding below. At that time no
> one had confirmed drawing on a real screen; that happened on 2026-12-25
> (see the entry above).
>
> **Stage 9 done — the control interface finished.**
> `src/modules/centre.rs` is the style guide's notification centre: 460 px
> (`sizes.notification_centre_width`), anchored 72 px from the top and 26 px
> from the right, history grouped by application into collapsible groups
> (the theme's own `widget::group_header`, count chip included), a
> do-not-disturb toggle reflecting manual DND, per-row dismiss and a
> clear-all row. A row is Stage 6's `toast::card_view` at `alpha = 1.0,
> life = None`. Dismissals emit `NotificationClosed(id, 2)`
> (`Store::dismiss_notification`, `Store::clear_all`).
>
> The surface **hugs its content**: `centre_height` is a pure function of
> the grouped model, clamped to §6's `100% - 98px`. Because
> `iced_layershell` 0.19 exposes no output geometry, the daemon **measures**
> that clamp once per process — the first open spawns the centre anchored
> top *and* bottom at zero height (the layer-shell protocol's own "stretch
> me"), reads the configured height off the `Opened` event, and respawns at
> the hug height. See `main.rs`'s `CentreMode` / `CentreClamp`. Resizing is
> unmap-then-respawn, keyed on the mode, and recomputed only at
> open/model-change boundaries.
>
> Everything Stages 5 and 6 shipped is unchanged apart from one fix:
> `Daemon::on_notify` now resyncs **both** surfaces, because a `Notify`
> always lands in history and therefore always changes an open centre's
> height.
>
> **Stage 8 done — the capture bridge and auto-DND.**
> `src/modules/capture_bridge.rs` consumes the four frozen `io.saola.Capture1`
> signals via a bare `zbus::MatchRule` (no proxy) plus a second `MatchRule`
> on `org.freedesktop.DBus`'s `NameOwnerChanged`, both merged in one
> `tokio::select!` loop on a second `Connection::session()` (Stage 5's own
> D-Bus worker owns the first; the two are independent `iced::Subscription`s
> with no shared connection). `CaptureTaken`/`RecordingFinished`/`Error` push
> a native toast (`app_name = "saola-capture"`) through the same
> `Daemon::push_notification` path a bus `Notify` uses, with a real id from
> `Daemon::capture_ids` — a *separate* range (`0x8000_0000` upward) from
> `dbus.rs`'s bus-facing `IdAllocator`, reserved by construction rather than
> shared, so `NotificationClosed` for these is a real id like any other.
> Auto-DND's own state (`Daemon::recording`,
> `modules::capture_bridge::RecordingState`) turns on for
> `RecordingStarted` and off for **either** `RecordingFinished` **or**
> `Error` — a live finding, not PLAN.md's literal words: reading
> `saola-capture::dbus`'s own recording-finalization code shows a failed
> recording emits `Error` *instead of* `RecordingFinished`, never both, so
> treating only `RecordingFinished` as the "off" trigger would leak
> auto-DND on forever after any recording failure. `Daemon::set_recording`
> is the one place `recording_dnd` is written and logged. The
> `NameOwnerChanged` leak guard clears it if capture vanishes mid-recording
> — confirmed live by actually killing the capture process, not only by
> unit test. `store.rs::decode_path_str` (now `pub(crate)`) decodes
> `CaptureTaken`'s thumbnail; `image`'s `webp` feature was added this stage
> because saola-capture's *default* `image-format` is `webp`, not `png` —
> found live, a real gap in the naive "png decoder only" reading of PLAN.md's
> own task prose.
>
> **Stage 9 done — the control interface finished.** All four
> `io.saola.Notifications1` properties are live and emit `PropertiesChanged`.
> `dbus::ControlState` (four plain fields, `NotificationCount`/`DndActive`/
> `DndManual`/`CentreOpen`) sits behind an `Arc<Mutex<_>>` —
> `dbus::SharedControlState` — created in `dbus::serve` and handed back to
> `main.rs` on `Message::BusReady`; `ControlService`'s property getters only
> ever read it, `Daemon::sync_control_state` is the only writer.
> `dbus::ControlState::changed` is the pure diff (unit-tested) that decides
> which properties actually changed since the last write; `dbus::
> sync_control_state` writes the new snapshot then calls the zbus-generated
> `<property>_changed(emitter)` once per changed property, via
> `connection.object_server().interface::<_, ControlService>(path)` (the
> same `InterfaceRef` pattern zbus's own `issue_310` regression test uses —
> `main.rs`'s `update` cannot hold a `SignalEmitter` the way a served method
> does). `NotificationCount` is `Store::history().len()` — the same list the
> centre shows, not the live toast-stack count. `sync_control_state` is
> called from every `update` arm that can change one of the four
> properties, and is a cheap no-op before `BusReady`. `DismissAll` and
> `Dismiss` were changed to call `Store::clear_all`/`dismiss_notification`
> (both toast stack *and* history) rather than `dismiss_toast`/
> `dismiss_all_toasts` (toast-only) — the latter is now gone,
> the former's `Message::Dismiss` scope is a Stage 9 judgment call
> (see the Stage 9 handoff). `io.saola.Notifications1` is documented as a
> FROZEN contract in README.md's Architecture section — method and property
> semantics live there now, not only in PLAN.md.
>
> PLAN.md is the staged build plan
> and its **Context**, **Architecture**, and **Frozen external contracts**
> sections are binding; read them before any implementation work. This file
> summarizes the rules
> that must hold in every stage.

## Commands

```sh
cargo build
cargo build --release                       # required before packaging — see the Stage 10 status note above
cargo test
cargo clippy --all-targets -- -D warnings   # CI gate — warnings are errors
cargo fmt --check                           # CI gate
cargo run --release                         # needs BOTH a Wayland session (niri) and a D-Bus session bus
```

Live-testing anything that maps surfaces happens in a **nested niri**
(`niri` in a window), never Jordan's real session, until the surface is
proven to grab no keyboard. The recipe Stage 5 settled on:

```sh
niri &                                   # nested; its socket appears in its own log
export WAYLAND_DISPLAY=wayland-2         # whatever that log announced
export NIRI_SOCKET=/run/user/1000/niri.wayland-2.<pid>.sock   # for `niri msg`
dbus-run-session -- bash -c '…'          # mako owns org.freedesktop.Notifications on
                                         # the real bus, so the daemon AND notify-send
                                         # must share one disposable bus
                                         # also set MIDGARD_STATE_DIR and MIDGARD_CONFIG_DIR
                                         # to temporary folders, or it uses the real history
niri msg layers                          # the only introspection that lists layer surfaces
grim shot.png                            # composited output of the nested compositor
```

**Known caveat (Stage 5, niri 26.04; partially explained Stage 10):** inside
a nested (winit-backed) niri, an `iced_layershell` `StartMode::Background`
daemon's on-demand surfaces are created, positioned and destroyed correctly —
`niri msg layers` proves it — but never paint a visible frame. Reproduced
identically with saola-capture's own known-good toast. Stage 10 found one
real, sufficient cause for *this crate's own* half of that: every debug
build of this crate, in every stage, had `Cargo.toml`'s `iced` dependency
compiled with no rendering backend at all (`Renderer = ()`, a no-op stub —
see `docs/REVIEW-v0.1.md`'s finding C-1), silently, because
`iced_renderer`'s hard `compile_error!` for that condition is gated behind
`#[cfg(not(debug_assertions))]` and nothing before Stage 10 ever ran a
release build. That is fixed now (`wgpu` + `tiny-skia` added). It does
**not** explain saola-capture's own control test in the same nested session
— that binary's `Cargo.toml` never disabled `iced`'s default renderer
features, so it had a real renderer and was still invisible. Verify surface
**lifecycle** with `niri msg layers` there; visual checks need a real niri
session. Surfaces do draw on one (confirmed by Jordan, 2026-12-25).

## Architecture (binding — PLAN.md's Architecture section is the source)

- **One binary, one process**: `iced_layershell::build_pattern::daemon`
  booting with ZERO surfaces, spawning them on demand (model on
  saola-capture's `src/main.rs`). One tokio runtime shared by iced and
  zbus (`zbus` with `default-features = false, features = ["tokio"]`) —
  never two runtimes. The one exception is the thread `midgard-config`
  watches the config file on (see Conventions). The history thread below is a
  plain thread without a runtime.
- **Two surface roles**, both `Layer::Overlay`, exclusive zone 0, anchored
  Top|Right:
  - `Toasts`: exists only while the stack is non-empty,
    `KeyboardInteractivity::None`, respawn-to-resize on count change
    (capture's `sync_toast_surface` pattern).
  - `Centre`: exists only while open, `KeyboardInteractivity::OnDemand`,
    closes on Escape and focus loss, height hugs content via a pure
    `centre_height(theme, &model)` clamped to `output_height − 98`.
    That clamp is **measured, never assumed** (Stage 7): `iced_layershell`
    0.19 exposes no output geometry, so the first open of each process
    spawns the centre in `CentreMode::Measure` — anchored Top|Bottom|Right,
    zero height, input-transparent, painting nothing — which the layer-shell
    protocol requires the compositor to stretch, and the `Opened` event's
    height *is* `output_height − 98`. It then respawns in `CentreMode::Hug`.
    Never invent a fallback screen height; `CentreClamp::Unavailable` (an
    unclamped, possibly overhanging centre) is the documented answer when a
    compositor will not stretch.
  - **Every model change that touches history must resync the centre**, not
    just the toast stack — a `Notify` lands in history even when DND
    suppresses its toast. `Daemon::on_notify` batches both syncs.
- **D-Bus bridge** (capture's `dbus.rs` shape): served interfaces hold an
  `iced::futures::channel::mpsc::Sender<DaemonEvent>`; a
  `Subscription::run` worker connects, registers the object server, claims
  names, and relays events into `Message`. `try_send` from served methods,
  never `.send().await`. `Notify` answers synchronously, so id allocation
  lives in the service (`AtomicU32`, start 1, skip 0 on wrap) — the UI
  never answers the bus. Signals are emitted from `update` via
  `Task::future` + the interface's `SignalEmitter` once `BusReady`
  delivers the connection.
- **History on disk**: `src/history.rs` has a thread that owns the SQLite
  database; nothing on the UI thread waits for it.
  - The store does no I/O. Each method that changes history notes a
    `store::Change`; `Daemon::update` sends them to the thread after every
    message. A new way to change history must go through `Store`, and then it
    reaches the disk by itself.
  - The database is opened on `Message::BusReady`, which means that the control
    name is ours. A second instance never opens it.
  - An entry is named by its `store::EntryKey`. Bus ids start at 1 on each run,
    so a restored entry has none (`HistoryEntry::bus_id`): no bus id matches
    it, and removing it emits no `NotificationClosed`.
  - Transient notifications are never written. Deleted text is overwritten
    (`secure_delete`, and the write-ahead log is emptied after each removal).
  - `history::UPGRADES` is permanent: only add steps to its end.
  - A failed write is never dropped: `history::Waiting` keeps it, and the
    thread tries again before the next change and once a minute. That is the
    one timer in this crate's own threads, and it runs only while something is
    waiting.
  - Without a usable database, one warning is logged and history stays in
    memory.
  - Tests pass a temporary folder as `history::Place`. Never open the real
    `~/.local/state/midgard`, by hand either: set `MIDGARD_STATE_DIR`.
- **Name claims**: `RequestNameFlags::DoNotQueue` alone, never
  `ReplaceExisting`. `org.freedesktop.Notifications` taken (mako/dunst
  running) → log and keep running; `io.nodetwo.Midgard.Notifications1` taken →
  second instance → exit 0.
- **Frozen external contracts** (PLAN.md section of the same name):
  `org.freedesktop.Notifications` at `/org/freedesktop/Notifications`,
  `io.nodetwo.Midgard.Notifications1` at
  `/io/nodetwo/Midgard/Notifications1` (the saola-panel indicator's contract
  — all properties emit `PropertiesChanged`;
  `contrib/notifications/README.md` is the canonical contract file for
  `io.nodetwo.Midgard.Notifications1`, and README.md's own frozen-contract
  section must agree with it), and the four consumed
  `io.nodetwo.Midgard.Capture1` signals. Never change names or semantics
  without Jordan's sign-off.
- **DND policy**: `effective_dnd = manual || recording`. Critical urgency
  bypasses manual DND (config-gated) but NEVER recording auto-DND — no
  toast is ever burned into a screencast. Suppressed notifications still
  land in history. `recording` turns on for `RecordingStarted` and off for
  **either** `RecordingFinished` or `Error` (a failed recording emits one or
  the other, never both — `modules::capture_bridge`'s module doc comment),
  plus a `NameOwnerChanged` leak guard if `saola-capture` vanishes off the
  bus while it was on.

## Module pattern (binding)

One file per module under `src/modules/`, each exposing a state struct +
`pub enum Message` + `fn view(&self, theme: &Theme) -> Element<'_, Message>`
+ `fn subscription(&self) -> Subscription<Message>`; the outer `Message`
nests each module's enum. The pattern is documented in saola-panel's
`src/modules/mod.rs` — copy its doc comment, don't invent.

## Resilience rules (binding)

- No panics — no `panic!`/`unwrap`/`expect` on any runtime path.
- An absent service renders nothing rather than killing the process.
- Every module maps to a signal, never a poll; nothing ticks without a
  documented exception (the retry in "History on disk" is one).
- Time is always injected, never read inside the store — this is what
  keeps expiry, history age and DND logic unit-testable. `Instant` for
  toast timing; `SystemTime` (`Notification::posted_at`) for history age.
- History has firm limits: at most `history-cap` entries, itself at most
  1,000 (`config::MAX_HISTORY_CAP`), and nothing older than 30 days
  (`store::HISTORY_MAX_AGE`). Age is checked only when a notification is
  added and when the saved history has loaded (no timer). A lower cap saved
  at run time trims at once.

## Design language and the theme-gap protocol (binding)

- **Zero hardcoded colors, sizes, or durations.** Every value comes from
  `libmidgard` (imported as `midgard`), a git dependency **pinned to a release
  tag** (`tag` and `version` move together, never `branch = "main"`), with the
  `live` feature. Style helpers take `Chrome::Shell`. Colors, type and motion
  come from the running `Theme`; layout sizes (`SIZES`) and fixed timings
  (`BEHAVIOUR`) are the same in every theme. No local color or shape
  decision.
- The UI spec is the [Midgard style guide](https://github.com/JorDunn/libmidgard/blob/libmidgard-v2.4.0/design/MIDGARD-STYLE-GUIDE.md)
  at the pinned tag: §5 (layout sizes), §6 (behaviour and motion, including
  notification popups) and §8 (notification card, notification centre). Move
  every link to it with every pin bump; never vendor a copy.
- `live` runs its watcher on its own thread with its own single-thread tokio
  runtime. That is the one exception to the one-runtime rule above; this crate
  still builds no runtime itself.
- **Missing style or token?** Follow the theme-gap protocol, in order:
  1. Record the gap in `docs/UPSTREAM-THEME-DEBT.md` — the file is the
     contract.
  2. Tell Jordan: message an open `libmidgard` session via SendMessage (find
     it with ListAgents), and say so in the PR.
  3. Use the closest existing helper locally in the meantime.
  Verify any "done" claim against the libmidgard repo and its release tag
  before bumping the pin.

## Conventions

- **Teaching notes**: Jordan is newer to Rust — comment the non-obvious
  (async ownership, proxy macros, stream bridging, the layershell respawn
  dance); prefer explicit code over clever abstraction.
- **Config**: the `[notifications]` table of the shared
  `~/.config/midgard/config.toml`, read and followed through
  `midgard-config` (pinned to the same tag as `libmidgard`). `Deserialize`
  is written by hand over a `toml::Table`, never derived: the library treats
  the table as one value, so a derived type would reset every setting on one
  typo. One bad value degrades alone with its own warning; a missing file or
  table gives defaults silently; a broken file gives defaults at start and
  keeps the running settings later. `dnd-default` applies only at start-up.
  `[notifications.apps]` is reserved and ignored. Folder chain:
  `$MIDGARD_CONFIG_DIR` → `$XDG_CONFIG_HOME/midgard` → `~/.config/midgard`,
  then `$XDG_CONFIG_DIRS`. The watcher runs on `midgard-config`'s own
  thread; it is the library's runtime, not one this crate builds.
- **Dependencies**: every non-trivial addition carries a dated survey
  comment in Cargo.toml (alternatives considered, why they lost — read
  capture's Cargo.toml for the voice).
- **Testing**: pure logic unit-tested inline (`#[cfg(test)] mod tests`);
  D-Bus and surface behavior is manual evidence recorded in stage
  handoffs. Never `std::env::set_var` in a test.
- **Releases**: Conventional Commits; release-plz generates the version
  and CHANGELOG.md — never hand-edit either. Tags are
  `vX.Y.Z` (up to 0.2.0: `saola-notifications-vX.Y.Z`). User-facing prose (README, commit
  subjects) is plain English.

## Boundaries (binding)

- Post-v0.1 roadmap, do NOT build now: per-app config rules,
  `saola-notifyctl` CLI, inline reply, media footer, sounds.
- Never run `sudo`; never edit Jordan's niri or user config — print the
  commands and wait.
