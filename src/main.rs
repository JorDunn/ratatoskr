//! `ratatoskr`: the Midgard desktop's freedesktop notification
//! daemon, toast stack and (Stage 7) notification centre — one binary, one
//! process, one runtime.
//!
//! The look and the timing follow the Midgard style guide at the pinned tag:
//! <https://github.com/JorDunn/libmidgard/blob/libmidgard-v2.4.0/design/MIDGARD-STYLE-GUIDE.md>
//!
//! # The process shape (teaching note)
//!
//! This file boots an `iced_layershell::build_pattern::daemon`: a winit-style
//! event loop that owns the process for its whole life and drives every async
//! thing this daemon does through its own `tokio` executor. That is AGENTS.md's
//! "one runtime" rule in practice — nothing here ever constructs a
//! `tokio::Runtime`, and there is no `#[tokio::main]` any more (Stages 2–4 had
//! one; the D-Bus bridge that lived under it is now [`dbus_worker_stream`], an
//! `iced::Subscription`).
//!
//! # Zero surfaces at boot (teaching note)
//!
//! [`Daemon::boot`] maps nothing. A notification daemon spends almost all of
//! its life with nothing on screen, and a layer-shell surface that exists but
//! shows nothing still swallows pointer events across its whole declared area
//! (see [`Daemon::sync_toast_surface`]). The event loop is kept alive with no
//! surfaces by `StartMode::Background` — `layershellev`'s run loop only stops
//! itself when `units.is_empty() && !is_allscreens() && !is_background()`, so
//! the background mode is what makes a surfaceless daemon legal at all. The
//! toast surface is then mapped on the first card and unmapped after the last
//! one leaves.
//!
//! # Where the clock is read
//!
//! Only in this file: [`Daemon::update`] stamps `Instant::now()` on the event
//! it is handling, and [`Daemon::view`] reads it to place each card in its
//! animation. An arriving notification also gets the wall-clock time
//! (`SystemTime::now()`), which only the history's age limit uses. Nothing in
//! `store.rs` or `modules/toast.rs` ever reads either clock — that is what
//! makes the expiry, age and animation math unit-testable (AGENTS.md's
//! Resilience rules).

mod config;
mod dbus;
mod history;
mod modules;
mod store;

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use iced::futures::channel::{mpsc, oneshot};
use iced::futures::{SinkExt, Stream, StreamExt};
use iced::widget::Space;
use iced::{Element, Subscription, Task, window};
use iced_layershell::build_pattern::daemon;
use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer, NewLayerShellSettings};
use iced_layershell::settings::{LayerShellSettings, Settings, StartMode};
use iced_layershell::to_layer_message;
use midgard::live::AppearanceEvent;
use midgard::theme::{BEHAVIOUR, SIZES};
use midgard::{Chrome, Theme};

fn main() -> ExitCode {
    // Answered before anything else starts, so asking for the version never
    // touches the bus or the compositor. `skip(1)` drops the program's own
    // path.
    if wants_version(std::env::args_os().skip(1)) {
        return print_version();
    }

    init_tracing();
    run_daemon()
}

/// Whether the command line asks for the version. The arguments are passed in
/// rather than read here so a test can supply its own. `OsString`, not
/// `String`, because `std::env::args` panics on an argument that is not UTF-8.
fn wants_version(mut args: impl Iterator<Item = OsString>) -> bool {
    args.any(|arg| arg == "--version" || arg == "-V")
}

/// Prints `ratatoskr <version>` on stdout. `writeln!` rather than `println!`,
/// which panics when stdout is closed.
fn print_version() -> ExitCode {
    let line = concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION"));
    match writeln!(std::io::stdout(), "{line}") {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

/// Sets up `tracing-subscriber`'s `fmt` layer on stderr (which systemd
/// already journals per-unit for the packaged
/// `contrib/systemd/midgard-notifications.service`) with `RUST_LOG`-driven
/// verbosity via `env-filter`, defaulting to `"info"` when `RUST_LOG` is
/// unset or invalid. Lifted from `saola-session::main::init_tracing` — same
/// shape, same defaulting rule.
fn init_tracing() {
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    tracing_subscriber::fmt().with_env_filter(filter).init();
}

fn run_daemon() -> ExitCode {
    // The theme the daemon starts with. It follows later changes itself (see
    // `Daemon::on_theme_changed`), but the default font is fixed here for the
    // life of the process: a theme with another font family needs a restart.
    //
    // Teaching note (`Arc`): the theme is shared and read-only, so cloning
    // the `Arc` copies a pointer, not the theme.
    let theme = midgard::live::initial();
    if let Some(error) = boot_theme_error() {
        tracing::warn!(
            error = %error,
            "ratatoskr: the selected theme cannot be used — using the Index theme"
        );
    }
    let default_font = midgard::convert::ui_font(&theme);

    // Read here, once, and handed to the daemon: what was wrong with the file,
    // and a `notifications.toml` that nothing reads any more.
    let config_file = config::ConfigFile::open(None);
    for warning in config_file.startup_report() {
        tracing::warn!("ratatoskr: {warning}");
    }
    if let Some(hint) = config::leftover_file_warning() {
        tracing::warn!("ratatoskr: {hint}");
    }

    let result = daemon(
        move || Daemon::boot(theme.clone(), config_file.clone(), history::Place::User),
        // The app-wide layer-shell namespace, not the program's name. The
        // Midgard naming rule has not settled namespaces yet, so this and the
        // two per-surface ones below keep their old form on purpose.
        "saola-notifications",
        Daemon::update,
        Daemon::view,
    )
    .subscription(Daemon::subscription)
    .theme(Daemon::theme)
    // Transparent app-wide background. Without it iced clears every surface
    // to `to_iced_theme`'s own `background` (the theme's ground) before drawing,
    // so a rounded, fading card would be composited over an opaque
    // rectangle the size of the whole surface instead of over the wallpaper.
    // `saola-capture` found this the hard way with `grim`; copied rather than
    // rediscovered.
    .style(Daemon::style)
    .settings(Settings {
        // `default_font` must live *inside* this literal, never behind a
        // separate `.default_font(..)` builder call before `.settings(..)`:
        // that call's effect is clobbered by the `..Default::default()` in
        // whichever literal lands last, and this one lands last.
        // (`saola-panel::main`'s comment on the same field ordering.)
        default_font,
        layer_settings: LayerShellSettings {
            // None of these matter for a `Background`-mode surface — it is a
            // bare `wl_surface` with no shell role at all, so there is no
            // anchor to stick to and nothing to grab focus. They are spelled
            // out rather than left to `..Default::default()` so a future
            // change here cannot quietly inherit a value nobody chose.
            anchor: Anchor::empty(),
            layer: Layer::Background,
            exclusive_zone: 0,
            size: None,
            margin: (0, 0, 0, 0),
            keyboard_interactivity: KeyboardInteractivity::None,
            events_transparent: true,
            // The one field that matters: see this module's doc comment on
            // why zero-surface boot needs `Background`.
            start_mode: StartMode::Background,
        },
        ..Default::default()
    })
    .run();

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "ratatoskr: the daemon event loop failed");
            ExitCode::FAILURE
        }
    }
}

/// Why the selected theme was refused at start-up, if it was.
///
/// `midgard::live::initial` falls back to Index without saying why, and the
/// subscription does not repeat an error that was already there when it
/// started, so without this second look a broken theme file would be silent
/// until its next save. The settings portal is skipped: it decides light or
/// dark, not whether a file can be read.
fn boot_theme_error() -> Option<midgard::theme::ThemeError> {
    let options = midgard::live::WatchOptions {
        portal: false,
        ..Default::default()
    };
    midgard::live::current(&options).error
}

// ---------------------------------------------------------------------
// Surfaces
// ---------------------------------------------------------------------

/// Registry of live layer-shell surfaces, keyed by iced's `window::Id`, and
/// what each one is for — the shape `saola-panel::main::SurfaceRole`
/// established and AGENTS.md's Architecture section fixes at two roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SurfaceRole {
    /// The toast stack (`modules::toast`). Mapped by
    /// [`Daemon::sync_toast_surface`] on the first card, resized by
    /// unmap-then-respawn whenever the stack's declared height changes, and
    /// unmapped once the last card leaves.
    Toasts,
    /// The notification centre (`modules::centre`). Mapped by
    /// [`Daemon::sync_centre_surface`] while [`modules::centre::Centre`] says
    /// it is open, resized by the same unmap-then-respawn dance the toast
    /// surface uses, and unmapped the moment it closes.
    Centre,
}

/// How the centre surface is currently asking to be sized.
///
/// # Why a hug-height surface needs a measuring mode at all (teaching note)
///
/// Style guide §8 caps the centre at `100% - 98px` — the output's
/// height, less `sizes.popover_top` (72) above it and
/// `sizes.shell_edge_gap` (26) below. `iced_layershell` 0.19 gives an
/// application no way to *ask* how tall the output is: there is no output
/// event, and the size a surface reports back is the size it was given.
///
/// So the daemon measures it, once, using the layer-shell protocol's own
/// rule: a surface anchored to two **opposite** edges with a size of zero in
/// that dimension is stretched by the compositor to fill the space between
/// its margins. [`CentreMode::Measure`] is exactly that surface — anchored
/// top *and* bottom, zero height, input-transparent and painting nothing —
/// and the size the compositor configures it at *is* `output_height − 98`,
/// straight from the compositor rather than from a constant in this file.
/// [`Daemon::update`] records it as [`CentreClamp::Measured`] and immediately
/// re-syncs, which respawns the surface in [`CentreMode::Hug`] at the height
/// the content actually wants. Every later open goes straight to `Hug`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CentreMode {
    /// Anchored Top|Bottom|Right at zero height: one frame of "compositor,
    /// how much room is there?".
    Measure,
    /// Anchored Top|Right at exactly this many logical pixels — the content's
    /// own height, clamped (see [`modules::centre::surface_height`]).
    Hug(u32),
}

/// The centre surface the daemon currently has mapped, and what it was asked
/// for. Kept as one value so the two can never drift apart.
#[derive(Debug, Clone, Copy)]
struct CentreSurface {
    id: window::Id,
    mode: CentreMode,
}

/// What the daemon knows about §8's `100% - 98px` clamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CentreClamp {
    /// Not measured yet — the next centre open runs in
    /// [`CentreMode::Measure`] first.
    Unknown,
    /// The compositor stretched a [`CentreMode::Measure`] surface to this
    /// many logical pixels: `output_height − sizes.popover_top −
    /// sizes.shell_edge_gap`, which is §8's clamp exactly.
    Measured(u32),
    /// The measuring surface came back with a useless height (zero), so this
    /// compositor will not answer the question. The centre falls back to its
    /// unclamped hug height from then on: content past the screen bottom is
    /// unreachable, which is a degradation rather than a failure, and it is
    /// logged once. No constant is invented to stand in for the real
    /// height — guessing one would be worse than the honest overhang.
    Unavailable,
}

/// The toast surface's layer-shell settings, sized for the stack's current
/// declared height (`modules::toast::stack_height`).
///
/// Geometry is §5's, taken from tokens: `sizes.notification_card_width`
/// wide, `sizes.popover_top` below the screen top (the same offset
/// saola-panel's popovers use, so a toast never collides with the panel) and
/// `sizes.shell_edge_gap` (26 px) in from the right edge.
///
/// `exclusive_zone: 0` reserves nothing but still lets the compositor keep
/// the surface clear of anyone else's reserved strip.
/// `KeyboardInteractivity::None` is binding (AGENTS.md): a toast must never
/// take the keyboard. `events_transparent: false` is the opposite — the card
/// has to receive hover and clicks — which is precisely why the surface is
/// resized to fit its content; see [`Daemon::sync_toast_surface`].
fn toast_surface_settings(theme: &Theme, height: u32) -> NewLayerShellSettings {
    NewLayerShellSettings {
        anchor: Anchor::Top | Anchor::Right,
        layer: Layer::Overlay,
        size: Some((theme.sizes.notification_card_width.round() as u32, height)),
        margin: Some((
            theme.sizes.popover_top.round() as i32,
            theme.sizes.shell_edge_gap.round() as i32,
            0,
            0,
        )),
        exclusive_zone: Some(0),
        keyboard_interactivity: KeyboardInteractivity::None,
        events_transparent: false,
        // Named so `niri msg layers` can tell this surface apart during a
        // live check — the only introspection command that lists layer-shell
        // surfaces at all.
        namespace: Some("saola-notifications-toasts".to_string()),
        ..Default::default()
    }
}

