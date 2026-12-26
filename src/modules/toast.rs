//! The toast stack: the notification card of the Midgard style guide §8,
//! with the popup timing of §6 ("Notification popups"). The guide, at the tag
//! this crate pins:
//! <https://github.com/JorDunn/libmidgard/blob/libmidgard-v2.4.0/design/MIDGARD-STYLE-GUIDE.md>
//!
//! Lifted from `saola-capture::modules::toast` — the interim implementation
//! that repo wrote explicitly to be handed over here — and generalized from
//! its four hardcoded `ToastKind`s onto Stage 4's [`crate::store::Notification`].
//! Three things changed in the move, and each is worth knowing about:
//!
//! - **The state moved out.** Capture's `ToastStack` owned its cards and
//!   their stopwatches; here [`crate::store::Store`] owns both, because the
//!   notification centre (Stage 7) renders the same model. See
//!   `modules/mod.rs` for the two documented deviations from the panel's
//!   module pattern that follow from this.
//! - **The styles moved up.** The card, the icon tile, the life rule and the
//!   buttons are `libmidgard`'s own helpers, on the shell ground, each taking
//!   the card's `alpha`. Nothing in this file names a color, a size or a
//!   duration of its own.
//! - **The timing became per-notification.** Capture's every toast lived
//!   exactly `motion.toast_total`; a real `Notify` call carries its own
//!   `expire_timeout`, and a critical one never expires at all. See "The
//!   three-phase envelope" below.
//!
//! # Time is injected, never read (teaching note)
//!
//! Every `now` in this file is a parameter. `main.rs` reads the real clock
//! in exactly two places — when a `Notify` event arrives and on each
//! animation tick — and passes the `Instant` down. That is what lets every
//! function below be unit-tested against fabricated times rather than
//! `sleep`-ing through a six-second animation.
//!
//! # The three-phase envelope (teaching note)
//!
//! §6 fixes a toast's life at three phases: `motion.toast_in` sliding in
//! while fading in, then a rest span, then `motion.toast_out` fading out in
//! place. The **rest span** is what varies per notification —
//! [`crate::store::expiry_policy`] resolves it from `expire_timeout` and
//! urgency (`-1` → `BEHAVIOUR.toast_idle`; a positive value replaces it; `0`
//! or `Urgency::Critical` → never) — and the entrance and exit bracket it
//! either side. So the card's total life is `toast_in + rest + toast_out`.
//! The two motion timings come from the theme (and are zero under reduced
//! motion); the rest span does not change with the theme.
//!
//! [`card_alpha`] and [`life_fraction`] are that envelope. `libmidgard` owns
//! the arithmetic ([`midgard::motion::toast_alpha_over`] and
//! [`midgard::motion::life_fraction_over`]), and the two functions below are
//! thin adapters: they turn this crate's [`ExpiryPolicy`] (a card that
//! *never* leaves is a freedesktop-notification concept, not a design-system
//! one) into the `rest_ms` those two take.
//!
//! # The slide-in, without a transform (teaching note)
//!
//! §6's "slides in from the right edge, starting 120% of its width away" has
//! no iced 0.14 equivalent — there is no subtree transform, and no subtree
//! opacity either. Capture's two workarounds carry over:
//!
//! - **Travel** is a *leading spacer* that shrinks to zero
//!   ([`slide_offset`]), on the easing of `motion.toast_in` — the same curve
//!   the fade rides, so the slide and fade play as one movement. The toast
//!   surface is declared exactly `sizes.notification_card_width` wide, and a
//!   layer-shell surface has no canvas past its own negotiated size, so a
//!   spacer one card wide pushes the card fully off the surface —
//!   indistinguishable from off-screen. (That is why 100% of the card width
//!   stands in for the guide's 120%: anything past 100% is already
//!   invisible.)
//! - **Opacity** is per-color alpha scaling. `notification_card` takes the
//!   card's own alpha; every color drawn *inside* it is scaled with
//!   [`midgard::ColorExt::with_opacity`] at the same alpha.

use std::time::{Duration, Instant};

use iced::widget::{Space, column, container, image, mouse_area, progress_bar, row, text};
use iced::{Center, Element, Length, Subscription};
use midgard::theme::{BEHAVIOUR, TypeRole};
use midgard::{Chrome, ColorExt, Theme};

use crate::store::{
    ExpiryPolicy, Notification, Store, ToastEntry, Urgency, action_pills, default_action,
    expiry_policy, invoke_action_policy,
};

/// How many lines of body text a card reserves room for.
///
/// A layer-shell surface's height has to be declared *before* iced lays the
/// text out (see `main.rs`'s `sync_toast_surface`), so a card cannot hug a
/// body of unknown length: the height is fixed and the body clips. Two lines
/// is the compromise — it covers the overwhelming majority of real
/// notification bodies, and the notification centre (Stage 7) is where the
/// full text lives when it doesn't. §8 specifies the body's size and leading
/// but not a line count, so this is a local layout decision, not a spec
/// value.
const BODY_LINES: f32 = 2.0;

// ---------------------------------------------------------------------
// The three-phase envelope — pure math over the motion tokens.
// ---------------------------------------------------------------------

/// The entrance-plus-exit bracket around a toast's rest span, in one value:
/// `motion.toast_in + motion.toast_out`. Feeds
/// [`crate::store::Limits::toast_envelope_ms`], which is what keeps
/// [`crate::store::Store::expire_toasts`] from removing a card before its
/// fade-out has played.
pub fn envelope(theme: &Theme) -> Duration {
    let motion = &theme.motion;
    Duration::from_millis(
        u64::from(motion.toast_in.duration) + u64::from(motion.toast_out.duration),
    )
}