/// The centre surface's layer-shell settings for one [`CentreMode`].
///
/// Geometry is §8's "Notification centre", every number a token:
/// `sizes.notification_centre_width` (460) wide, `sizes.popover_top` (72)
/// below the screen top, `sizes.shell_edge_gap` (26) in from the right
/// edge — the same screen-edge inset the toast surface uses.
///
/// `KeyboardInteractivity::OnDemand` is binding for the `Hug` surface
/// (AGENTS.md / PLAN.md Stage 7): the centre may take the keyboard when the
/// user reaches for it, which is what makes Escape reach this process at all.
/// The `Measure` surface takes `None` — it exists for a frame, paints
/// nothing, and must not steal focus on its way past — and is
/// `events_transparent`, so the full-height strip it occupies swallows no
/// pointer input while it is up.
fn centre_surface_settings(theme: &Theme, mode: CentreMode) -> NewLayerShellSettings {
    let width = theme.sizes.notification_centre_width.round() as u32;
    let top = theme.sizes.popover_top.round() as i32;
    let edge = theme.sizes.shell_edge_gap.round() as i32;
    // Named so `niri msg layers` can tell this surface from the toast stack
    // during a live check.
    let namespace = Some("saola-notifications-centre".to_string());

    match mode {
        CentreMode::Measure => NewLayerShellSettings {
            // Top *and* bottom: the anchor pair is what makes the zero height
            // below mean "stretch me" rather than "give me nothing".
            anchor: Anchor::Top | Anchor::Bottom | Anchor::Right,
            layer: Layer::Overlay,
            size: Some((width, 0)),
            margin: Some((top, edge, edge, 0)),
            exclusive_zone: Some(0),
            keyboard_interactivity: KeyboardInteractivity::None,
            events_transparent: true,
            namespace,
            ..Default::default()
        },
        CentreMode::Hug(height) => NewLayerShellSettings {
            anchor: Anchor::Top | Anchor::Right,
            layer: Layer::Overlay,
            size: Some((width, height)),
            margin: Some((top, edge, 0, 0)),
            exclusive_zone: Some(0),
            keyboard_interactivity: KeyboardInteractivity::OnDemand,
            events_transparent: false,
            namespace,
            ..Default::default()
        },
    }
}

// ---------------------------------------------------------------------
// The daemon
// ---------------------------------------------------------------------

/// The daemon's whole state.
#[derive(Debug)]
struct Daemon {
    /// The live Midgard theme. Replaced only by
    /// [`Daemon::on_theme_changed`].
    theme: Arc<Theme>,
    /// The `[notifications]` settings in force.
    config: config::NotificationsConfig,
    /// The warnings the last good reading of the table gave, so that only new
    /// ones are logged.
    config_warnings: Vec<String>,
    /// The file the settings came from — held so `subscription` can watch it.
    config_file: config::ConfigFile,
    /// The theme-and-config values `store.rs` needs, resolved once at boot.
    /// `history_cap` is refreshed on a config reload, and the whole value is
    /// rebuilt when the theme changes.
    limits: store::Limits,
    /// The notification model: toast stack, capped history, collapsed groups.
    store: store::Store,
    /// Where the saved history is.
    history_place: history::Place,
    /// The thread that keeps history on disk. `None` until `BusReady`: a
    /// second instance exits without that message, so it never opens the
    /// database.
    history: Option<history::History>,
    /// The toast surface's own view state (which card the pointer is in).
    toasts: modules::toast::Toasts,
    /// The notification centre's own view state — whether it is open, and
    /// nothing else. **Stage 9's `CentreOpen` property reads
    /// `self.centre.is_open()`**; every place that changes it is in this file
    /// (the three `*Centre` arms) or in `modules::centre::Centre::update`
    /// (Escape and focus loss), so those are the sites to emit
    /// `PropertiesChanged` from.
    centre: modules::centre::Centre,
    windows: HashMap<window::Id, SurfaceRole>,
    /// The toast surface's Id, while one is mapped.
    toast_surface: Option<window::Id>,
    /// The declared height the *currently mapped* toast surface was spawned
    /// for. Compared against the stack's current height on every sync, so a
    /// card arriving or leaving is noticed even though the surface's own Id
    /// does not change on its own. See [`Daemon::sync_toast_surface`].
    toast_surface_height: u32,
    /// The centre surface, while one is mapped, and what it was spawned for.
    /// See [`Daemon::sync_centre_surface`].
    centre_surface: Option<CentreSurface>,
    /// What the daemon knows about §8's `100% - 98px` clamp — measured once,
    /// from the compositor. See [`CentreClamp`].
    centre_clamp: CentreClamp,
    /// The session-bus connection, once [`dbus_worker_stream`] has one. Held
    /// so `update` can emit signals through it (see [`Daemon::emit_closed`]);
    /// `None` until `BusReady` arrives, and every emitter degrades to a
    /// logged warning rather than a panic in that window.
    connection: Option<zbus::Connection>,
    /// The live snapshot behind `io.nodetwo.Midgard.Notifications1`'s four
    /// properties (Stage 9) — the same `Arc` [`dbus::ControlService`]'s
    /// property getters read. `None` until `BusReady` arrives (same window as
    /// [`Self::connection`]); [`Self::sync_control_state`] is a no-op until
    /// both are `Some`.
    control_state: Option<dbus::SharedControlState>,
    /// Manual do-not-disturb (`io.nodetwo.Midgard.Notifications1.SetDnd`),
    /// seeded from the `dnd-default` setting.
    dnd_manual: bool,
    /// Auto-DND while saola-capture is recording. `effective_dnd = manual
    /// || recording` (AGENTS.md), and critical urgency bypasses the manual
    /// half only, never this one. **Source of truth is [`Self::recording`]
    /// below** (Stage 8) — this bool is what `store.rs`'s DND policy
    /// actually reads, kept as its own field (rather than recomputed from
    /// `recording` on every read) purely so `Self::set_recording` has one
    /// place to notice "did this actually change" for its log line.
    recording_dnd: bool,
    /// Auto-DND's own state machine (Stage 8) — see
    /// `modules::capture_bridge::RecordingState`'s doc comment. Written
    /// only from [`Self::set_recording`], driven by
    /// `Message::CaptureBridge`'s `RecordingStarted`/`RecordingFinished`/
    /// `Error`/`CaptureVanished` arms (`Self::on_capture_bridge`).
    recording: modules::capture_bridge::RecordingState,
    /// Ids for capture-native toasts (Stage 8) — a separate range from
    /// `dbus.rs`'s bus-facing `IdAllocator`; see
    /// `modules::capture_bridge::NativeIdAllocator`'s doc comment for why.
    capture_ids: modules::capture_bridge::NativeIdAllocator,
}

impl Daemon {
    /// The boot closure: resolve limits, map **nothing**.
    fn boot(
        theme: Arc<Theme>,
        config_file: config::ConfigFile,
        history_place: history::Place,
    ) -> (Self, Task<Message>) {
        let config = config_file.settings().config;
        let config_warnings = config_file.settings().warnings.clone();
        tracing::info!(
            dnd_default = config.dnd_default,
            history_cap = config.history_cap,
            critical_bypasses_dnd = config.critical_bypasses_dnd,
            "ratatoskr: resolved the [notifications] settings"
        );

        let limits = limits_from(&theme, &config);
        let mut store = store::Store::new();
        // `history-cap = 0` also deletes what earlier runs saved. Any other
        // cap is applied when those entries have loaded.
        store.trim_history(config.history_cap);
        let daemon = Self {
            dnd_manual: config.dnd_default,
            theme,
            config,
            config_warnings,
            config_file,
            limits,
            store,
            history_place,
            history: None,
            toasts: modules::toast::Toasts::default(),
            centre: modules::centre::Centre::default(),
            windows: HashMap::new(),
            toast_surface: None,
            toast_surface_height: 0,
            centre_surface: None,
            centre_clamp: CentreClamp::Unknown,
            connection: None,
            control_state: None,
            recording_dnd: false,
            recording: modules::capture_bridge::RecordingState::default(),
            capture_ids: modules::capture_bridge::NativeIdAllocator::default(),
        };

        (daemon, Task::none())
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.handle(message);
        self.save_history();
        task
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Shutdown(reason) => {
                reason.log();
                // `iced::exit()` produces `Action::Exit`, which
                // `iced_layershell`'s event loop turns into
                // `ReturnData::RequestExit`; `run_daemon`'s `.run()` then
                // returns `Ok(())` and the process exits 0. That is the
                // "second instance exits cleanly" posture AGENTS.md fixes,
                // and it is why nothing in this crate calls
                // `std::process::exit` from inside a stream any more (Stage
                // 3's `dbus::run` did; it is gone).
                iced::exit()
            }

            Message::BusReady(connection, control_state) => {
                self.connection = Some(connection);
                self.control_state = Some(control_state);
                // Seeds the fresh snapshot with whatever this daemon's
                // state already is at this point (e.g. `dnd-default`)
                // — the first `get-property` a
                // caller makes must not see stale zeroes.
                let sync = self.sync_control_state();
                // This message means that the control name is ours, so this is
                // the only process that uses the database.
                let load = match self.open_history() {
                    // An error means that there is no usable database. The
                    // thread has logged why.
                    Some(rows) => Task::perform(rows, |rows| {
                        Message::HistoryLoaded(rows.unwrap_or_default())
                    }),
                    None => Task::none(),
                };
                Task::batch([sync, load])
            }

            Message::HistoryLoaded(rows) => self.on_history_loaded(rows),

            Message::Notify(request) => self.on_notify(request),

            Message::CaptureBridge(event) => self.on_capture_bridge(event),

            // `dbus.rs`'s `close_notification` has already emitted
            // `NotificationClosed(id, 3)` itself — the one reason a method
            // call is always entitled to claim. All that is left here is to
            // take the card off the screen; `store.rs` never touches D-Bus,
            // so nothing does this automatically.
            Message::CloseNotification(id) => {
                self.store.dismiss_toast(id);
                self.sync_toast_surface()
            }

            // `io.nodetwo.Midgard.Notifications1.Dismiss(id)` — the control
            // interface's own dismiss, not a toast card's click-dismiss
            // (that's `modules::toast::Message`, which calls
            // `dismiss_toast` directly). "I am done with this
            // notification" from outside the process means everywhere,
            // the same as the centre's own per-item dismiss — an unknown
            // id is a silent no-op, no bus error (PLAN.md Stage 9).
            Message::Dismiss(id) => {
                if self.store.dismiss_notification(id) {
                    let emit = self.emit_closed(&[id], store::CloseReason::UserDismissed);
                    Task::batch([
                        emit,
                        self.sync_toast_surface(),
                        self.sync_centre_surface(),
                        self.sync_control_state(),
                    ])
                } else {
                    Task::none()
                }
            }

            // `io.nodetwo.Midgard.Notifications1.DismissAll()` — PLAN.md Stage
            // 9's design guidance: "closes every toast and history entry, one
            // NotificationClosed(id, 2) per notification". `store::clear_all`
            // is the same call the centre's own clear-all row makes — this is
            // not a toast-only dismissal (`dismiss_toast` is that).
            Message::DismissAll => {
                let ids = self.store.clear_all();
                // No ids does not mean that nothing changed: entries from
                // earlier runs go too, and are owed no signal.
                let emit = if ids.is_empty() {
                    Task::none()
                } else {
                    self.emit_closed(&ids, store::CloseReason::UserDismissed)
                };
                Task::batch([
                    emit,
                    self.sync_toast_surface(),
                    self.sync_centre_surface(),
                    self.sync_control_state(),
                ])
            }

            Message::SetDnd(manual) => {
                self.set_dnd(manual);
                self.sync_control_state()
            }

            Message::ToggleCentre => {
                self.centre.toggle();
                Task::batch([self.sync_centre_surface(), self.sync_control_state()])
            }

            Message::OpenCentre => {
                self.centre.set_open(true);
                Task::batch([self.sync_centre_surface(), self.sync_control_state()])
            }

            Message::CloseCentre => {
                self.centre.set_open(false);
                Task::batch([self.sync_centre_surface(), self.sync_control_state()])
            }

            Message::Centre(inner) => {
                let surface = self.centre_surface.map(|surface| surface.id);
                let action = self.centre.update(inner, &mut self.store, surface);
                let emit = match action {
                    modules::centre::Action::None | modules::centre::Action::Close => Task::none(),
                    // §8 dismissals from the centre are always
                    // user-dismissals: reason 2.
                    modules::centre::Action::Closed(ids) => {
                        self.emit_closed(&ids, store::CloseReason::UserDismissed)
                    }
                    modules::centre::Action::Invoked { id, key, closed } => {
                        let invoked = self.emit_action_invoked(id, key);
                        if closed {
                            let dismissed =
                                self.emit_closed(&[id], store::CloseReason::UserDismissed);
                            Task::batch([invoked, dismissed])
                        } else {
                            invoked
                        }
                    }
                    modules::centre::Action::Dnd(manual) => {
                        self.set_dnd(manual);
                        Task::none()
                    }
                };
                // Both surfaces: a dismissal or a clear-all in the centre can
                // take a card off the toast stack as well, and every one of
                // these messages can change the centre's own height.
                // `sync_control_state` covers every possible control-state
                // change this arm can produce: `NotificationCount` (a
                // dismissal or clear-all), `CentreOpen` (Escape/focus-loss
                // close), and `DndManual`/`DndActive` (the centre's own DND
                // toggle).
                Task::batch([
                    emit,
                    self.sync_toast_surface(),
                    self.sync_centre_surface(),
                    self.sync_control_state(),
                ])
            }

            // The compositor answered the measuring surface (see
            // [`CentreMode::Measure`]). Nothing else in this daemon cares
            // what size a surface was configured at — every other surface was
            // spawned at a size this file chose.
            Message::SurfaceSized(id, height) => self.on_surface_sized(id, height),

            Message::Toast(inner) => {
                let now = Instant::now();
                let action = self
                    .toasts
                    .update(inner, &mut self.store, &self.limits, now);
                let emit = match action {
                    modules::toast::Action::None => Task::none(),
                    modules::toast::Action::Closed { ids, reason } => {
                        self.emit_closed(&ids, reason)
                    }
                    // Stage 6: `ActionInvoked` is unconditional; the store
                    // has already decided (and, if `closed`, already
                    // applied) whether the toast also comes off screen —
                    // `Toasts::update`'s own `invoke` helper called
                    // `store::invoke_action_policy` before returning this.
                    modules::toast::Action::Invoked { id, key, closed } => {
                        let invoked = self.emit_action_invoked(id, key);
                        if closed {
                            let dismissed =
                                self.emit_closed(&[id], store::CloseReason::UserDismissed);
                            Task::batch([invoked, dismissed])
                        } else {
                            invoked
                        }
                    }
                };
                Task::batch([emit, self.sync_toast_surface()])
            }

            Message::Appearance(AppearanceEvent::Changed(theme)) => self.on_theme_changed(theme),

            Message::Appearance(AppearanceEvent::Rejected { error, .. }) => {
                tracing::warn!(
                    error = %error,
                    "ratatoskr: the selected theme cannot be used — keeping the current one"
                );
                Task::none()
            }

            Message::Config(midgard_config::Event::Changed(settings)) => {
                self.on_settings_changed(settings)
            }

            // A broken edit, or a file that can no longer be followed: the
            // running settings stay. The library does not repeat an error.
            Message::Config(midgard_config::Event::Error(error)) => {
                tracing::warn!(
                    "ratatoskr: {}",
                    config::refused_file_warning(&error, "keeping the current settings")
                );
                Task::none()
            }

            // The variants `#[to_layer_message(multi)]` injects
            // (`NewLayerShell`, `RemoveWindow`, `SizeChange`, …) are handled
            // by the runtime itself and never reach here — the same catch-all
            // `saola-panel::main::Panel::update` ends with, for the same
            // reason.
            _ => Task::none(),
        }
    }

    /// Starts the history thread. The receiver gets what earlier runs saved.
    /// `None` if the thread is already there.
    fn open_history(&mut self) -> Option<oneshot::Receiver<store::SavedRows>> {
        if self.history.is_some() {
            return None;
        }
        let (history, rows) = history::History::start(self.history_place.clone());
        self.history = Some(history);
        Some(rows)
    }

    /// Passes on what the last message changed in history. In one place, after
    /// every message, so that no path can forget it. Before the thread runs,
    /// the store keeps the changes.
    fn save_history(&mut self) {
        if let Some(history) = &self.history {
            for change in self.store.take_changes() {
                history.send(change);
            }
        }
    }

    /// The entries of earlier runs have been read from disk.
    fn on_history_loaded(&mut self, rows: store::SavedRows) -> Task<Message> {
        self.store
            .restore(rows, SystemTime::now(), self.limits.history_cap);
        tracing::info!(
            entries = self.store.history().len(),
            "ratatoskr: history loaded"
        );
        Task::batch([self.sync_centre_surface(), self.sync_control_state()])
    }

    /// The `[notifications]` table changed while the daemon runs.
    ///
    /// `dnd-default` is deliberately *not* re-applied: it seeds manual DND at
    /// start-up, and silently flipping the user's live DND state because they
    /// edited the file would be a surprise. A lower `history-cap` trims history
    /// at once, so an open centre and `NotificationCount` follow. No
    /// `NotificationClosed` is sent for a trimmed entry, the same as when a new
    /// notification pushes one out.
    fn on_settings_changed(&mut self, settings: config::Settings) -> Task<Message> {
        for warning in config::new_warnings(&self.config_warnings, &settings.warnings) {
            tracing::warn!("ratatoskr: {warning}");
        }
        self.config_warnings = settings.warnings;

        let config = settings.config;
        tracing::info!(
            history_cap = config.history_cap,
            critical_bypasses_dnd = config.critical_bypasses_dnd,
            "ratatoskr: settings reloaded"
        );
        self.limits.history_cap = config.history_cap;
        self.config = config;
        self.store.trim_history(config.history_cap);
        // Both are no-ops when nothing was trimmed.
        Task::batch([self.sync_centre_surface(), self.sync_control_state()])
    }

    /// The Midgard theme or the light/dark mode changed. Text sizes and
    /// motion come from the theme, so the store's limits and both surfaces'
    /// declared heights have to follow. Colors need nothing: the next `view`
    /// reads the new theme.
    fn on_theme_changed(&mut self, theme: Arc<Theme>) -> Task<Message> {
        // The watcher's first event usually repeats the theme the daemon
        // already has.
        if theme == self.theme {
            return Task::none();
        }
        tracing::info!(
            theme = %theme.id,
            mode = ?theme.mode,
            "ratatoskr: theme changed"
        );
        self.theme = theme;
        self.limits = limits_from(&self.theme, &self.config);
        Task::batch([self.sync_toast_surface(), self.sync_centre_surface()])
    }

    /// One `Notify` call, all the way from parsed request to a card on
    /// screen. The exact call sequence Stage 4's handoff specifies —
    /// [`Self::push_notification`] is the shared tail Stage 8's capture
    /// bridge also joins.
    fn on_notify(&mut self, request: NotifyRequest) -> Task<Message> {
        let now = Instant::now();
        let replaces_id = request.replaces_id;
        let notification = request.into_notification(SystemTime::now());
        self.push_notification(notification, replaces_id, now)
    }

    /// One `io.nodetwo.Midgard.Capture1` event, fully handled: any auto-DND
    /// transition is applied *first* (via [`Self::set_recording`]), then a
    /// native toast is pushed if the event carries one — matching PLAN.md
    /// Stage 8's ordering guarantee ("the recording-finished toast shows
    /// after DND lifts"). See `modules::capture_bridge`'s module doc
    /// comment for why `Error` folds into the same "recording ended"
    /// transition as `RecordingFinished`.
    fn on_capture_bridge(&mut self, event: modules::capture_bridge::Message) -> Task<Message> {
        use modules::capture_bridge::Message as CaptureEvent;

        match event {
            CaptureEvent::RecordingStarted { kind } => {
                let state = self.recording.on_started();
                self.set_recording(state, Some(&kind));
                self.sync_control_state()
            }
            CaptureEvent::RecordingFinished { path } => {
                let state = self.recording.on_finished();
                self.set_recording(state, None);
                let toast = modules::capture_bridge::recording_toast(&path);
                self.push_capture_toast(toast)
            }
            CaptureEvent::CaptureTaken { path, image } => {
                let toast = modules::capture_bridge::screenshot_toast(&path, image);
                self.push_capture_toast(toast)
            }
            CaptureEvent::Error { message } => {
                let state = self.recording.on_finished();
                self.set_recording(state, None);
                let toast = modules::capture_bridge::error_toast(&message);
                self.push_capture_toast(toast)
            }
            CaptureEvent::CaptureVanished => {
                let (state, leaked) = self.recording.on_vanished();
                self.set_recording(state, None);
                if leaked {
                    tracing::warn!(
                        "ratatoskr: saola-capture vanished from the bus while a \
                         recording was active — the auto-DND leak guard cleared it"
                    );
                }
                self.sync_control_state()
            }
        }
    }

    /// The one place [`Self::recording`]/[`Self::recording_dnd`] are
    /// written. `kind` is `Some` only for a `RecordingStarted` transition
    /// (purely for the log line below; nothing branches on it) and `None`
    /// for every other caller. A no-op (no log line) when the transition
    /// doesn't actually change whether auto-DND is active — `on_finished`/
    /// `on_vanished` are both idempotent by design (see
    /// `modules::capture_bridge::RecordingState`'s doc comment), and a
    /// no-op log line every time one of those fires on an already-idle
    /// state would be noise, not signal.
    fn set_recording(
        &mut self,
        state: modules::capture_bridge::RecordingState,
        kind: Option<&str>,
    ) {
        self.recording = state;
        let recording = state.is_active();
        if recording == self.recording_dnd {
            return;
        }
        self.recording_dnd = recording;
        tracing::info!(
            recording,
            ?kind,
            effective = store::effective_dnd(self.dnd_manual, recording),
            "ratatoskr: auto-DND (recording) changed"
        );
    }

    /// Builds and pushes one capture-native toast through the same `Store`
    /// path a bus `Notify` uses ([`Self::push_notification`]), with an id
    /// from [`Self::capture_ids`] rather than `dbus.rs`'s bus-facing
    /// allocator — see `modules::capture_bridge::NativeIdAllocator`'s doc
    /// comment for why the two are separate. `replaces_id` is always `0`:
    /// every capture-native event (a screenshot, a saved recording, a
    /// failure) is its own fresh notification, never an update to a
    /// previous one.
    fn push_capture_toast(&mut self, toast: modules::capture_bridge::NativeToast) -> Task<Message> {
        let now = Instant::now();
        let id = self.capture_ids.allocate();
        let notification = store::Notification {
            id,
            app_name: modules::capture_bridge::APP_NAME.to_string(),
            app_icon: String::new(),
            summary: toast.summary,
            body: toast.body,
            actions: Vec::new(),
            urgency: store::Urgency::Normal,
            image: toast.image,
            expire_timeout: -1,
            transient: false,
            resident: false,
            posted_at: SystemTime::now(),
        };
        self.push_notification(notification, 0, now)
    }

    /// Applies one already-built [`store::Notification`] to the store and
    /// syncs both surfaces — the shared tail [`Self::on_notify`] (a bus
    /// `Notify`) and [`Self::push_capture_toast`] (a capture-native toast,
    /// Stage 8) both join. Allocating `id` and stamping `posted_at` are
    /// each caller's own job (a bus id comes from `dbus.rs`'s allocator
    /// inside the D-Bus worker; a capture-native id from
    /// [`Self::capture_ids`]) — this method only knows what to do once a
    /// fully-formed notification exists.
    fn push_notification(
        &mut self,
        notification: store::Notification,
        replaces_id: u32,
        now: Instant,
    ) -> Task<Message> {
        let suppress = store::should_suppress_toast(
            notification.urgency,
            self.dnd_manual,
            self.recording_dnd,
            self.config.critical_bypasses_dnd,
        );
        // Captured before the move below — Stage 6 evidence (`busctl … Notify`
        // with an `actions` array) reads this count off the log rather than
        // off a pixel, since a pill can't be aimed at in the nested-niri
        // environment this daemon's manual testing runs in (see the Stage 5
        // handoff's "pixels" section).
        let action_count = notification.actions.len();
        let effect = self
            .store
            .notify(notification, replaces_id, suppress, now, &self.limits);

        tracing::debug!(
            ?effect,
            suppress,
            action_count,
            "ratatoskr: notification stored"
        );

        // Style guide §6: a replaced card "resets the clock" — and a reset
        // stopwatch is a *running* one. If the pointer is sitting still on
        // that card, no further `Hovered` will ever arrive (the pointer did
        // not move, so it never re-entered anything), so the card would
        // silently resume counting down under a hovering pointer. Re-pausing
        // whatever the pointer is on closes that hole; `pause_toast` is a
        // no-op for an id that is not on screen or is already paused.
        if let Some(hovered) = self.toasts.hovered() {
            self.store.pause_toast(hovered, now);
        }

        // Both surfaces. A push always lands in history — even one
        // suppressed by do-not-disturb, which touches the toast stack not at
        // all — so an open centre has just grown a row and needs to be
        // respawned a card taller. A changed setting, a changed theme and
        // the end of the history load can also change the centre's height
        // without the user touching it; each of those syncs it too.
        // `NotificationCount` (history length) grows only here and when
        // history has loaded. `sync_control_state` picks that up, and (via
        // `on_capture_bridge` calling `set_recording` before a capture-native
        // toast reaches this function) any `DndActive` change that happened
        // in the same event is folded into the same emission.
        Task::batch([
            self.sync_toast_surface(),
            self.sync_centre_surface(),
            self.sync_control_state(),
        ])
    }

    /// Every `id` here is one this daemon spawned itself (registered
    /// synchronously in [`Self::spawn_surface`]) or the surfaceless
    /// `Background` boot surface from `run_daemon`'s `Settings`, which is
    /// never registered and falls through to the empty arm.
    fn view(&self, id: window::Id) -> Element<'_, Message> {
        match self.windows.get(&id) {
            Some(SurfaceRole::Toasts) => self
                .toasts
                .view(&self.theme, &self.store, Instant::now())
                .map(Message::Toast),
            Some(SurfaceRole::Centre) => {
                // A measuring surface paints nothing on purpose: it exists
                // only to be told how tall it was allowed to be, and it
                // covers most of the screen's right edge while it does.
                if matches!(
                    self.centre_surface,
                    Some(CentreSurface {
                        mode: CentreMode::Measure,
                        ..
                    })
                ) {
                    return Space::new().into();
                }
                self.centre
                    .view(&self.theme, &self.store, self.dnd_manual)
                    .map(Message::Centre)
            }
            None => Space::new().into(),
        }
    }

    /// Independent workers, batched: the D-Bus bridge, the toast stack's
    /// gated animation tick, and the `config.toml` watcher.
    fn subscription(&self) -> Subscription<Message> {
        let config = self.config_file.subscription().map(Message::Config);

        // Only while a measuring surface is actually up. Gating it here means
        // the daemon can never learn a clamp off a `Hug` surface — whose
        // configured height is simply the height this file asked for, and
        // recording *that* as the clamp would freeze the centre at whatever
        // it happened to be the first time it opened.
        let surface_size = if matches!(
            self.centre_surface,
            Some(CentreSurface {
                mode: CentreMode::Measure,
                ..
            })
        ) {
            iced::event::listen_with(|event, _status, id| match event {
                iced::Event::Window(window::Event::Opened { size, .. })
                | iced::Event::Window(window::Event::Resized(size)) => Some(Message::SurfaceSized(
                    id,
                    size.height.round().max(0.0) as u32,
                )),
                _ => None,
            })
        } else {
            Subscription::none()
        };

        Subscription::batch([
            Subscription::run(dbus_worker_stream),
            modules::capture_bridge::subscription().map(Message::CaptureBridge),
            self.toasts.subscription(&self.store).map(Message::Toast),
            self.centre.subscription().map(Message::Centre),
            midgard::live::subscription().map(Message::Appearance),
            surface_size,
            config,
        ])
    }

    /// One `Theme` for every surface — no per-surface palette.
    fn theme(&self, _id: window::Id) -> iced::Theme {
        midgard::to_iced_theme(&self.theme, Chrome::Shell)
    }

    /// See `run_daemon`'s `.style(..)` comment: this must be transparent.
    fn style(&self, theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style {
            background_color: iced::Color::TRANSPARENT,
            ..iced::theme::default(theme)
        }
    }

    /// Ask the compositor for a new layer-shell surface in `role`, and record
    /// the role against the Id that surface will have.
    ///
    /// # How the daemon learns a spawned surface's Id (teaching note)
    ///
    /// It does not learn it — it chooses it. `Message::layershell_open` is
    /// one of the constructors `#[to_layer_message(multi)]` generates; it
    /// calls `window::Id::unique()` itself and hands back that Id alongside a
    /// `Task` that asks the runtime for the surface. Because the Id exists
    /// before the surface does, the role is recorded in the very same
    /// `update` call that requests it — there is no window in which `view`
    /// could be called with an Id this registry cannot classify.
    fn spawn_surface(
        &mut self,
        role: SurfaceRole,
        settings: NewLayerShellSettings,
    ) -> (window::Id, Task<Message>) {
        let (id, task) = Message::layershell_open(settings);
        self.windows.insert(id, role);
        (id, task)
    }

    /// Ask the compositor to destroy `id`, and forget its role.
    fn remove_surface(&mut self, id: window::Id) -> Task<Message> {
        self.windows.remove(&id);
        Task::done(Message::RemoveWindow(id))
    }

    /// Map, resize, or unmap the toast surface so its declared size always
    /// matches what the stack actually draws.
    ///
    /// # Resizing is unmap-then-respawn, not a live `SizeChange` (teaching note)
    ///
    /// A layer-shell surface with `events_transparent: false` — which the
    /// toast surface must be, since a card is clickable — takes pointer input
    /// across its **entire** declared area, drawn or not. A surface left
    /// sized for three cards while one is showing would silently swallow
    /// every click in the empty space below that card, which is most of the
    /// time. Respawning at exactly `modules::toast::stack_height`'s answer
    /// for the current stack keeps the clickable footprint equal to the
    /// painted one.
    ///
    /// The respawn is invisible: the surface holds no keyboard focus, and no
    /// animation state lives on it (every stopwatch is in [`store::Store`],
    /// which a new surface reads exactly as the old one did).
    ///
    /// Keyed on *height* rather than card count because Stage 6's action
    /// pills make two stacks of the same length different heights.
    fn sync_toast_surface(&mut self) -> Task<Message> {
        let needed = modules::toast::stack_height(&self.theme, self.store.toasts());
        tracing::debug!(
            cards = self.store.toasts().len(),
            needed,
            mapped = ?self.toast_surface,
            mapped_height = self.toast_surface_height,
            "ratatoskr: toast surface sync"
        );

        match (self.toast_surface, needed) {
            (None, 0) => Task::none(),
            (None, height) => {
                let settings = toast_surface_settings(&self.theme, height);
                let (id, task) = self.spawn_surface(SurfaceRole::Toasts, settings);
                self.toast_surface = Some(id);
                self.toast_surface_height = height;
                task
            }
            (Some(id), 0) => {
                self.toast_surface = None;
                self.toast_surface_height = 0;
                self.remove_surface(id)
            }
            (Some(id), height) if height != self.toast_surface_height => {
                self.toast_surface_height = height;
                let remove = self.remove_surface(id);
                let settings = toast_surface_settings(&self.theme, height);
                let (new_id, spawn) = self.spawn_surface(SurfaceRole::Toasts, settings);
                self.toast_surface = Some(new_id);
                Task::batch([remove, spawn])
            }
            // Already mapped at the right size.
            _ => Task::none(),
        }
    }

    /// The mode the centre surface *should* be in right now, given the model
    /// and what the daemon knows about the clamp. `None` means "no centre
    /// surface at all".
    fn wanted_centre_mode(&self) -> Option<CentreMode> {
        if !self.centre.is_open() {
            return None;
        }
        Some(match self.centre_clamp {
            CentreClamp::Unknown => CentreMode::Measure,
            CentreClamp::Measured(max) => CentreMode::Hug(modules::centre::surface_height(
                &self.theme,
                &modules::centre::group_history(&self.store),
                Some(max),
            )),
            CentreClamp::Unavailable => CentreMode::Hug(modules::centre::surface_height(
                &self.theme,
                &modules::centre::group_history(&self.store),
                None,
            )),
        })
    }

    /// Map, resize, or unmap the centre surface so its declared size always
    /// matches what the centre actually draws — [`Self::sync_toast_surface`]'s
    /// twin, and the same unmap-then-respawn dance for the same reason (a
    /// layer-shell surface takes pointer input across its whole declared
    /// area, so the declared area has to equal the painted one).
    ///
    /// # What a respawn costs here, and why it is still the right trade
    /// (teaching note)
    ///
    /// More than it does for a toast. The centre can hold keyboard focus and
    /// a scroll position, and a respawn drops both. PLAN.md's instruction is
    /// therefore "recompute height only on open/model-change boundaries",
    /// which is exactly when this is called — never on a timer, and never on
    /// a frame. Keying the comparison on the *mode* (which carries the
    /// height) means a model change that does not change the height — an
    /// expanded group replacing an equally tall one — costs nothing at all.
    ///
    /// The alternative PLAN.md offers as a fallback is one full-clamp-height
    /// surface that never resizes; it was not taken, because a 460 px column
    /// down the whole right edge of the screen would swallow every click in
    /// the empty space under the panel for as long as the centre is open, and
    /// the centre closes on focus loss — so those swallowed clicks are
    /// precisely the ones a user makes to dismiss it.
    fn sync_centre_surface(&mut self) -> Task<Message> {
        let wanted = self.wanted_centre_mode();
        tracing::debug!(
            open = self.centre.is_open(),
            ?wanted,
            mapped = ?self.centre_surface.map(|surface| surface.mode),
            clamp = ?self.centre_clamp,
            "ratatoskr: centre surface sync"
        );

        match (self.centre_surface, wanted) {
            (None, None) => Task::none(),
            (None, Some(mode)) => self.spawn_centre_surface(mode),
            (Some(surface), None) => {
                self.centre_surface = None;
                self.remove_surface(surface.id)
            }
            (Some(surface), Some(mode)) if surface.mode != mode => {
                let remove = self.remove_surface(surface.id);
                let spawn = self.spawn_centre_surface(mode);
                Task::batch([remove, spawn])
            }
            // Already mapped in the right mode at the right size.
            _ => Task::none(),
        }
    }

    fn spawn_centre_surface(&mut self, mode: CentreMode) -> Task<Message> {
        let settings = centre_surface_settings(&self.theme, mode);
        let (id, task) = self.spawn_surface(SurfaceRole::Centre, settings);
        self.centre_surface = Some(CentreSurface { id, mode });
        task
    }

    /// The compositor configured a surface at some size. The only surface
    /// this daemon does not already know the size of is the centre's
    /// [`CentreMode::Measure`] surface — see [`CentreClamp`] for what the
    /// answer means and why it is asked for this way.
    fn on_surface_sized(&mut self, id: window::Id, height: u32) -> Task<Message> {
        let Some(surface) = self.centre_surface else {
            return Task::none();
        };
        if surface.id != id || surface.mode != CentreMode::Measure {
            return Task::none();
        }

        self.centre_clamp = if height > 0 {
            tracing::info!(
                clamp = height,
                popover_top = self.theme.sizes.popover_top,
                screen_edge = self.theme.sizes.shell_edge_gap,
                "ratatoskr: the compositor measured the notification centre's maximum \
                 height (style guide §8's `100% - 98px`)"
            );
            CentreClamp::Measured(height)
        } else {
            tracing::warn!(
                "ratatoskr: the compositor did not stretch the notification centre's \
                 measuring surface, so its maximum height is unknown — the centre will hug its \
                 content unclamped and can overhang the screen bottom"
            );
            CentreClamp::Unavailable
        };

        self.sync_centre_surface()
    }

    /// Manual do-not-disturb, from either
    /// `io.nodetwo.Midgard.Notifications1.SetDnd` or the centre's own toggle.
    /// **Stage 9's `DndManual` and `DndActive` properties read
    /// `self.dnd_manual` and `store::effective_dnd(self.dnd_manual,
    /// self.recording_dnd)`**; this is the one place `dnd_manual` is written,
    /// so it is the one place a `PropertiesChanged` has to be emitted from.
    fn set_dnd(&mut self, manual: bool) {
        self.dnd_manual = manual;
        tracing::info!(
            manual,
            effective = store::effective_dnd(manual, self.recording_dnd),
            "ratatoskr: do-not-disturb changed"
        );
    }

    /// The `io.nodetwo.Midgard.Notifications1` snapshot as `self` sees it
    /// right now — the value [`Self::sync_control_state`] writes into
    /// [`Self::control_state`]. A pure read of already-live fields; nothing
    /// here decides anything, which is what keeps
    /// [`dbus::ControlState::changed`] (the actual "did anything change"
    /// logic) testable without a `Daemon` at all.
    fn control_state_snapshot(&self) -> dbus::ControlState {
        dbus::ControlState {
            // `history()`'s length is bounded by the `history-cap`
            // setting, which is itself a small human-chosen number
            // (`usize`, config.rs) — `unwrap_or(u32::MAX)` is a saturating
            // fallback for a cap nobody would sanely configure, not a path
            // this crate expects to exercise.
            notification_count: u32::try_from(self.store.history().len()).unwrap_or(u32::MAX),
            dnd_active: store::effective_dnd(self.dnd_manual, self.recording_dnd),
            dnd_manual: self.dnd_manual,
            centre_open: self.centre.is_open(),
        }
    }

    /// Pushes [`Self::control_state_snapshot`] into the shared snapshot
    /// [`dbus::ControlService`]'s property getters read, and emits
    /// `PropertiesChanged` for whichever properties actually changed. A
    /// no-op — cheaply, before any `Task` is spawned — until `BusReady` has
    /// arrived (see [`Self::control_state`]'s doc comment), and every call
    /// site above is a message arm that can plausibly change one of the
    /// four properties: a `Notify` (`NotificationCount`), a dismissal or
    /// clear-all (`NotificationCount`), `SetDnd`/the centre's own DND toggle
    /// (`DndManual`/`DndActive`), a recording transition
    /// (`DndActive`), and every centre open/close path, including Escape
    /// and focus-loss (`CentreOpen`).
    fn sync_control_state(&self) -> Task<Message> {
        let (Some(connection), Some(state)) = (self.connection.clone(), self.control_state.clone())
        else {
            return Task::none();
        };

        let new = self.control_state_snapshot();
        Task::future(async move {
            match dbus::sync_control_state(&connection, &state, new).await {
                Ok(changed) if !changed.is_empty() => {
                    tracing::debug!(
                        ?changed,
                        "ratatoskr: io.nodetwo.Midgard.Notifications1 properties changed"
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "ratatoskr: could not emit PropertiesChanged for \
                         io.nodetwo.Midgard.Notifications1"
                    );
                }
            }
        })
        .discard()
    }

    /// Emit `NotificationClosed(id, reason)` for each id, off the update
    /// thread.
    ///
    /// # Why `Task::future` and not an `.await` here (teaching note)
    ///
    /// `update` is synchronous — it cannot await anything. `Task::future` is
    /// how an iced app says "run this to completion on the runtime, and tell
    /// me nothing back": the future is moved onto iced's own executor (the
    /// single shared `tokio` runtime), and `.discard()` throws away its
    /// output so the task can join a `Task<Message>` batch without needing a
    /// no-op message variant to produce.
    ///
    /// The connection is cloned into the future rather than borrowed —
    /// `zbus::Connection` is an `Arc` inside, so the clone is a refcount
    /// bump, and a `'static` future cannot borrow `self`.
    fn emit_closed(&self, ids: &[u32], reason: store::CloseReason) -> Task<Message> {
        let Some(connection) = self.connection.clone() else {
            tracing::warn!(
                ?ids,
                "ratatoskr: no session-bus connection yet — NotificationClosed was not \
                 emitted (the card still left the screen)"
            );
            return Task::none();
        };

        let ids = ids.to_vec();
        let reason = reason.as_u32();
        Task::future(async move {
            for id in ids {
                if let Err(err) = dbus::emit_notification_closed(&connection, id, reason).await {
                    tracing::warn!(
                        id,
                        reason,
                        error = %err,
                        "ratatoskr: could not emit NotificationClosed"
                    );
                }
            }
        })
        .discard()
    }

    /// Emit `ActionInvoked(id, key)`, off the update thread — Stage 6's
    /// sibling of [`Self::emit_closed`]; see that method's doc comment for
    /// why `Task::future(..).discard()` rather than an `.await`.
    fn emit_action_invoked(&self, id: u32, key: String) -> Task<Message> {
        let Some(connection) = self.connection.clone() else {
            tracing::warn!(
                id,
                key,
                "ratatoskr: no session-bus connection yet — ActionInvoked was not \
                 emitted"
            );
            return Task::none();
        };

        Task::future(async move {
            if let Err(err) = dbus::emit_action_invoked(&connection, id, &key).await {
                tracing::warn!(
                    id,
                    key,
                    error = %err,
                    "ratatoskr: could not emit ActionInvoked"
                );
            }
        })
        .discard()
    }
}