/// `Duration` → whole milliseconds, saturating, for the `u32`-millisecond
/// shape `midgard::motion::fraction` takes. A rest span long enough to
/// overflow a `u32` of milliseconds (49 days) is not a real notification,
/// but it is a reachable `expire_timeout`, so it clamps rather than wraps.
fn as_millis_u32(span: Duration) -> u32 {
    u32::try_from(span.as_millis()).unwrap_or(u32::MAX)
}

/// The rest span this notification's card sits still for — its urgency and
/// `expire_timeout` resolved against Midgard's default
/// (`BEHAVIOUR.toast_idle`). A thin wrapper over
/// [`crate::store::expiry_policy`] so no view code has to remember which
/// value is the default. The same in every theme.
pub fn rest_policy(notification: &Notification) -> ExpiryPolicy {
    expiry_policy(
        notification.expire_timeout,
        notification.urgency,
        BEHAVIOUR.toast_idle,
    )
}

/// The card's opacity at `elapsed`: [`midgard::motion::toast_alpha_over`]
/// fed this notification's own rest span — fade in over `motion.toast_in`
/// (on the theme's easing), hold at `1.0` for the rest span, fade out over
/// `motion.toast_out`, then stay at `0.0`.
///
/// [`ExpiryPolicy::Never`] (an urgent card, or an explicit
/// `expire_timeout` of `0`) fades in and then holds at `1.0` forever: §6's
/// "an urgent notification ... never dismisses itself" is about the card leaving,
/// not about it arriving, so the entrance still plays. The theme has no way
/// to say "never" — its rest span is a `u32` of milliseconds — so that one
/// case is the arm below rather than an upstream call.
pub fn card_alpha(theme: &Theme, policy: ExpiryPolicy, elapsed: Duration) -> f32 {
    match policy {
        ExpiryPolicy::After(rest) => {
            midgard::motion::toast_alpha_over(theme, as_millis_u32(rest), elapsed)
        }
        ExpiryPolicy::Never => {
            let entrance = Duration::from_millis(u64::from(theme.motion.toast_in.duration));
            if elapsed < entrance {
                // Still arriving. `toast_alpha` shows the same entrance
                // whatever the rest span, so this borrows the theme's own
                // easing. Under reduced motion `entrance` is zero and the
                // card is solid at once.
                midgard::motion::toast_alpha(theme, elapsed)
            } else {
                // Arrived, and never leaving.
                1.0
            }
        }
    }
}

/// The life rule's remaining fraction at `elapsed`:
/// [`midgard::motion::life_fraction_over`] fed the same rest span
/// [`card_alpha`] gets, so the countdown and the fade stay in step — full
/// through the entrance (nothing to count down yet), draining linearly to
/// `0.0` across the rest span, then empty through the fade-out.
///
/// `None` means **this card has no life rule at all** — §6: "an urgent
/// notification has no life rule and never dismisses itself". A rule that
/// never moves would be a lie about a card that never leaves, so the caller
/// draws nothing rather than a full-width rule.
pub fn life_fraction(theme: &Theme, policy: ExpiryPolicy, elapsed: Duration) -> Option<f32> {
    let ExpiryPolicy::After(rest) = policy else {
        return None;
    };
    Some(midgard::motion::life_fraction_over(
        theme,
        as_millis_u32(rest),
        elapsed,
    ))
}

/// The leading spacer width standing in for §6's `translateX` — a full card
/// width at `elapsed == 0`, shrinking to `0` at `motion.toast_in`, on the
/// easing the theme names for it (the same curve `toast_alpha` fades with).
///
/// See this module's doc comment for why a spacer, and why 100% rather than
/// the style guide's literal 120%.
pub fn slide_offset(theme: &Theme, elapsed: Duration) -> f32 {
    let toast_in = theme.motion.toast_in;
    let travelled = midgard::motion::ease(
        toast_in.easing,
        midgard::motion::fraction(elapsed, toast_in.duration),
    );
    theme.sizes.notification_card_width * (1.0 - travelled)
}

// ---------------------------------------------------------------------
// Surface geometry — pure, and called before any surface exists.
// ---------------------------------------------------------------------

/// The height of a card's text: the header line (title and application name)
/// over [`BODY_LINES`] lines of body. [`card_height`] budgets it and
/// [`card_view`] clips to it.
fn text_block_height(theme: &Theme) -> f32 {
    let size = |role| theme.typography.role(role).size;
    let header = size(TypeRole::BodyStrong).max(size(TypeRole::Meta));
    let line_height = theme.typography.line_height;
    header * line_height
        + theme.sizes.gap_tight
        + size(TypeRole::Secondary) * line_height * BODY_LINES
}

/// One card's declared height, in logical pixels: the icon tile (or the text
/// block, whichever is taller) inside `sizes.popover_padding` on every edge,
/// plus the `sizes.life_rule` strip across the bottom.
///
/// The rule's strip is counted even for a card that has no rule (see
/// [`life_fraction`]) so that a stack of mixed urgencies keeps one rhythm
/// and the surface arithmetic never has to ask about urgency; the urgent
/// card simply leaves that strip empty.
pub fn card_height(theme: &Theme, notification: &Notification) -> f32 {
    let content = text_block_height(theme).max(theme.sizes.icon_tile);

    // Stage 6 ("Actions"): one extra row, `sizes.hit_target_bar` tall (the
    // same fixed height `midgard::widget::pill_button_faded` declares
    // its buttons at — see `pills_row` below), a
    // `sizes.gap_tight` below the icon/text row — only when this
    // notification actually has a pill to show (the `"default"` action
    // never renders one; see `store::action_pills`). Zero-height when there
    // are none, so a card with no actions is exactly the Stage 5 height.
    let pills_height = if action_pills(notification).next().is_some() {
        theme.sizes.gap_tight + theme.sizes.hit_target_bar
    } else {
        0.0
    };

    theme.sizes.popover_padding * 2.0 + content + pills_height + theme.sizes.life_rule
}