/// The theme-and-config values `store.rs` works from. Built at boot, and its
/// `history_cap` refreshed on every config reload; see [`store::Limits`] for
/// what each one bounds.
fn limits_from(theme: &Theme, config: &config::NotificationsConfig) -> store::Limits {
    store::Limits {
        icon_tile: theme.sizes.icon_tile,
        toast_idle_ms: BEHAVIOUR.toast_idle,
        toast_envelope_ms: modules::toast::envelope(theme).as_millis() as u32,
        toast_max_stack: usize::from(BEHAVIOUR.toast_max_stack),
        history_cap: config.history_cap,
    }
}

// ---------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------

/// The daemon's message type.
///
/// `#[to_layer_message(multi)]` appends `iced_layershell`'s own layer-shell
/// control variants (`NewLayerShell`, `RemoveWindow`, `SizeChange`, …) and
/// implements the `TryInto<LayerShellCustomActionWithId>` conversion the
/// runtime requires. `multi` rather than the single-surface form because this
/// daemon spawns surfaces on demand and will run two roles at once (a toast
/// stack over an open centre).
#[to_layer_message(multi)]
#[derive(Debug, Clone)]
enum Message {
    /// The daemon should stop, and why.
    Shutdown(ShutdownReason),
    /// [`dbus_worker_stream`] is serving, and here is the connection it
    /// serves on plus the live control-state snapshot [`dbus::ControlService`]
    /// reads from — stored so `update` can emit signals (and property
    /// changes) through them.
    BusReady(zbus::Connection, dbus::SharedControlState),
    /// A `Notify` call, already parsed (hints resolved, markup stripped,
    /// image decoded) by the worker. See [`NotifyRequest`].
    Notify(NotifyRequest),
    /// Wraps [`modules::capture_bridge::Message`] — the four frozen
    /// `io.nodetwo.Midgard.Capture1` signals, plus the `NameOwnerChanged` leak
    /// guard (Stage 8).
    CaptureBridge(modules::capture_bridge::Message),
    /// `org.freedesktop.Notifications.CloseNotification(id)`.
    CloseNotification(u32),
    /// `io.nodetwo.Midgard.Notifications1.ToggleCentre` — "toggling while open
    /// closes".
    ToggleCentre,
    /// `io.nodetwo.Midgard.Notifications1.OpenCentre`. Idempotent: opening an
    /// open centre changes nothing and never spawns a second surface.
    OpenCentre,
    /// `io.nodetwo.Midgard.Notifications1.CloseCentre`.
    CloseCentre,
    /// `io.nodetwo.Midgard.Notifications1.SetDnd(b)` — manual do-not-disturb
    /// only.
    SetDnd(bool),
    /// `io.nodetwo.Midgard.Notifications1.DismissAll()`.
    DismissAll,
    /// `io.nodetwo.Midgard.Notifications1.Dismiss(id)`.
    Dismiss(u32),
    /// Wraps [`modules::toast::Message`] — the stack's tick, hover and click.
    Toast(modules::toast::Message),
    /// Wraps [`modules::centre::Message`] — the centre's group toggles,
    /// dismissals, DND toggle, Escape and focus loss.
    Centre(modules::centre::Message),
    /// The compositor configured a surface at a size this daemon did not
    /// choose. Only the centre's [`CentreMode::Measure`] surface is ever in
    /// that position; carries the surface's id and its configured height in
    /// logical pixels. See [`CentreClamp`].
    SurfaceSized(window::Id, u32),
    /// The history thread has read what earlier runs saved. Empty if there is
    /// no usable database.
    HistoryLoaded(store::SavedRows),
    /// The theme watcher reported a new theme, or refused one.
    Appearance(AppearanceEvent),
    /// The `[notifications]` table of `config.toml` changed, or the file has a
    /// new error.
    Config(midgard_config::Event<config::Settings>),
}