/// The toast surface's declared height for the whole stack: every card's
/// height plus one `sizes.island_gap` between each pair. Zero for an empty
/// stack — `main.rs` unmaps the surface entirely at that point rather than
/// mapping a zero-height one.
pub fn stack_height(theme: &Theme, toasts: &[ToastEntry]) -> u32 {
    if toasts.is_empty() {
        return 0;
    }
    let cards: f32 = toasts
        .iter()
        .map(|toast| card_height(theme, &toast.notification))
        .sum();
    let gaps = (toasts.len() - 1) as f32 * theme.sizes.island_gap;
    (cards + gaps).round() as u32
}

// ---------------------------------------------------------------------
// The module: state, messages, update, view, subscription.
// ---------------------------------------------------------------------

/// How often the stack redraws while at least one card is on screen:
/// `BEHAVIOUR.frame`, the shared redraw cadence of every animated Midgard
/// surface.
///
/// AGENTS.md's "every module maps to a signal, never a poll" has exactly one
/// documented exception, and this is it: §6's motion cannot be expressed as
/// an event, so a card that is sliding, fading or draining its life rule has
/// to be repainted on a timer. The gate is what keeps it an animation rather
/// than a poll — [`Toasts::subscription`] returns `Subscription::none()`
/// whenever the stack is empty, which is almost all of a desktop's day.
pub const REDRAW_INTERVAL: Duration = Duration::from_millis(BEHAVIOUR.frame as u64);

/// The toast stack's own message type, nested into `main.rs`'s outer
/// `Message` as `Message::Toast(..)`.
///
/// No longer `Copy` as of Stage 6: [`Message::ActionClicked`] carries an
/// owned action key, cloned out of the notification's own `actions` list at
/// `card_view` build time (an `Element<'a, Message>`'s `on_press` value has
/// to be `'static`-free of `notification`'s own borrow, so it can't hold a
/// `&'a str`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// One [`REDRAW_INTERVAL`] elapsed. Carries no timestamp: `main.rs`
    /// passes the `now` it read alongside the message, the same
    /// "Tick wakes the update, it doesn't carry the clock" shape
    /// saola-capture's toast and flash modules use.
    Tick,
    /// The pointer entered a card. Pauses **that card only** — §6's "hover
    /// pauses both" reads naturally as "the one you are pointing at", and
    /// per-card pause is what a `mouse_area` around a single card can
    /// express without the stack having to know which card is "the" one.
    Hovered(u32),
    /// The pointer left a card. Resumes that card's clock.
    Unhovered(u32),
    /// A card was clicked outside any action pill. Dismisses the card
    /// (reason 2) unless the notification declared a `"default"` action, in
    /// which case this behaves exactly like [`Message::ActionClicked`] with
    /// that action's key (PLAN.md Stage 6: "the `default`
    /// action key renders no pill; it fires on card click").
    Clicked(u32),
    /// One action pill was clicked — carries the notification id and the
    /// action's own key (never `"default"`; that key has no pill — see
    /// [`Message::Clicked`]). Emits `ActionInvoked(id, key)` and then
    /// dismisses the toast (reason 2) unless the notification is
    /// `resident` (`store::invoke_action_policy`).
    ActionClicked(u32, String),
}

/// What a [`Message`] asks `main.rs` to do beyond the store mutation
/// [`Toasts::update`] has already made — the "return a value, not a `Task`"
/// shape saola-panel's `popover::Action` uses, for the same reason: it keeps
/// the decision unit-testable without a compositor or a bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    /// These notifications just left the screen, and why. `main.rs` emits
    /// `NotificationClosed(id, reason)` for each and resyncs the surface.
    /// Never empty — [`Toasts::update`] returns [`Action::None`] instead.
    Closed {
        ids: Vec<u32>,
        reason: crate::store::CloseReason,
    },
    /// Stage 6: an action was invoked — either a pill
    /// ([`Message::ActionClicked`]), or the card's own `"default"` action
    /// firing on click. `main.rs` always emits `ActionInvoked(id, key)`;
    /// `closed` is [`crate::store::invoke_action_policy`]'s answer, already
    /// applied to the store by the time this is returned (the toast is
    /// already gone from `Store::toasts()` if `closed` is `true`) — `closed`
    /// tells `main.rs` whether to *also* emit `NotificationClosed(id, 2)`.
    Invoked {
        id: u32,
        key: String,
        closed: bool,
    },
}

/// The toast surface's state.
///
/// Deliberately tiny: the cards, their clocks and the replace policy all
/// live in [`Store`] (the notification centre renders the same model — see
/// `modules/mod.rs`). What is genuinely view-level, and therefore lives
/// here, is which card the pointer is inside.
#[derive(Debug, Default)]
pub struct Toasts {
    hovered: Option<u32>,
}

impl Toasts {
    /// Which card the pointer is currently inside, if any.
    ///
    /// `main.rs` needs this on the `Notify` path: style guide §6 says a
    /// second notification from an app already on screen "replaces its card
    /// and resets the clock", and a reset stopwatch is a *running* stopwatch
    /// — so a card replaced under a stationary pointer would silently start
    /// counting down again, with no `Hovered` message coming (the pointer
    /// never moved, so it never re-entered anything). The daemon re-pauses
    /// that card itself; this is how it knows to.
    pub fn hovered(&self) -> Option<u32> {
        self.hovered
    }

    /// Folds one message into the store and reports what the daemon still
    /// has to do about it.
    pub fn update(
        &mut self,
        message: Message,
        store: &mut Store,
        limits: &crate::store::Limits,
        now: Instant,
    ) -> Action {
        match message {
            Message::Tick => {
                let ids = store.expire_toasts(now, limits);
                if ids.is_empty() {
                    Action::None
                } else {
                    Action::Closed {
                        ids,
                        reason: crate::store::CloseReason::Expired,
                    }
                }
            }
            Message::Hovered(id) => {
                self.hovered = Some(id);
                store.pause_toast(id, now);
                Action::None
            }
            Message::Unhovered(id) => {
                if self.hovered == Some(id) {
                    self.hovered = None;
                }
                store.resume_toast(id, now);
                Action::None
            }
            // A notification carrying a `"default"` action fires it instead
            // of dismissing — PLAN.md Stage 6: "the
            // `default` action key renders no pill; it fires on card
            // click." A card with no `"default"` action dismisses exactly
            // as it always has.
            Message::Clicked(id) => {
                let Some(entry) = store.toasts().iter().find(|t| t.notification.id == id) else {
                    return Action::None;
                };
                match default_action(&entry.notification) {
                    Some(action) => {
                        let key = action.key.clone();
                        self.invoke(store, id, key)
                    }
                    None => {
                        if self.hovered == Some(id) {
                            self.hovered = None;
                        }
                        if store.dismiss_toast(id) {
                            Action::Closed {
                                ids: vec![id],
                                reason: crate::store::CloseReason::UserDismissed,
                            }
                        } else {
                            Action::None
                        }
                    }
                }
            }

            Message::ActionClicked(id, key) => self.invoke(store, id, key),
        }
    }

    /// The shared body of an action firing, whether that's a pill
    /// ([`Message::ActionClicked`]) or a `"default"` action triggered by
    /// [`Message::Clicked`]: apply [`crate::store::invoke_action_policy`] to
    /// this notification's `resident` flag, dismiss the toast if the policy
    /// says to, and report both back to `main.rs` as one
    /// [`Action::Invoked`].
    ///
    /// A pill click cannot land here for an `id` the store no longer has —
    /// the pill only exists inside that notification's own `card_view` — but
    /// a defensive `None` is still cheaper than an `unwrap`, per AGENTS.md's
    /// no-panics rule.
    fn invoke(&mut self, store: &mut Store, id: u32, key: String) -> Action {
        let Some(entry) = store.toasts().iter().find(|t| t.notification.id == id) else {
            return Action::None;
        };
        let policy = invoke_action_policy(entry.notification.resident);

        if self.hovered == Some(id) {
            self.hovered = None;
        }
        if policy.close_after {
            store.dismiss_toast(id);
        }

        Action::Invoked {
            id,
            key,
            closed: policy.close_after,
        }
    }

    /// The stack, newest card on top.
    ///
    /// An empty stack renders as nothing. `main.rs` unmaps the surface
    /// entirely at that point, so this arm is defensive: the frame between
    /// "the last card expired" and "the compositor destroyed the surface"
    /// still has to draw something.
    pub fn view<'a>(&self, theme: &Theme, store: &'a Store, now: Instant) -> Element<'a, Message> {
        let toasts = store.toasts();
        if toasts.is_empty() {
            return Space::new().into();
        }

        let mut stack = column![].spacing(theme.sizes.island_gap);
        // `.rev()` because `Store` keeps its stack oldest-first: the newest
        // card belongs directly under the panel, where the eye already is,
        // with older ones pushed down.
        for entry in toasts.iter().rev() {
            stack = stack.push(sliding_card(theme, entry, now));
        }
        stack.into()
    }

    /// Ticks only while a card is on screen — see [`REDRAW_INTERVAL`] for
    /// why this subscription exists at all and why the gate is the whole
    /// point of it.
    pub fn subscription(&self, store: &Store) -> Subscription<Message> {
        if store.toasts().is_empty() {
            Subscription::none()
        } else {
            iced::time::every(REDRAW_INTERVAL).map(|_instant| Message::Tick)
        }
    }
}

/// One card at its current point in the §6 envelope, behind the shrinking
/// leading spacer that stands in for the slide-in, wrapped in the
/// `mouse_area` that carries hover and click.
fn sliding_card<'a>(theme: &Theme, entry: &'a ToastEntry, now: Instant) -> Element<'a, Message> {
    let policy = rest_policy(&entry.notification);
    let elapsed = entry.stopwatch.elapsed(now);
    let alpha = card_alpha(theme, policy, elapsed);
    let life = life_fraction(theme, policy, elapsed);
    let id = entry.notification.id;

    let slid = row![
        Space::new().width(Length::Fixed(slide_offset(theme, elapsed).max(0.0))),
        card_view(theme, &entry.notification, alpha, life),
    ];

    mouse_area(slid)
        .on_press(Message::Clicked(id))
        .on_enter(Message::Hovered(id))
        .on_exit(Message::Unhovered(id))
        .into()
}