/// One `Notify` call with everything already resolved except the moment it
/// arrived.
///
/// **Why the parsing happens in the worker, not in `update`.**
/// `store::parse_hints` decodes an `image-path` hint by reading a PNG off
/// disk, synchronously. Doing that in `update` would block the UI thread on
/// file I/O for every notification that carries an icon path (Stage 4's
/// handoff flagged exactly this). Doing it in [`dbus_worker_stream`] instead
/// puts it on a `tokio` worker thread, where a slow filesystem costs a late
/// toast rather than a stalled frame.
///
/// `posted_at` is the one field left unset, because the clock is read in
/// `update` and nowhere else — see [`NotifyRequest::into_notification`].
#[derive(Debug, Clone)]
struct NotifyRequest {
    id: u32,
    replaces_id: u32,
    app_name: String,
    app_icon: String,
    summary: String,
    body: String,
    actions: Vec<store::Action>,
    urgency: store::Urgency,
    image: Option<iced::widget::image::Handle>,
    expire_timeout: i32,
    transient: bool,
    resident: bool,
}

impl NotifyRequest {
    fn into_notification(self, posted_at: SystemTime) -> store::Notification {
        store::Notification {
            id: self.id,
            app_name: self.app_name,
            app_icon: self.app_icon,
            summary: self.summary,
            body: self.body,
            actions: self.actions,
            urgency: self.urgency,
            image: self.image,
            expire_timeout: self.expire_timeout,
            transient: self.transient,
            resident: self.resident,
            posted_at,
        }
    }
}

/// Unpacks `Notify`'s `actions: as` argument.
///
/// The freedesktop spec packs actions as a **flat, alternating** array —
/// `["default", "Open", "cancel", "Cancel"]` — not a list of pairs, so a
/// well-formed array always has an even length. A trailing unpaired key (a
/// malformed client) is dropped rather than paired with an empty label: a
/// pill with no text on it is worse than a missing pill, and inventing a
/// label would put words in the sending application's mouth.
fn unpack_actions(flat: &[String]) -> Vec<store::Action> {
    // `as_chunks::<2>()` returns a `(&[[String; 2]], &[String])` pair: the
    // complete pairs, then the remainder. Taking `.0` and ignoring `.1` is
    // exactly the "drop a trailing unpaired key" rule above. Each `pair` is a
    // fixed-size array rather than a slice, so the indexing below cannot
    // panic.
    flat.as_chunks::<2>()
        .0
        .iter()
        .map(|pair| store::Action {
            key: pair[0].clone(),
            label: pair[1].clone(),
        })
        .collect()
}

#[derive(Debug, Clone)]
enum ShutdownReason {
    /// `io.nodetwo.Midgard.Notifications1` was already owned — AGENTS.md's
    /// name-claim posture: a second instance exits 0 rather than running two
    /// daemons.
    AlreadySecondInstance,
    /// The session bus itself was unreachable, or serving failed for a reason
    /// other than "already taken". Carries the error's own message; there is
    /// no more specific variant worth adding for what is an
    /// environment-level failure.
    BusUnavailable(String),
}

impl ShutdownReason {
    fn log(&self) {
        match self {
            ShutdownReason::AlreadySecondInstance => tracing::info!(
                "ratatoskr: another instance already owns {} — exiting cleanly rather \
                 than running two daemons",
                dbus::CONTROL_SERVICE_NAME
            ),
            ShutdownReason::BusUnavailable(err) => tracing::error!(
                error = %err,
                "ratatoskr: could not serve the D-Bus interfaces — exiting"
            ),
        }
    }
}

// ---------------------------------------------------------------------
// The D-Bus worker
// ---------------------------------------------------------------------