/// §8's notification card, as a function of the notification alone.
///
/// **Kept free of toast state on purpose.** Stage 6 adds the action pills
/// inside this function, and Stage 7's notification centre renders the same
/// card for a history row — so everything that varies over a *toast's*
/// lifetime arrives as a parameter (`alpha` from [`card_alpha`], `life` from
/// [`life_fraction`]) rather than being read off a `ToastEntry` this
/// function cannot see. A caller with no animation to show passes
/// `alpha = 1.0` and `life = None`.
pub fn card_view<'a>(
    theme: &Theme,
    notification: &'a Notification,
    alpha: f32,
    life: Option<f32>,
) -> Element<'a, Message> {
    let title = theme.typography.role(TypeRole::BodyStrong);
    let meta = theme.typography.role(TypeRole::Meta);
    let secondary_style = theme.typography.role(TypeRole::Secondary);
    let leading = iced::widget::text::LineHeight::Relative(theme.typography.line_height);

    // iced 0.14 has no subtree opacity, so the card's fade is applied to
    // every color it paints, one at a time — the same trick
    // `midgard::style::container::notification_card` performs on the card's
    // own chrome. The colors are the shell ground's, so light and dark follow
    // the theme.
    let ground = &theme.ground(Chrome::Shell).text;
    let primary = ground.primary.with_opacity(alpha);
    let secondary = ground.secondary.with_opacity(alpha);
    let tertiary = ground.tertiary.with_opacity(alpha);

    let header = row![
        text(&notification.summary)
            .font(midgard::convert::font(theme, TypeRole::BodyStrong))
            .size(title.size)
            .line_height(leading)
            .color(primary),
        Space::new().width(Length::Fill),
        text(&notification.app_name)
            .font(midgard::convert::font(theme, TypeRole::Meta))
            .size(meta.size)
            .line_height(leading)
            .color(tertiary),
    ]
    .align_y(Center);

    let body = text(&notification.body)
        .font(midgard::convert::font(theme, TypeRole::Secondary))
        .size(secondary_style.size)
        .line_height(leading)
        .color(secondary);

    // The text block is given exactly the height `card_height` budgeted for
    // it and clipped, because a layer-shell surface's height is declared
    // before iced ever measures this text (see `card_height`): a body longer
    // than `BODY_LINES` must be cut off rather than push the card past the
    // surface it was sized for.
    let text_block = container(column![header, body].spacing(theme.sizes.gap_tight))
        .width(Length::Fill)
        .height(Length::Fixed(text_block_height(theme)))
        .clip(true);

    let icon_and_text = row![icon_tile(theme, notification, alpha), text_block]
        .spacing(theme.sizes.pill_gap)
        .align_y(Center);

    // Stage 6: action pills sit below the body, inside the same padding as
    // the icon/text row above them — `pills_row` returns `None` when this
    // notification has no non-`"default"` action (`store::action_pills`),
    // so a card with none is laid out exactly as it was in Stage 5.
    let mut inner = column![icon_and_text].spacing(theme.sizes.gap_tight);
    if let Some(pills) = pills_row(theme, notification, alpha) {
        inner = inner.push(pills);
    }
    let content = container(inner).padding(theme.sizes.popover_padding);

    let card = container(column![content, life_rule(theme, life, alpha)])
        .width(Length::Fixed(theme.sizes.notification_card_width))
        .height(Length::Fixed(card_height(theme, notification)))
        .clip(true);

    // §8's urgent card: a ring in the accent and no life rule.
    if notification.urgency == Urgency::Critical {
        card.style(midgard::style::container::notification_card_urgent(
            theme,
            Chrome::Shell,
            alpha,
        ))
        .into()
    } else {
        card.style(midgard::style::container::notification_card(
            theme,
            Chrome::Shell,
            alpha,
        ))
        .into()
    }
}

/// §8's icon tile (`sizes.icon_tile`): the notification's own decoded image
/// if it had
/// one, otherwise the themed tile with a generic glyph in it.
fn icon_tile<'a>(theme: &Theme, notification: &Notification, alpha: f32) -> Element<'a, Message> {
    let size = theme.sizes.icon_tile;

    let inner: Element<'a, Message> = match &notification.image {
        // `store::parse_hints` already downsampled this to `sizes.icon_tile`
        // and built a `Handle::from_rgba` (the one handle variant iced's
        // renderer resolves synchronously — see that function's own notes).
        Some(handle) => image(handle.clone())
            .width(Length::Fixed(size))
            .height(Length::Fixed(size))
            .content_fit(iced::ContentFit::Cover)
            .into(),
        None => midgard::icon(
            theme,
            midgard::Icon::Info,
            theme.sizes.icon_menu,
            theme.ground(Chrome::Shell).text.primary.with_opacity(alpha),
        )
        .into(),
    };

    container(inner)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .align_x(Center)
        .align_y(Center)
        .style(midgard::style::notification::icon_tile(
            theme,
            Chrome::Shell,
            alpha,
        ))
        .clip(true)
        .into()
}

/// §8's life rule across the bottom (`sizes.life_rule`), or an empty strip of
/// the same
/// height when this card has no rule (see [`life_fraction`]) — the empty
/// strip is what keeps an urgent card exactly as tall as a normal one.
fn life_rule<'a>(theme: &Theme, life: Option<f32>, alpha: f32) -> Element<'a, Message> {
    let girth = theme.sizes.life_rule;
    match life {
        Some(remaining) => progress_bar(0.0..=1.0, remaining)
            .length(Length::Fill)
            .girth(Length::Fixed(girth))
            .style(midgard::style::notification::life_rule(
                theme,
                Chrome::Shell,
                alpha,
            ))
            .into(),
        None => Space::new().height(Length::Fixed(girth)).into(),
    }
}