/// Connect to the session bus, serve both frozen interfaces, then hold the
/// connection open for the daemon's life while relaying every
/// [`dbus::DaemonEvent`] into a [`Message`].
///
/// # Why the loop *is* the lifetime (teaching note)
///
/// `zbus::Connection` is `#[must_use]` for a real reason: dropping the last
/// handle closes the socket and tears down every object the `ObjectServer`
/// holds. zbus dispatches each inbound method call on its own task, so
/// nothing here has to *poll* the connection — but something has to keep it
/// in scope. Looping on `events_rx.next()` does exactly that, and does useful
/// work at the same time. `events_tx` is never dropped (a clone lives inside
/// each served interface for as long as the object server does), so on the
/// happy path this loop never ends.
///
/// Stage 3's `dbus::run` parked on `std::future::pending()` here and called
/// `std::process::exit(0)` for the second-instance case. Both are gone: a
/// `process::exit` inside a subscription tears the process down mid-stream
/// instead of letting iced shut the event loop down cleanly, so the outcome
/// is reported as a `Message::Shutdown` and `update` calls `iced::exit()`.
fn dbus_worker_stream() -> impl Stream<Item = Message> {
    iced::stream::channel(8, async |mut sender: mpsc::Sender<Message>| {
        let connection = match zbus::Connection::session().await {
            Ok(connection) => connection,
            Err(err) => {
                // If this send also fails, the receiving side (iced's own
                // subscription plumbing) is already gone — there is no
                // shutdown left to report, and returning below ends this
                // worker either way.
                let _ = sender
                    .send(Message::Shutdown(ShutdownReason::BusUnavailable(
                        err.to_string(),
                    )))
                    .await;
                return;
            }
        };

        // A small bounded channel: every served method only ever offers to it
        // with `try_send` (a bus reply is never blocked on this loop keeping
        // up — see `dbus.rs`), so a full channel degrades to a logged,
        // dropped event rather than backing method calls up.
        let (events_tx, mut events_rx) = mpsc::channel::<dbus::DaemonEvent>(8);

        match dbus::serve(&connection, events_tx).await {
            Ok(dbus::ServeOutcome::Serving {
                notifications_owned,
                control_state,
            }) => {
                if notifications_owned {
                    tracing::info!(
                        "ratatoskr: serving {} at {} and {} at {}",
                        dbus::NOTIFICATIONS_SERVICE_NAME,
                        dbus::NOTIFICATIONS_OBJECT_PATH,
                        dbus::CONTROL_SERVICE_NAME,
                        dbus::CONTROL_OBJECT_PATH
                    );
                } else {
                    tracing::info!(
                        "ratatoskr: {} is already owned by another notification daemon \
                         — no toasts will be raised from it; serving only {} at {}",
                        dbus::NOTIFICATIONS_SERVICE_NAME,
                        dbus::CONTROL_SERVICE_NAME,
                        dbus::CONTROL_OBJECT_PATH
                    );
                }

                if sender
                    .send(Message::BusReady(connection.clone(), control_state))
                    .await
                    .is_err()
                {
                    return;
                }

                // `parse_hints` downsamples a decoded image to the icon tile.
                // Layout sizes are the same in every theme, so this worker
                // needs no live theme.
                let icon_tile = SIZES.icon_tile;

                while let Some(event) = events_rx.next().await {
                    let message = match event {
                        dbus::DaemonEvent::Notify {
                            id,
                            replaces_id,
                            app_name,
                            app_icon,
                            summary,
                            body,
                            actions,
                            hints,
                            expire_timeout,
                        } => {
                            let plain = dbus::hints_to_plain(&hints);
                            let parsed = store::parse_hints(&plain, &app_icon, icon_tile);
                            Message::Notify(NotifyRequest {
                                id,
                                replaces_id,
                                app_name,
                                app_icon,
                                // Clients send Pango markup regardless of what
                                // `GetCapabilities` advertises, so it is
                                // stripped on the way in rather than rendered
                                // as literal angle brackets.
                                summary: store::strip_markup(&summary),
                                body: store::strip_markup(&body),
                                actions: unpack_actions(&actions),
                                urgency: parsed.urgency,
                                image: parsed.image,
                                expire_timeout,
                                transient: parsed.transient,
                                resident: parsed.resident,
                            })
                        }
                        dbus::DaemonEvent::CloseNotification { id } => {
                            Message::CloseNotification(id)
                        }
                        dbus::DaemonEvent::ToggleCentre => Message::ToggleCentre,
                        dbus::DaemonEvent::OpenCentre => Message::OpenCentre,
                        dbus::DaemonEvent::CloseCentre => Message::CloseCentre,
                        dbus::DaemonEvent::SetDnd { manual } => Message::SetDnd(manual),
                        dbus::DaemonEvent::DismissAll => Message::DismissAll,
                        dbus::DaemonEvent::Dismiss { id } => Message::Dismiss(id),
                    };
                    if sender.send(message).await.is_err() {
                        break;
                    }
                }
            }
            Ok(dbus::ServeOutcome::AlreadySecondInstance) => {
                // Same reasoning as the connect-failure arm above: an
                // undeliverable shutdown message means the runtime has
                // already stopped listening, and this worker is about to
                // end regardless.
                let _ = sender
                    .send(Message::Shutdown(ShutdownReason::AlreadySecondInstance))
                    .await;
            }
            Err(err) => {
                let _ = sender
                    .send(Message::Shutdown(ShutdownReason::BusUnavailable(
                        err.to_string(),
                    )))
                    .await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::Duration;

    use iced::futures::executor::block_on;

    use midgard::theme::{INDEX_TOML, Mode, ResolveOptions, ThemeFile};

    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    fn asks_for_version(args: &[&str]) -> bool {
        wants_version(args.iter().map(OsString::from))
    }

    #[test]
    fn both_version_flags_are_recognised() {
        assert!(asks_for_version(&["--version"]));
        assert!(asks_for_version(&["-V"]));
    }

    #[test]
    fn a_plain_start_does_not_ask_for_the_version() {
        assert!(!asks_for_version(&[]));
        assert!(!asks_for_version(&["version"]));
    }

    #[test]
    fn no_actions_unpacks_to_no_pills() {
        assert!(unpack_actions(&[]).is_empty());
    }

    #[test]
    fn the_flat_array_unpacks_into_key_label_pairs() {
        let actions = unpack_actions(&strings(&["default", "Open", "cancel", "Cancel"]));
        assert_eq!(
            actions,
            vec![
                store::Action {
                    key: "default".to_string(),
                    label: "Open".to_string()
                },
                store::Action {
                    key: "cancel".to_string(),
                    label: "Cancel".to_string()
                },
            ]
        );
    }

    #[test]
    fn a_trailing_unpaired_key_is_dropped() {
        let actions = unpack_actions(&strings(&["yes", "Yes", "orphan"]));
        assert_eq!(
            actions,
            vec![store::Action {
                key: "yes".to_string(),
                label: "Yes".to_string()
            }],
            "an action key with no label is dropped, never given an invented one"
        );
    }

    // ------------------------------------------------------------------
    // Centre surface geometry (Stage 7)
    // ------------------------------------------------------------------

    /// A `Daemon` whose centre is open with a known clamp and a surface
    /// already mapped, ready to be handed a `Notify`.
    ///
    /// `limits.history_cap` is pinned, so these tests do not depend on the
    /// default.
    fn open_centre_daemon() -> Daemon {
        let (mut daemon, _boot) = boot_test_daemon();
        daemon.limits.history_cap = 100;
        // Tall enough that nothing in these tests is clamped: the assertions
        // are about the height *changing*, not about the clamp.
        daemon.centre_clamp = CentreClamp::Measured(4000);
        daemon.centre.set_open(true);
        let _ = daemon.sync_centre_surface();
        daemon
    }

    fn notify_request(id: u32, app_name: &str) -> NotifyRequest {
        NotifyRequest {
            id,
            replaces_id: 0,
            app_name: app_name.to_string(),
            app_icon: String::new(),
            summary: "Summary".to_string(),
            body: "Body".to_string(),
            actions: Vec::new(),
            urgency: store::Urgency::Normal,
            image: None,
            expire_timeout: -1,
            transient: false,
            resident: false,
        }
    }

    /// A daemon on the default theme and settings. Both are passed in so no
    /// test reads the user's `theme.toml` or `config.toml`, or asks the
    /// settings portal. Its state folder cannot exist, so no test opens the
    /// user's history.
    fn boot_test_daemon() -> (Daemon, Task<Message>) {
        boot_with("/nonexistent/ratatoskr-test", "/dev/null/ratatoskr-test")
    }

    fn boot_with(
        config: impl AsRef<std::path::Path>,
        state: impl Into<PathBuf>,
    ) -> (Daemon, Task<Message>) {
        Daemon::boot(
            Arc::new(Theme::default()),
            config::ConfigFile::open(Some(config.as_ref())),
            history::Place::Folder(state.into()),
        )
    }

    /// Index with reduced motion on.
    fn reduced_motion_theme() -> Theme {
        let file = ThemeFile::from_toml_str(INDEX_TOML).expect("the embedded Index theme loads");
        let options = ResolveOptions {
            mode: Mode::Light,
            reduce_motion: true,
        };
        Theme::resolve(&file, options).expect("the embedded Index theme resolves")
    }

    /// The default theme with every text role a card uses made bigger.
    fn larger_text_theme() -> Theme {
        let mut theme = Theme::default();
        let roles = &mut theme.typography.roles;
        roles.body_strong.size += 6.0;
        roles.secondary.size += 6.0;
        roles.meta.size += 6.0;
        theme
    }

    fn centre_mode(daemon: &Daemon) -> CentreMode {
        daemon
            .centre_surface
            .expect("the centre is open, so a surface is mapped")
            .mode
    }

    /// Regression: `on_notify` used to resync only the toast surface, so a
    /// notification arriving while the centre was open left the centre
    /// surface at its old height and the new row was clipped off the bottom.
    /// A `Notify` always lands in history, so it always changes an open
    /// centre's height.
    #[test]
    fn a_notification_arriving_resizes_an_open_centre() {
        let mut daemon = open_centre_daemon();
        let before = centre_mode(&daemon);

        let _ = daemon.on_notify(notify_request(1, "slack"));

        assert_ne!(
            centre_mode(&daemon),
            before,
            "the centre grew a group header and a card; its surface has to grow with it"
        );
    }

    /// The same, for a notification do-not-disturb suppressed: it touches the
    /// toast stack not at all, which is exactly why the toast surface's own
    /// resync cannot be the one that covers this.
    #[test]
    fn a_suppressed_notification_still_resizes_an_open_centre() {
        let mut daemon = open_centre_daemon();
        daemon.set_dnd(true);
        let before = centre_mode(&daemon);

        let _ = daemon.on_notify(notify_request(1, "slack"));

        assert!(
            daemon.store.toasts().is_empty(),
            "do-not-disturb keeps it off the stack — the premise of this test"
        );
        assert_ne!(
            centre_mode(&daemon),
            before,
            "suppressed notifications still land in history, and history is what the centre shows"
        );
    }

    /// A second notification from an app already in the centre adds a row to
    /// that app's group rather than a new group, so the centre grows by less
    /// than the first one did — and still grows.
    #[test]
    fn a_second_notification_from_one_app_grows_the_centre_by_one_row() {
        let mut daemon = open_centre_daemon();
        let _ = daemon.on_notify(notify_request(1, "slack"));
        let one_row = centre_mode(&daemon);

        let _ = daemon.on_notify(notify_request(2, "slack"));
        let two_rows = centre_mode(&daemon);

        let (CentreMode::Hug(one), CentreMode::Hug(two)) = (one_row, two_rows) else {
            panic!("a measured clamp means the centre is in Hug mode: {one_row:?} {two_rows:?}");
        };
        assert!(two > one, "a second row makes the centre taller");
        assert!(
            two - one < one,
            "and by less than the first row cost, because it reuses slack's group header"
        );
    }

    /// The centre is closed by default, so nothing above may spawn a surface
    /// for a daemon nobody opened.
    #[test]
    fn a_notification_arriving_with_the_centre_closed_maps_no_centre_surface() {
        let (mut daemon, _boot) = boot_test_daemon();
        daemon.limits.history_cap = 100;

        let _ = daemon.on_notify(notify_request(1, "slack"));

        assert!(!daemon.centre.is_open());
        assert!(daemon.centre_surface.is_none());
    }

    /// The measuring surface runs once per process: after the clamp is known
    /// every open goes straight to a hug-height surface.
    #[test]
    fn the_centre_measures_once_and_then_hugs() {
        let (mut daemon, _boot) = boot_test_daemon();

        daemon.centre.set_open(true);
        let _ = daemon.sync_centre_surface();
        assert_eq!(
            centre_mode(&daemon),
            CentreMode::Measure,
            "the first open has no clamp to work from"
        );

        let measuring = daemon.centre_surface.expect("mapped").id;
        let _ = daemon.on_surface_sized(measuring, 982);
        assert_eq!(daemon.centre_clamp, CentreClamp::Measured(982));
        assert!(matches!(centre_mode(&daemon), CentreMode::Hug(_)));

        daemon.centre.set_open(false);
        let _ = daemon.sync_centre_surface();
        daemon.centre.set_open(true);
        let _ = daemon.sync_centre_surface();
        assert!(
            matches!(centre_mode(&daemon), CentreMode::Hug(_)),
            "the second open never measures again"
        );
    }

    /// A compositor that will not stretch the measuring surface leaves the
    /// centre unclamped rather than clamped to nothing.
    #[test]
    fn a_compositor_that_answers_zero_leaves_the_centre_unclamped() {
        let (mut daemon, _boot) = boot_test_daemon();
        daemon.centre.set_open(true);
        let _ = daemon.sync_centre_surface();
        let measuring = daemon.centre_surface.expect("mapped").id;

        let _ = daemon.on_surface_sized(measuring, 0);

        assert_eq!(daemon.centre_clamp, CentreClamp::Unavailable);
        assert!(
            matches!(centre_mode(&daemon), CentreMode::Hug(_)),
            "it still opens — an overhanging centre beats no centre"
        );
    }

    /// Only the measuring surface teaches the daemon a clamp. A hug-height
    /// surface reports back the height this file asked for, and recording
    /// *that* would freeze the centre at whatever size it first opened at.
    #[test]
    fn a_hug_surfaces_configured_size_never_becomes_the_clamp() {
        let mut daemon = open_centre_daemon();
        let hug = daemon.centre_surface.expect("mapped").id;

        let _ = daemon.on_surface_sized(hug, 126);

        assert_eq!(daemon.centre_clamp, CentreClamp::Measured(4000));
    }

    /// Toggling an open centre closes it, and closing unmaps its surface —
    /// PLAN.md Stage 7's "toggling while open closes", end to end.
    #[test]
    fn toggling_an_open_centre_unmaps_its_surface() {
        let mut daemon = open_centre_daemon();
        assert!(daemon.centre_surface.is_some());

        daemon.centre.toggle();
        let _ = daemon.sync_centre_surface();

        assert!(!daemon.centre.is_open());
        assert!(daemon.centre_surface.is_none());
    }

    /// Opening an already-open centre must not spawn a second surface.
    #[test]
    fn opening_an_open_centre_keeps_the_one_surface_it_has() {
        let mut daemon = open_centre_daemon();
        let first = daemon.centre_surface.expect("mapped").id;

        daemon.centre.set_open(true);
        let _ = daemon.sync_centre_surface();

        assert_eq!(
            daemon.centre_surface.expect("still mapped").id,
            first,
            "nothing changed, so nothing is respawned"
        );
    }

    #[test]
    fn the_centre_is_460_wide_at_the_height_it_was_asked_for() {
        let theme = Theme::default();
        let settings = centre_surface_settings(&theme, CentreMode::Hug(320));

        assert_eq!(
            settings.size,
            Some((460, 320)),
            "§5: the notification centre is 460px (sizes.notification_centre_width)"
        );
    }

    #[test]
    fn the_centre_is_anchored_72_from_the_top_and_26_from_the_right() {
        let theme = Theme::default();
        let settings = centre_surface_settings(&theme, CentreMode::Hug(320));

        assert_eq!(
            settings.margin,
            Some((72, 26, 0, 0)),
            "§5: anchored 72px from the top and 26px from the right (top, right, bottom, left)"
        );
        assert_eq!(settings.anchor, Anchor::Top | Anchor::Right);
        assert_eq!(settings.exclusive_zone, Some(0));
    }

    #[test]
    fn the_centre_takes_the_keyboard_on_demand_and_the_pointer_always() {
        let theme = Theme::default();
        let settings = centre_surface_settings(&theme, CentreMode::Hug(320));

        assert_eq!(
            settings.keyboard_interactivity,
            KeyboardInteractivity::OnDemand,
            "PLAN.md Stage 7 / AGENTS.md: the centre is OnDemand, never Exclusive"
        );
        assert!(
            !settings.events_transparent,
            "every control in the centre has to be clickable"
        );
    }

    #[test]
    fn the_measuring_surface_asks_the_compositor_to_stretch_it() {
        let theme = Theme::default();
        let settings = centre_surface_settings(&theme, CentreMode::Measure);

        assert_eq!(
            settings.size,
            Some((460, 0)),
            "zero height is the layer-shell protocol's own 'compositor, you decide'"
        );
        assert_eq!(
            settings.anchor,
            Anchor::Top | Anchor::Bottom | Anchor::Right,
            "the opposite-edge anchor pair is what makes a zero height mean 'stretch'"
        );
        assert_eq!(
            settings.margin,
            Some((72, 26, 26, 0)),
            "72 above and 26 below is §8's own `100% - 98px`, expressed as margins"
        );
    }

    #[test]
    fn the_measuring_surface_grabs_neither_the_keyboard_nor_the_pointer() {
        let theme = Theme::default();
        let settings = centre_surface_settings(&theme, CentreMode::Measure);

        assert_eq!(
            settings.keyboard_interactivity,
            KeyboardInteractivity::None,
            "a surface that exists for one frame must not steal focus on its way past"
        );
        assert!(
            settings.events_transparent,
            "it covers the whole right edge of the screen and must swallow nothing"
        );
    }

    #[test]
    fn the_measured_clamp_is_the_style_guides_own_98_pixels() {
        let theme = Theme::default();
        let Some((top, _right, bottom, _left)) =
            centre_surface_settings(&theme, CentreMode::Measure).margin
        else {
            panic!("the measuring surface must carry margins — they are the whole measurement");
        };

        assert_eq!(
            top + bottom,
            98,
            "§8: `max-height: calc(100% - 98px)` = sizes.popover_top (72) + \
             sizes.shell_edge_gap (26)"
        );
    }

    #[test]
    fn the_toast_and_the_centre_share_one_screen_edge_inset() {
        let theme = Theme::default();
        let toast = toast_surface_settings(&theme, 95).margin;
        let centre = centre_surface_settings(&theme, CentreMode::Hug(320)).margin;

        assert_eq!(
            toast, centre,
            "§5 anchors both 72px from the top and 26px from the right — one inset, two surfaces"
        );
    }

    // ------------------------------------------------------------------
    // Following the live theme
    // ------------------------------------------------------------------

    #[test]
    fn every_built_in_theme_gives_sound_card_and_centre_heights() {
        for theme in [
            Theme::index(Mode::Light),
            Theme::index(Mode::Dark),
            Theme::classic(Mode::Light),
            Theme::classic(Mode::Dark),
        ] {
            let mut daemon = open_centre_daemon();
            let _ = daemon.on_theme_changed(Arc::new(theme.clone()));
            let empty = modules::centre::centre_height(&theme, &[]);
            let _ = daemon.on_notify(notify_request(1, "slack"));

            let card = modules::toast::card_height(&theme, &daemon.store.history()[0].notification);
            let groups = modules::centre::group_history(&daemon.store);
            let centre = modules::centre::centre_height(&theme, &groups);
            let floor = SIZES.popover_padding * 2.0 + SIZES.icon_tile + SIZES.life_rule;

            assert!(card.is_finite() && card >= floor, "{}: {card}", theme.id);
            assert!(empty.is_finite() && empty > 0.0, "{}: {empty}", theme.id);
            assert!(
                centre.is_finite() && centre > empty && centre > card,
                "{}: {centre}",
                theme.id
            );
            assert_eq!(daemon.toast_surface_height, card.round() as u32);
            assert_eq!(centre_mode(&daemon), CentreMode::Hug(centre.round() as u32));
        }
    }

    #[test]
    fn reduced_motion_shows_a_toast_at_once_and_keeps_it_for_its_rest_time() {
        let theme = reduced_motion_theme();
        let (mut daemon, _boot) = boot_test_daemon();
        let _ = daemon.on_theme_changed(Arc::new(theme.clone()));
        let policy = modules::toast::rest_policy(
            &notify_request(1, "slack").into_notification(SystemTime::now()),
        );

        assert_eq!(
            modules::toast::card_alpha(&theme, policy, Duration::ZERO),
            1.0
        );
        assert_eq!(modules::toast::slide_offset(&theme, Duration::ZERO), 0.0);
        assert_eq!(daemon.limits.toast_envelope_ms, 0);

        let shown = Instant::now();
        let notification = notify_request(1, "slack").into_notification(SystemTime::now());
        daemon
            .store
            .notify(notification, 0, false, shown, &daemon.limits);
        let rest = Duration::from_millis(u64::from(BEHAVIOUR.toast_idle));
        let almost = shown + rest - Duration::from_millis(1);
        assert!(
            daemon
                .store
                .expire_toasts(almost, &daemon.limits)
                .is_empty()
        );
        assert_eq!(
            daemon.store.expire_toasts(shown + rest, &daemon.limits),
            vec![1]
        );
    }

    #[test]
    fn an_equal_theme_causes_no_work() {
        let mut daemon = open_centre_daemon();
        let _ = daemon.on_notify(notify_request(1, "slack"));
        let theme = Arc::clone(&daemon.theme);
        let toast = daemon.toast_surface;
        let centre = daemon.centre_surface.map(|surface| surface.id);
        // Stands in for anything a rebuild would overwrite.
        daemon.limits.toast_envelope_ms = 1;

        let _ = daemon.on_theme_changed(Arc::new(Theme::clone(&theme)));

        assert!(Arc::ptr_eq(&daemon.theme, &theme));
        assert_eq!(daemon.limits.toast_envelope_ms, 1);
        assert_eq!(daemon.toast_surface, toast);
        assert_eq!(daemon.centre_surface.map(|surface| surface.id), centre);
    }

    #[test]
    fn larger_text_changes_the_declared_toast_and_centre_heights() {
        let mut daemon = open_centre_daemon();
        let _ = daemon.on_notify(notify_request(1, "slack"));
        let toast_before = daemon.toast_surface_height;
        let CentreMode::Hug(centre_before) = centre_mode(&daemon) else {
            panic!("a measured clamp means the centre hugs");
        };

        let _ = daemon.on_theme_changed(Arc::new(larger_text_theme()));

        assert!(daemon.toast_surface_height > toast_before);
        let CentreMode::Hug(centre_after) = centre_mode(&daemon) else {
            panic!("the centre stays in hug mode");
        };
        assert!(centre_after > centre_before);
        assert_eq!(daemon.limits.history_cap, daemon.config.history_cap);
    }

    #[test]
    fn new_settings_apply_but_dnd_default_waits_for_the_next_start() {
        let mut daemon = boot_daemon();
        daemon.dnd_manual = false;
        let settings = config::Settings {
            config: config::NotificationsConfig {
                dnd_default: true,
                history_cap: 7,
                critical_bypasses_dnd: false,
            },
            warnings: Vec::new(),
        };

        let _ = daemon.update(Message::Config(midgard_config::Event::Changed(settings)));

        assert_eq!(daemon.limits.history_cap, 7);
        assert!(!daemon.config.critical_bypasses_dnd);
        assert!(!daemon.dnd_manual, "dnd-default is a start-up value only");
    }

    fn settings_with_cap(history_cap: usize, warnings: &[&str]) -> Message {
        Message::Config(midgard_config::Event::Changed(config::Settings {
            config: config::NotificationsConfig {
                history_cap,
                ..config::NotificationsConfig::default()
            },
            warnings: strings(warnings),
        }))
    }

    #[test]
    fn a_lowered_history_cap_trims_history_and_the_open_centre_at_once() {
        let mut daemon = open_centre_daemon();
        for id in 1..=3 {
            let _ = daemon.on_notify(notify_request(id, "slack"));
        }
        let three_rows = centre_mode(&daemon);

        let _ = daemon.update(settings_with_cap(1, &[]));

        assert_eq!(daemon.store.history().len(), 1);
        assert_eq!(daemon.store.history()[0].notification.id, 3);
        assert_eq!(daemon.control_state_snapshot().notification_count, 1);
        assert_ne!(centre_mode(&daemon), three_rows);
    }

    #[test]
    fn a_history_cap_of_zero_empties_history_at_once() {
        let mut daemon = open_centre_daemon();
        let empty = centre_mode(&daemon);
        let _ = daemon.on_notify(notify_request(1, "slack"));

        let _ = daemon.update(settings_with_cap(0, &[]));

        assert!(daemon.store.history().is_empty());
        assert_eq!(daemon.control_state_snapshot().notification_count, 0);
        assert_eq!(centre_mode(&daemon), empty);
    }

    // ------------------------------------------------------------------
    // History on disk
    // ------------------------------------------------------------------

    /// A temporary folder with the state and the settings of one user, who
    /// starts the daemon several times.
    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let name = format!("ratatoskr-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("a temporary folder");
            Self(path)
        }

        fn boot(&self) -> Daemon {
            boot_with(&self.0, self.0.join("state")).0
        }

        /// A daemon that owns its bus name and has loaded history.
        fn start(&self) -> Daemon {
            let mut daemon = self.boot();
            let rows = daemon.open_history().expect("the first open");
            let rows = block_on(rows).expect("a usable database");
            let _ = daemon.update(Message::HistoryLoaded(rows));
            daemon
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn stop(mut daemon: Daemon) {
        daemon.history.take().expect("an open history").finish();
    }

    fn notify(daemon: &mut Daemon, id: u32, app_name: &str) {
        let _ = daemon.update(Message::Notify(notify_request(id, app_name)));
    }

    fn apps(daemon: &Daemon) -> Vec<&str> {
        let history = daemon.store.history().iter();
        history
            .map(|entry| entry.notification.app_name.as_str())
            .collect()
    }

    fn count(daemon: &Daemon) -> u32 {
        daemon.control_state_snapshot().notification_count
    }

    #[test]
    fn history_is_still_there_after_a_restart() {
        let home = Home::new("restart");
        let mut daemon = home.start();
        notify(&mut daemon, 1, "mail");
        notify(&mut daemon, 2, "chat");
        let mut transient = notify_request(3, "volume");
        transient.transient = true;
        let _ = daemon.update(Message::Notify(transient));
        assert_eq!(count(&daemon), 3);
        stop(daemon);

        let mut daemon = home.boot();
        daemon.centre_clamp = CentreClamp::Measured(4000);
        let _ = daemon.update(Message::OpenCentre);
        let empty = centre_mode(&daemon);
        let rows = daemon.open_history().expect("the first open");
        notify(&mut daemon, 1, "new");
        let one_row = centre_mode(&daemon);
        assert_ne!(one_row, empty);
        let _ = daemon.update(Message::HistoryLoaded(block_on(rows).expect("rows")));

        assert_eq!(apps(&daemon), ["mail", "chat", "new"]);
        assert_eq!(count(&daemon), 3);
        assert_eq!(daemon.store.toasts().len(), 1);
        assert_ne!(centre_mode(&daemon), one_row);

        // The bus id 1 is the new one's only.
        let _ = daemon.update(Message::Dismiss(1));
        assert_eq!(apps(&daemon), ["mail", "chat"]);
        stop(daemon);
        assert_eq!(apps(&home.start()), ["mail", "chat"]);
    }

    #[test]
    fn a_second_instance_never_touches_the_database() {
        let home = Home::new("second-instance");
        let mut daemon = home.boot();
        notify(&mut daemon, 1, "early");
        let _ = daemon.update(Message::Shutdown(ShutdownReason::AlreadySecondInstance));
        assert!(!home.0.join("state").exists());

        // The one that does own the name saves what came in before that.
        let _ = daemon.open_history();
        let _ = daemon.update(Message::SetDnd(false));
        stop(daemon);
        assert_eq!(apps(&home.start()), ["early"]);
    }

    #[test]
    fn every_way_to_clear_history_reaches_the_disk() {
        let clears = [
            Message::DismissAll,
            Message::Centre(modules::centre::Message::ClearAll),
            settings_with_cap(0, &[]),
        ];
        for clear in clears {
            let home = Home::new("clear");
            let mut daemon = home.start();
            notify(&mut daemon, 1, "mail");
            stop(daemon);

            // Only a restored entry is there now.
            let mut daemon = home.start();
            daemon.centre_clamp = CentreClamp::Measured(4000);
            let _ = daemon.update(Message::OpenCentre);
            let one_row = centre_mode(&daemon);
            let log = warnings_logged_by(|| {
                let _ = daemon.update(clear.clone());
            });
            assert_eq!(log, "", "no close signal is tried: {clear:?}");
            assert_eq!(count(&daemon), 0, "{clear:?}");
            assert_ne!(centre_mode(&daemon), one_row, "{clear:?}");
            stop(daemon);
            assert_eq!(count(&home.start()), 0, "{clear:?}");
        }
    }

    #[test]
    fn a_restored_row_can_be_dismissed_in_the_centre() {
        let home = Home::new("dismiss-row");
        let mut daemon = home.start();
        notify(&mut daemon, 1, "mail");
        notify(&mut daemon, 2, "chat");
        stop(daemon);

        let mut daemon = home.start();
        let key = daemon.store.history()[0].key;
        let log = warnings_logged_by(|| {
            let dismiss = modules::centre::Message::Dismiss(key);
            let _ = daemon.update(Message::Centre(dismiss));
        });
        assert_eq!(log, "", "no close signal is tried");
        assert_eq!(apps(&daemon), ["chat"]);
        stop(daemon);
        assert_eq!(apps(&home.start()), ["chat"]);
    }

    #[test]
    fn a_cap_of_zero_at_start_up_deletes_what_is_stored() {
        let home = Home::new("cap-zero");
        let mut daemon = home.start();
        notify(&mut daemon, 1, "mail");
        stop(daemon);

        let config = home.0.join("config.toml");
        std::fs::write(&config, "[notifications]\nhistory-cap = 0\n").expect("a file");
        let mut daemon = home.start();
        assert_eq!(count(&daemon), 0);
        notify(&mut daemon, 1, "chat");
        stop(daemon);

        std::fs::remove_file(&config).expect("the file is there");
        assert_eq!(count(&home.start()), 0);
    }

    #[test]
    fn without_a_database_history_stays_in_memory() {
        let mut daemon = boot_daemon();
        let rows = daemon.open_history().expect("the first open");
        assert!(block_on(rows).is_err());
        let _ = daemon.update(Message::HistoryLoaded(Vec::new()));

        notify(&mut daemon, 1, "mail");
        assert_eq!(count(&daemon), 1);
        assert!(daemon.store.take_changes().is_empty(), "nothing piles up");
    }

    /// Everything logged at WARN or above while `run` runs on this thread.
    pub(crate) fn warnings_logged_by(run: impl FnOnce()) -> String {
        #[derive(Clone, Default)]
        struct Log(Arc<Mutex<Vec<u8>>>);

        impl std::io::Write for Log {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if let Ok(mut log) = self.0.lock() {
                    log.extend_from_slice(bytes);
                }
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        let bytes = log.0.lock().map(|log| log.clone()).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[test]
    fn a_warning_is_not_logged_again_after_an_unrelated_change() {
        let mut daemon = boot_daemon();
        let typo = "dnd-default 5 is not a boolean";

        let log = warnings_logged_by(|| {
            let _ = daemon.update(settings_with_cap(100, &[typo]));
            let _ = daemon.update(settings_with_cap(50, &[typo]));
        });

        assert_eq!(log.matches(typo).count(), 1, "{log}");
        assert_eq!(daemon.limits.history_cap, 50);
    }

    #[test]
    fn a_broken_config_edit_keeps_the_current_settings() {
        let dir = std::env::temp_dir().join(format!("ratatoskr-broken-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temporary folder");
        std::fs::write(dir.join("config.toml"), "this is [[[ not toml\n").expect("a file");
        let broken = config::ConfigFile::open(Some(&dir));
        let _ = std::fs::remove_dir_all(&dir);
        let error = broken.load_error().expect("the file is broken").clone();

        let mut daemon = boot_daemon();
        let _ = daemon.update(settings_with_cap(7, &[]));
        let _ = daemon.on_notify(notify_request(1, "slack"));

        let log = warnings_logged_by(|| {
            let _ = daemon.update(Message::Config(midgard_config::Event::Error(error)));
        });

        assert!(log.contains("keeping the current settings"), "{log}");
        assert_eq!(daemon.config.history_cap, 7);
        assert_eq!(daemon.limits.history_cap, 7);
        assert_eq!(daemon.store.history().len(), 1);
    }

    #[test]
    fn limits_carry_the_style_guides_own_numbers() {
        let theme = Theme::default();
        let config = config::NotificationsConfig::default();
        let limits = limits_from(&theme, &config);

        assert_eq!(limits.icon_tile, SIZES.icon_tile);
        assert_eq!(limits.toast_max_stack, 3, "§6: popups stack at most three");
        assert_eq!(
            limits.toast_idle_ms + limits.toast_envelope_ms,
            theme.motion.toast_total(),
            "§6: a default toast's whole life is the theme's toast_total"
        );
        assert_eq!(limits.history_cap, config.history_cap);
    }

    // ------------------------------------------------------------------
    // Daemon::control_state_snapshot — the io.nodetwo.Midgard.Notifications1
    // properties, computed from live daemon state (Stage 9). Emission
    // itself (whether `PropertiesChanged` actually fires) is
    // `dbus::ControlState::changed`'s job, tested in `dbus.rs`; this is
    // only "does the snapshot agree with what `self` says right now".
    // ------------------------------------------------------------------

    fn boot_daemon() -> Daemon {
        let (mut daemon, _boot) = boot_test_daemon();
        daemon.limits.history_cap = 100;
        daemon
    }

    #[test]
    fn a_fresh_daemon_snapshots_all_defaults() {
        let daemon = boot_daemon();
        // A system `config.toml` with `dnd-default = true` would fail this
        // assertion for the wrong reason, so pin the field.
        let mut daemon = daemon;
        daemon.dnd_manual = false;

        assert_eq!(
            daemon.control_state_snapshot(),
            dbus::ControlState {
                notification_count: 0,
                dnd_active: false,
                dnd_manual: false,
                centre_open: false,
            }
        );
    }

    #[test]
    fn the_snapshot_tracks_manual_dnd() {
        let mut daemon = boot_daemon();
        daemon.set_dnd(true);

        let snapshot = daemon.control_state_snapshot();
        assert!(snapshot.dnd_manual);
        assert!(
            snapshot.dnd_active,
            "effective_dnd = manual || recording — manual alone is enough"
        );
    }

    #[test]
    fn the_snapshot_tracks_recording_dnd_independently_of_manual() {
        let mut daemon = boot_daemon();
        daemon.set_recording(
            modules::capture_bridge::RecordingState::default().on_started(),
            None,
        );

        let snapshot = daemon.control_state_snapshot();
        assert!(!snapshot.dnd_manual, "recording never sets the manual flag");
        assert!(snapshot.dnd_active, "recording alone makes DND effective");
    }

    #[test]
    fn the_snapshot_tracks_the_centre_open_flag() {
        let mut daemon = boot_daemon();
        daemon.centre.set_open(true);

        assert!(daemon.control_state_snapshot().centre_open);
    }

    #[test]
    fn the_snapshot_counts_history_not_the_toast_stack() {
        let mut daemon = boot_daemon();
        let _ = daemon.on_notify(notify_request(1, "slack"));
        let _ = daemon.on_notify(notify_request(2, "slack"));

        // Both notifications land in history; the second one replaces
        // slack's toast card in place rather than adding a second one
        // (style guide §6) — so this is the case that actually
        // distinguishes "history length" from "toast stack length".
        assert_eq!(daemon.store.toasts().len(), 1);
        assert_eq!(daemon.control_state_snapshot().notification_count, 2);
    }

    #[test]
    fn sync_control_state_is_a_no_op_before_bus_ready() {
        let daemon = boot_daemon();
        assert!(daemon.connection.is_none());
        assert!(daemon.control_state.is_none());
        // Nothing to assert on the returned `Task` beyond "this does not
        // panic" — `Task` carries no `PartialEq` to compare against
        // `Task::none()`. The real guarantee (no connection means no
        // signal is ever emitted) is exercised live, not here — see the
        // Stage 9 handoff's manual evidence.
        let _ = daemon.sync_control_state();
    }
}