/// Style guide §8's optional buttons at rest, one per non-`"default"`
/// action ([`action_pills`]) in `Notify`'s own order. `None` when this
/// notification has none, so [`card_view`] can skip the row entirely — its
/// height budget ([`card_height`]) agrees, so a card with no actions never
/// reserves space for a row it doesn't draw.
fn pills_row<'a>(
    theme: &Theme,
    notification: &'a Notification,
    alpha: f32,
) -> Option<Element<'a, Message>> {
    let mut pills = action_pills(notification).peekable();
    pills.peek()?;

    let mut r = row![].spacing(theme.sizes.pill_gap);
    for action in pills {
        // `emphasized: false` is the button at rest. `alpha` is the card's
        // own fade: iced 0.14 has no subtree opacity, so it has to be told.
        r = r.push(midgard::widget::pill_button_faded(
            theme,
            Chrome::Shell,
            &action.label,
            Some(Message::ActionClicked(notification.id, action.key.clone())),
            false,
            alpha,
        ));
    }
    Some(r.into())
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    fn theme() -> Theme {
        Theme::default()
    }

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    /// A notification with everything a card needs and nothing surprising.
    fn notification(id: u32, urgency: Urgency, expire_timeout: i32) -> Notification {
        Notification {
            id,
            app_name: "test-app".to_string(),
            app_icon: String::new(),
            summary: "Summary".to_string(),
            body: "Body".to_string(),
            actions: Vec::new(),
            urgency,
            image: None,
            expire_timeout,
            transient: false,
            resident: false,
            posted_at: SystemTime::UNIX_EPOCH,
        }
    }

    fn entry(id: u32) -> ToastEntry {
        ToastEntry {
            notification: notification(id, Urgency::Normal, -1),
            stopwatch: crate::store::Stopwatch::started(Instant::now()),
        }
    }

    // -- the envelope -------------------------------------------------------

    #[test]
    fn envelope_is_the_entrance_plus_the_exit() {
        let t = theme();
        assert_eq!(
            envelope(&t),
            ms(u64::from(t.motion.toast_in.duration) + u64::from(t.motion.toast_out.duration))
        );
    }

    #[test]
    fn a_default_toasts_whole_life_is_the_style_guides_total() {
        let t = theme();
        let policy = rest_policy(&notification(1, Urgency::Normal, -1));
        let ExpiryPolicy::After(rest) = policy else {
            panic!("a normal notification with expire_timeout -1 expires");
        };
        assert_eq!(
            rest + envelope(&t),
            ms(u64::from(t.motion.toast_total())),
            "§6: entrance + 5 s rest + exit == the theme's toast_total"
        );
    }

    #[test]
    fn rest_policy_follows_urgency_and_expire_timeout() {
        assert_eq!(
            rest_policy(&notification(1, Urgency::Normal, -1)),
            ExpiryPolicy::After(ms(u64::from(BEHAVIOUR.toast_idle)))
        );
        assert_eq!(
            rest_policy(&notification(1, Urgency::Normal, 2000)),
            ExpiryPolicy::After(ms(2000))
        );
        assert_eq!(
            rest_policy(&notification(1, Urgency::Normal, 0)),
            ExpiryPolicy::Never
        );
        assert_eq!(
            rest_policy(&notification(1, Urgency::Critical, -1)),
            ExpiryPolicy::Never
        );
    }

    // -- card_alpha ---------------------------------------------------------

    /// [`card_alpha`] must agree with `libmidgard`'s own envelope wherever
    /// that can express the same thing. It holds by construction —
    /// `card_alpha` *calls* `toast_alpha_over` — so this is a regression
    /// guard on the adapter: it fails if this crate ever stops feeding the
    /// library the rest span the policy resolved (see
    /// [`the_rest_span_policy_is_what_reaches_the_themes_envelope`]).
    #[test]
    fn card_alpha_matches_the_theme_for_a_default_rest_span() {
        let t = theme();
        let policy = ExpiryPolicy::After(ms(u64::from(BEHAVIOUR.toast_idle)));
        for millis in [
            0, 1, 175, 349, 350, 351, 2500, 5349, 5350, 5900, 6349, 6350, 9000,
        ] {
            let elapsed = ms(millis);
            assert_eq!(
                card_alpha(&t, policy, elapsed),
                midgard::motion::toast_alpha(&t, elapsed),
                "diverged from the theme's §6 envelope at {millis} ms"
            );
        }
    }

    #[test]
    fn card_alpha_fades_in_then_holds_forever_for_a_card_that_never_leaves() {
        let t = theme();
        let in_ms = u64::from(t.motion.toast_in.duration);

        assert_eq!(card_alpha(&t, ExpiryPolicy::Never, ms(0)), 0.0);
        assert_eq!(card_alpha(&t, ExpiryPolicy::Never, ms(in_ms)), 1.0);
        assert_eq!(
            card_alpha(&t, ExpiryPolicy::Never, Duration::from_secs(3600)),
            1.0,
            "an urgent card never fades out"
        );
    }

    #[test]
    fn card_alpha_fades_out_over_the_exit_after_a_custom_rest_span() {
        let t = theme();
        let in_ms = u64::from(t.motion.toast_in.duration);
        let out_ms = u64::from(t.motion.toast_out.duration);
        let policy = ExpiryPolicy::After(ms(2000));

        assert_eq!(
            card_alpha(&t, policy, ms(in_ms + 1000)),
            1.0,
            "still at rest"
        );
        assert_eq!(
            card_alpha(&t, policy, ms(in_ms + 2000)),
            1.0,
            "the fade-out has not started yet"
        );
        let mid = card_alpha(&t, policy, ms(in_ms + 2000 + out_ms / 2));
        assert!(mid > 0.0 && mid < 1.0, "half-faded, got {mid}");
        assert_eq!(card_alpha(&t, policy, ms(in_ms + 2000 + out_ms)), 0.0);
    }

    // -- life_fraction ------------------------------------------------------

    /// The rest span a notification's own `expire_timeout` resolves to is
    /// what reaches the theme's envelope — the one thing the adapter
    /// functions can get wrong now that the arithmetic is upstream. A
    /// two-second `expire_timeout` must produce the theme's answers *for a
    /// two-second rest span*, not for `motion.toast_idle`.
    #[test]
    fn the_rest_span_policy_is_what_reaches_the_themes_envelope() {
        let t = theme();
        let policy = rest_policy(&notification(1, Urgency::Normal, 2000));
        assert_eq!(policy, ExpiryPolicy::After(ms(2000)));

        for millis in [0, 175, 350, 1000, 2349, 2350, 2900, 3350, 9000] {
            let elapsed = ms(millis);
            assert_eq!(
                card_alpha(&t, policy, elapsed),
                midgard::motion::toast_alpha_over(&t, 2000, elapsed),
                "the card's fade ignored the notification's own rest span at {millis} ms"
            );
            assert_eq!(
                life_fraction(&t, policy, elapsed),
                Some(midgard::motion::life_fraction_over(&t, 2000, elapsed)),
                "the life rule ignored the notification's own rest span at {millis} ms"
            );
        }
    }

    #[test]
    fn life_fraction_matches_the_theme_for_a_default_rest_span() {
        let t = theme();
        let policy = ExpiryPolicy::After(ms(u64::from(BEHAVIOUR.toast_idle)));
        for millis in [0, 1, 349, 350, 351, 2850, 5349, 5350, 5900, 6350, 9000] {
            let elapsed = ms(millis);
            assert_eq!(
                life_fraction(&t, policy, elapsed),
                Some(midgard::motion::life_fraction(&t, elapsed)),
                "diverged from the theme's §6 life rule at {millis} ms"
            );
        }
    }

    #[test]
    fn a_card_that_never_leaves_has_no_life_rule() {
        let t = theme();
        assert_eq!(life_fraction(&t, ExpiryPolicy::Never, ms(0)), None);
        assert_eq!(
            life_fraction(&t, ExpiryPolicy::Never, Duration::from_secs(3600)),
            None
        );
    }

    #[test]
    fn life_fraction_drains_across_a_custom_rest_span() {
        let t = theme();
        let in_ms = u64::from(t.motion.toast_in.duration);
        let policy = ExpiryPolicy::After(ms(2000));

        assert_eq!(life_fraction(&t, policy, ms(0)), Some(1.0));
        assert_eq!(
            life_fraction(&t, policy, ms(in_ms)),
            Some(1.0),
            "full through the entrance — nothing to count down yet"
        );
        let half = life_fraction(&t, policy, ms(in_ms + 1000)).expect("a normal card has a rule");
        assert!((half - 0.5).abs() < 0.01, "got {half}");
        assert_eq!(life_fraction(&t, policy, ms(in_ms + 2000)), Some(0.0));
        assert_eq!(life_fraction(&t, policy, ms(in_ms + 9000)), Some(0.0));
    }

    // -- slide_offset -------------------------------------------------------

    #[test]
    fn slide_offset_travels_a_full_card_width_over_the_entrance() {
        let t = theme();
        assert_eq!(slide_offset(&t, ms(0)), t.sizes.notification_card_width);
        assert_eq!(
            slide_offset(&t, ms(u64::from(t.motion.toast_in.duration))),
            0.0
        );
        assert_eq!(
            slide_offset(&t, Duration::from_secs(60)),
            0.0,
            "the card stays put once it has arrived"
        );

        let quarter = slide_offset(&t, ms(u64::from(t.motion.toast_in.duration) / 4));
        let half = slide_offset(&t, ms(u64::from(t.motion.toast_in.duration) / 2));
        assert!(
            quarter > half && half > 0.0,
            "travel is monotonic: {quarter} then {half}"
        );
    }

    /// Both built-in themes ease the entrance out: the card covers more than
    /// half its travel in the first half of `motion.toast_in`, so what is
    /// *left* at the midpoint is less than half a card width. A linear slide
    /// would leave exactly half.
    #[test]
    fn the_slide_eases_out_rather_than_travelling_linearly() {
        let t = theme();
        let half_way = slide_offset(&t, ms(u64::from(t.motion.toast_in.duration) / 2));
        let linear = t.sizes.notification_card_width / 2.0;

        assert!(
            half_way < linear,
            "an eased entrance is past halfway at the halfway point: {half_way} >= {linear}"
        );
        assert_eq!(
            half_way,
            t.sizes.notification_card_width
                * (1.0
                    - midgard::motion::ease(
                        t.motion.toast_in.easing,
                        midgard::motion::fraction(
                            ms(u64::from(t.motion.toast_in.duration) / 2),
                            t.motion.toast_in.duration
                        )
                    )),
            "the slide rides the theme's own curve, not a local one"
        );
    }

    // -- surface geometry ---------------------------------------------------

    #[test]
    fn a_card_is_tall_enough_for_its_tile_its_text_and_its_rule() {
        let t = theme();
        let height = card_height(&t, &notification(1, Urgency::Normal, -1));
        let floor = t.sizes.popover_padding * 2.0 + t.sizes.icon_tile + t.sizes.life_rule;
        assert!(
            height >= floor,
            "a card must clear its own padding, tile and rule: {height} < {floor}"
        );
    }

    #[test]
    fn an_urgent_card_is_the_same_height_as_a_normal_one() {
        let t = theme();
        assert_eq!(
            card_height(&t, &notification(1, Urgency::Critical, -1)),
            card_height(&t, &notification(2, Urgency::Normal, -1)),
            "a missing life rule must not change the stack's rhythm"
        );
    }

    #[test]
    fn an_empty_stack_has_no_height() {
        assert_eq!(stack_height(&theme(), &[]), 0);
    }

    #[test]
    fn each_extra_card_adds_its_height_and_one_gap() {
        let t = theme();
        let one = stack_height(&t, &[entry(1)]);
        let two = stack_height(&t, &[entry(1), entry(2)]);
        let three = stack_height(&t, &[entry(1), entry(2), entry(3)]);

        let card = card_height(&t, &notification(1, Urgency::Normal, -1));
        let step = (card + t.sizes.island_gap).round() as u32;
        assert_eq!(two - one, step);
        assert_eq!(three - two, step);
    }

    #[test]
    fn a_card_with_action_pills_is_taller_than_one_without() {
        let t = theme();
        let plain = notification(1, Urgency::Normal, -1);
        let with_pills = Notification {
            actions: vec![action("yes", "Yes"), action("no", "No")],
            ..notification(2, Urgency::Normal, -1)
        };
        assert!(
            card_height(&t, &with_pills) > card_height(&t, &plain),
            "the pill row must widen the card's declared height, or the surface clips it"
        );
    }

    #[test]
    fn a_card_whose_only_action_is_default_is_the_same_height_as_one_with_none() {
        // "default" never renders a pill, so it must not reserve the pill
        // row's height either.
        let t = theme();
        let plain = notification(1, Urgency::Normal, -1);
        let default_only = Notification {
            actions: vec![action("default", "Open")],
            ..notification(2, Urgency::Normal, -1)
        };
        assert_eq!(card_height(&t, &plain), card_height(&t, &default_only));
    }

    // -- action policy (Stage 6) ---------------------------------------------

    fn action(key: &str, label: &str) -> crate::store::Action {
        crate::store::Action {
            key: key.to_string(),
            label: label.to_string(),
        }
    }

    fn limits() -> crate::store::Limits {
        crate::store::Limits {
            icon_tile: 36.0,
            toast_idle_ms: 5000,
            toast_envelope_ms: 0,
            toast_max_stack: 3,
            history_cap: 100,
        }
    }

    /// A `Store` with exactly one toast on screen: `notification`, pushed
    /// as a brand-new, unsuppressed `Notify` call.
    fn store_with(notification: Notification) -> Store {
        let mut store = Store::new();
        store.notify(notification, 0, false, Instant::now(), &limits());
        store
    }

    #[test]
    fn clicking_a_card_with_no_default_action_dismisses_it() {
        let mut toasts = Toasts::default();
        let mut store = store_with(notification(1, Urgency::Normal, -1));

        let result = toasts.update(Message::Clicked(1), &mut store, &limits(), Instant::now());

        assert_eq!(
            result,
            Action::Closed {
                ids: vec![1],
                reason: crate::store::CloseReason::UserDismissed,
            }
        );
        assert!(
            store.toasts().is_empty(),
            "the card must actually leave the stack, not just report that it should"
        );
    }

    #[test]
    fn clicking_a_card_with_a_default_action_invokes_it_instead_of_dismissing() {
        let n = Notification {
            actions: vec![action("default", "Open")],
            ..notification(1, Urgency::Normal, -1)
        };
        let mut toasts = Toasts::default();
        let mut store = store_with(n);

        let result = toasts.update(Message::Clicked(1), &mut store, &limits(), Instant::now());

        assert_eq!(
            result,
            Action::Invoked {
                id: 1,
                key: "default".to_string(),
                closed: true,
            }
        );
        assert!(
            store.toasts().is_empty(),
            "a non-resident notification's toast closes once its action fires"
        );
    }

    #[test]
    fn clicking_a_resident_card_s_default_action_invokes_it_without_closing() {
        let n = Notification {
            actions: vec![action("default", "Open")],
            resident: true,
            ..notification(1, Urgency::Normal, -1)
        };
        let mut toasts = Toasts::default();
        let mut store = store_with(n);

        let result = toasts.update(Message::Clicked(1), &mut store, &limits(), Instant::now());

        assert_eq!(
            result,
            Action::Invoked {
                id: 1,
                key: "default".to_string(),
                closed: false,
            }
        );
        assert_eq!(
            store.toasts().len(),
            1,
            "a resident notification's toast stays on screen after its action fires"
        );
    }

    #[test]
    fn clicking_an_action_pill_invokes_its_own_key_and_closes_a_non_resident_toast() {
        let n = Notification {
            actions: vec![action("yes", "Yes"), action("no", "No")],
            ..notification(1, Urgency::Normal, -1)
        };
        let mut toasts = Toasts::default();
        let mut store = store_with(n);

        let result = toasts.update(
            Message::ActionClicked(1, "no".to_string()),
            &mut store,
            &limits(),
            Instant::now(),
        );

        assert_eq!(
            result,
            Action::Invoked {
                id: 1,
                key: "no".to_string(),
                closed: true,
            }
        );
        assert!(store.toasts().is_empty());
    }

    #[test]
    fn clicking_an_action_pill_on_a_resident_toast_leaves_it_on_screen() {
        let n = Notification {
            actions: vec![action("yes", "Yes")],
            resident: true,
            ..notification(1, Urgency::Normal, -1)
        };
        let mut toasts = Toasts::default();
        let mut store = store_with(n);

        let result = toasts.update(
            Message::ActionClicked(1, "yes".to_string()),
            &mut store,
            &limits(),
            Instant::now(),
        );

        assert_eq!(
            result,
            Action::Invoked {
                id: 1,
                key: "yes".to_string(),
                closed: false,
            }
        );
        assert_eq!(store.toasts().len(), 1);
    }

    #[test]
    fn action_clicked_for_a_toast_no_longer_on_screen_is_a_no_op() {
        // Defensive: nothing in `card_view` can produce this (the pill only
        // exists inside its own notification's card), but AGENTS.md's
        // no-panics rule means a stale id must degrade quietly rather than
        // `unwrap` on a lookup that came back empty.
        let mut toasts = Toasts::default();
        let mut store = Store::new();

        let result = toasts.update(
            Message::ActionClicked(1, "yes".to_string()),
            &mut store,
            &limits(),
            Instant::now(),
        );

        assert_eq!(result, Action::None);
    }

    #[test]
    fn invoking_an_action_clears_hover_state_for_that_card() {
        let n = Notification {
            actions: vec![action("yes", "Yes")],
            ..notification(1, Urgency::Normal, -1)
        };
        let mut toasts = Toasts::default();
        let mut store = store_with(n);
        let now = Instant::now();

        toasts.update(Message::Hovered(1), &mut store, &limits(), now);
        assert_eq!(toasts.hovered(), Some(1));

        toasts.update(
            Message::ActionClicked(1, "yes".to_string()),
            &mut store,
            &limits(),
            now,
        );
        assert_eq!(
            toasts.hovered(),
            None,
            "the card the pointer was on just left the screen"
        );
    }
}
