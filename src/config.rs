//! The daemon's settings: the `[notifications]` table of
//! `~/.config/midgard/config.toml`.
//!
//! # Who does what (teaching note)
//!
//! All Midgard apps share that one file, and each owns one table in it. The
//! `midgard-config` crate finds the file, parses it, picks our table out and
//! tells the running daemon when the table changes. This module only says what
//! the table *means*. The two meet in [`Settings`], the type the crate fills
//! in through serde's `Deserialize` trait:
//!
//! ```toml
//! [notifications]
//! dnd-default = false
//! history-cap = 100
//! critical-bypasses-dnd = true
//! ```
//!
//! # Why the table is walked by hand
//!
//! `#[derive(Deserialize)]` stops at the first value that doesn't fit, and
//! `midgard-config` treats the table as one value, so it then has nothing but
//! the defaults to give: one typo in `history-cap` would also throw away
//! `dnd-default`. So [`Settings`] has a hand-written `Deserialize` that accepts
//! any table ([`toml::Table`]) and walks it key by key.
//!
//! # Warnings are values, not log calls
//!
//! The crate deserializes the table every time it looks at the file, which is
//! more often than the settings change. A parser that logged would repeat
//! itself, so it collects its warnings in [`Settings::warnings`] and the caller
//! logs them: all of them at start-up ([`ConfigFile::startup_report`]), and
//! after that only the new ones ([`new_warnings`]).
//!
//! # Resilience rules (binding — AGENTS.md's Config bullet)
//!
//! - No file, or no `[notifications]` in it: the defaults, silently.
//! - A file that is not valid TOML (or `notifications` is not a table): one
//!   warning with the file and the line. At start-up the daemon uses the
//!   defaults; a running daemon keeps the settings it has.
//! - One bad value: a warning, and only that setting gets its default.
//! - A `notifications.toml` from before the shared file: never read, converted
//!   or deleted. One line at start-up says where the settings live now
//!   ([`leftover_file_warning`]).
//!
//! Unknown keys are ignored silently. That includes `[notifications.apps]`,
//! which is reserved for per-app rules.

use std::ffi::OsString;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use iced::Subscription;
use iced::futures::{Stream, stream};
use midgard_config::{Config, ConfigError, Event, Loaded};
use serde::{Deserialize, Deserializer};
use toml::Table;

/// The default `history-cap` — the maximum number of notifications kept in
/// the in-memory history.
pub const DEFAULT_HISTORY_CAP: usize = 100;

/// The highest `history-cap` the daemon accepts.
pub const MAX_HISTORY_CAP: usize = 1000;

/// The table in `config.toml` that belongs to this daemon.
const TABLE: &str = "notifications";

/// The settings, resolved to typed values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotificationsConfig {
    /// `dnd-default` — whether manual do-not-disturb is on at start-up. Only
    /// the start-up value: it is toggled at runtime from the notification
    /// centre or `SetDnd`, and an edit of the file does not change it.
    pub dnd_default: bool,
    /// `history-cap` — the in-memory history's maximum entry count, at most
    /// [`MAX_HISTORY_CAP`]. Oldest entries drop first.
    pub history_cap: usize,
    /// `critical-bypasses-dnd` — whether a critical notification shows as a
    /// toast while manual do-not-disturb is on. Never applies to auto-DND
    /// while `saola-capture` records (that rule is not configurable).
    pub critical_bypasses_dnd: bool,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        NotificationsConfig {
            dnd_default: false,
            history_cap: DEFAULT_HISTORY_CAP,
            critical_bypasses_dnd: true,
        }
    }
}

/// What one reading of the table gave: the settings, and what was wrong.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub config: NotificationsConfig,
    /// One line for each value that fell back to its default. They take part
    /// in `==`, so an edit whose only effect is a new typo still reaches the
    /// daemon and gets reported.
    pub warnings: Vec<String>,
}

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // A `Table` takes any keys and any values, so this fails only when
        // `notifications` is not a table at all.
        Table::deserialize(deserializer).map(|table| Settings::from_table(&table))
    }
}

impl Settings {
    fn from_table(table: &Table) -> Self {
        let defaults = NotificationsConfig::default();
        let mut warnings = Vec::new();
        let config = NotificationsConfig {
            dnd_default: read_bool(table, "dnd-default", defaults.dnd_default, &mut warnings),
            history_cap: read_history_cap(table, &mut warnings),
            critical_bypasses_dnd: read_bool(
                table,
                "critical-bypasses-dnd",
                defaults.critical_bypasses_dnd,
                &mut warnings,
            ),
        };
        Settings { config, warnings }
    }
}

/// `table.get(name)` as a `bool`, or `default` with a warning.
fn read_bool(table: &Table, name: &str, default: bool, warnings: &mut Vec<String>) -> bool {
    let Some(value) = table.get(name) else {
        return default;
    };
    value.as_bool().unwrap_or_else(|| {
        warnings.push(format!(
            "{name} {value} is not a boolean — using the default ({default})"
        ));
        default
    })
}

/// `history-cap` as a non-negative integer of at most [`MAX_HISTORY_CAP`].
/// A higher number is reduced, and a bad value gives the default, each with a
/// warning.
fn read_history_cap(table: &Table, warnings: &mut Vec<String>) -> usize {
    let Some(value) = table.get("history-cap") else {
        return DEFAULT_HISTORY_CAP;
    };
    value
        .as_integer()
        // `try_from` refuses a negative number.
        .and_then(|cap| usize::try_from(cap).ok())
        .map(|cap| {
            if cap > MAX_HISTORY_CAP {
                warnings.push(format!(
                    "history-cap {value} is above the limit — using {MAX_HISTORY_CAP}"
                ));
            }
            cap.min(MAX_HISTORY_CAP)
        })
        .unwrap_or_else(|| {
            warnings.push(format!(
                "history-cap {value} is not a non-negative integer — \
                 using the default ({DEFAULT_HISTORY_CAP})"
            ));
            DEFAULT_HISTORY_CAP
        })
}

/// The shared `config.toml` and what it said at start-up.
///
/// One value for both the first read and the watching, so the two cannot
/// disagree about which file it is.
#[derive(Debug, Clone)]
pub struct ConfigFile {
    file: Config,
    /// Kept unchanged for the life of the process: the watcher compares the
    /// file against it to find an edit made between the first read and the
    /// moment the watching began.
    loaded: Loaded<Settings>,
}

impl ConfigFile {
    /// Read the settings from the Midgard config folder (`$MIDGARD_CONFIG_DIR`,
    /// then `$XDG_CONFIG_HOME/midgard`, then `~/.config/midgard`), or from
    /// `dir` in its place (for tests). Without a file there, the system's
    /// `/etc/xdg/midgard/config.toml` is tried.
    ///
    /// Never fails: see [`Self::startup_report`] for what went wrong.
    pub fn open(dir: Option<&Path>) -> Self {
        let file = match dir {
            Some(dir) => Config::in_dir(dir),
            None => Config::new(),
        };
        let loaded = file.load(TABLE);
        Self { file, loaded }
    }

    /// The error from the first reading, for tests that need a real one.
    #[cfg(test)]
    pub(crate) fn load_error(&self) -> Option<&ConfigError> {
        self.loaded.error.as_ref()
    }

    /// The settings found at start-up; the defaults when there was no file or
    /// a broken one.
    pub fn settings(&self) -> &Settings {
        &self.loaded.settings
    }

    /// One line for everything that was wrong at start-up.
    pub fn startup_report(&self) -> Vec<String> {
        let error = self.loaded.error.as_ref();
        error
            .map(|error| refused_file_warning(error, "using the default settings"))
            .into_iter()
            .chain(new_warnings(&[], &self.loaded.settings.warnings))
            .collect()
    }

    /// Follow the `[notifications]` table while the daemon runs.
    ///
    /// The kernel *pushes* file changes (inotify), so an untouched file costs
    /// nothing: this is a signal, not a poll. `midgard-config` waits on a
    /// thread of its own and only speaks up when our settings changed or the
    /// file has a new error.
    ///
    /// Teaching note (identity): iced calls `subscription()` after every
    /// message and compares the results with the ones already running.
    /// `run_with` tells them apart by the function and the *hash* of the
    /// value, so the [`Hash`] below — which file, nothing else — keeps one
    /// watcher alive for the whole life of the process.
    pub fn subscription(&self) -> Subscription<Event<Settings>> {
        Subscription::run_with(self.clone(), events)
    }
}

impl Hash for ConfigFile {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.file.hash(state);
    }
}

/// The watcher as a `Stream`, the shape iced wants.
///
/// Teaching note (ownership): `unfold` passes its state from one step to the
/// next. Each step *moves* the watcher into the async block, waits, and hands
/// it back beside the event, so nothing is shared and nothing needs a lock.
/// Dropping the stream drops the watcher, which ends its thread.
fn events(source: &ConfigFile) -> impl Stream<Item = Event<Settings>> + use<> {
    // `use<>`: the stream borrows nothing from `source`, which
    // `Subscription::run_with` requires.
    let watcher = source.file.watch(TABLE, &source.loaded);
    stream::unfold(watcher, |mut watcher| async move {
        let event = watcher.next().await?;
        Some((event, watcher))
    })
}

/// The log line for a `config.toml` that could not be used or followed: what
/// is wrong (the error names the file and the line), then what the daemon does.
pub fn refused_file_warning(error: &ConfigError, outcome: &str) -> String {
    format!("{error} — {outcome}")
}

/// The log lines for the warnings in `now` that `before` did not have. A typo
/// is reported once, not again on every later save.
pub fn new_warnings(before: &[String], now: &[String]) -> Vec<String> {
    now.iter()
        .filter(|warning| !before.contains(warning))
        .map(|warning| format!("config.toml: [{TABLE}] {warning}"))
        .collect()
}

/// The start-up hint for a `notifications.toml`, or `None` when there is none.
/// `main` calls this once.
pub fn leftover_file_warning() -> Option<String> {
    let old_dir = old_config_dir(
        std::env::var_os("SAOLA_CONFIG_DIR"),
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )?;
    let new_dir = midgard::theme::paths::config_dir()?;
    leftover_warning_in(&old_dir, &new_dir)
}

/// The testable core of [`leftover_file_warning`].
fn leftover_warning_in(old_dir: &Path, new_dir: &Path) -> Option<String> {
    let old = old_dir.join("notifications.toml");
    old.is_file().then(|| {
        format!(
            "{} is no longer read — move its settings to the [{TABLE}] table of {} \
             ([apps] becomes [{TABLE}.apps]), then delete it to stop seeing this hint",
            old.display(),
            new_dir.join("config.toml").display()
        )
    })
}

/// Where the versions before the shared file looked for `notifications.toml`:
/// `$SAOLA_CONFIG_DIR`, `$XDG_CONFIG_HOME/saola`, then `~/.config/saola`, with
/// an empty variable counted as unset. Nothing is read from there any more.
///
/// The variables are arguments so a test can give its own.
fn old_config_dir(
    saola: Option<OsString>,
    xdg: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let set = |var: Option<OsString>| var.filter(|value| !value.is_empty()).map(PathBuf::from);
    set(saola)
        .or_else(|| set(xdg).map(|dir| dir.join("saola")))
        .or_else(|| set(home).map(|dir| dir.join(".config/saola")))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use iced::futures::StreamExt;

    use super::*;

    /// A folder of its own for one test, removed when the test ends. The
    /// tests hand it to the code under test, so none of them reads the user's
    /// files or changes an environment variable.
    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Folder {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "ratatoskr-config-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Folder(path)
        }

        fn write(&self, name: &str, contents: &str) {
            fs::write(self.0.join(name), contents).unwrap();
        }

        /// What the daemon gets at start-up from a `config.toml` holding
        /// `contents`.
        fn load(&self, contents: &str) -> ConfigFile {
            self.write("config.toml", contents);
            ConfigFile::open(Some(&self.0))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn assert_defaults_without_a_warning(file: &ConfigFile) {
        assert_eq!(file.settings().config, NotificationsConfig::default());
        assert_eq!(file.startup_report(), Vec::<String>::new());
    }

    #[test]
    fn the_defaults_are_the_documented_ones() {
        assert_eq!(
            NotificationsConfig::default(),
            NotificationsConfig {
                dnd_default: false,
                history_cap: 100,
                critical_bypasses_dnd: true,
            }
        );
    }

    #[test]
    fn every_key_is_read_from_the_notifications_table() {
        let folder = Folder::new();
        let file = folder.load(
            "[notifications]\n\
             dnd-default = true\n\
             history-cap = 250\n\
             critical-bypasses-dnd = false\n",
        );
        assert_eq!(
            file.settings().config,
            NotificationsConfig {
                dnd_default: true,
                history_cap: 250,
                critical_bypasses_dnd: false,
            }
        );
        assert_eq!(file.startup_report(), Vec::<String>::new());
    }

    #[test]
    fn a_history_cap_of_zero_is_accepted() {
        let folder = Folder::new();
        let file = folder.load("[notifications]\nhistory-cap = 0\n");
        assert_eq!(file.settings().config.history_cap, 0);
        assert_eq!(file.startup_report(), Vec::<String>::new());
    }

    #[test]
    fn a_history_cap_of_a_thousand_is_accepted() {
        let folder = Folder::new();
        let file = folder.load("[notifications]\nhistory-cap = 1000\n");
        assert_eq!(file.settings().config.history_cap, 1000);
        assert_eq!(file.settings().warnings, Vec::<String>::new());
    }

    #[test]
    fn a_history_cap_above_a_thousand_is_reduced_with_a_warning() {
        for asked in [1001, i64::MAX] {
            let folder = Folder::new();
            let file = folder.load(&format!("[notifications]\nhistory-cap = {asked}\n"));
            assert_eq!(file.settings().config.history_cap, 1000, "{asked}");
            let [warning] = file.settings().warnings.as_slice() else {
                panic!("one warning: {:?}", file.settings().warnings);
            };
            assert!(warning.contains("history-cap"), "{warning}");
            assert!(warning.contains(&asked.to_string()), "{warning}");
            assert!(warning.contains("1000"), "{warning}");
        }
    }

    #[test]
    fn the_reserved_apps_table_is_ignored() {
        let folder = Folder::new();
        let file = folder
            .load("[notifications]\nhistory-cap = 7\n\n[notifications.apps.slack]\nanything = 1\n");
        assert_eq!(file.settings().config.history_cap, 7);
        assert_eq!(file.startup_report(), Vec::<String>::new());
    }

    /// Writes one bad value beside two good ones, and checks that only the bad
    /// one falls back and that one warning names it.
    fn assert_falls_back_alone(bad: &str, key: &str, expected: NotificationsConfig) {
        let folder = Folder::new();
        let file = folder.load(&format!("[notifications]\n{bad}\n"));
        assert_eq!(file.settings().config, expected, "{bad}");
        let report = file.startup_report();
        assert_eq!(report.len(), 1, "{report:?}");
        assert!(report[0].contains(key), "{report:?}");
        assert!(report[0].contains("[notifications]"), "{report:?}");
    }

    #[test]
    fn a_bad_dnd_default_falls_back_alone() {
        assert_falls_back_alone(
            "dnd-default = \"sure\"\nhistory-cap = 42\ncritical-bypasses-dnd = false",
            "dnd-default",
            NotificationsConfig {
                dnd_default: false,
                history_cap: 42,
                critical_bypasses_dnd: false,
            },
        );
    }

    #[test]
    fn a_bad_history_cap_falls_back_alone() {
        for bad in ["-1", "12.5", "\"lots\""] {
            assert_falls_back_alone(
                &format!("dnd-default = true\nhistory-cap = {bad}\ncritical-bypasses-dnd = false"),
                "history-cap",
                NotificationsConfig {
                    dnd_default: true,
                    history_cap: DEFAULT_HISTORY_CAP,
                    critical_bypasses_dnd: false,
                },
            );
        }
    }

    #[test]
    fn a_bad_critical_bypasses_dnd_falls_back_alone() {
        assert_falls_back_alone(
            "dnd-default = true\nhistory-cap = 42\ncritical-bypasses-dnd = \"always\"",
            "critical-bypasses-dnd",
            NotificationsConfig {
                dnd_default: true,
                history_cap: 42,
                critical_bypasses_dnd: true,
            },
        );
    }

    #[test]
    fn a_missing_file_gives_the_defaults_without_a_warning() {
        let folder = Folder::new();
        assert_defaults_without_a_warning(&ConfigFile::open(Some(&folder.0)));
    }

    #[test]
    fn a_missing_table_gives_the_defaults_without_a_warning() {
        let folder = Folder::new();
        assert_defaults_without_a_warning(&folder.load("[panel]\nedge = \"top\"\n"));
    }

    #[test]
    fn an_empty_table_gives_the_defaults_without_a_warning() {
        let folder = Folder::new();
        assert_defaults_without_a_warning(&folder.load("[notifications]\n"));
    }

    #[test]
    fn broken_toml_gives_the_defaults_at_start_and_names_the_file() {
        let folder = Folder::new();
        let file = folder.load("[notifications]\nhistory-cap = 5\nthis is [[[ not toml\n");
        assert_eq!(file.settings().config, NotificationsConfig::default());
        let report = file.startup_report();
        assert_eq!(report.len(), 1, "{report:?}");
        assert!(report[0].contains("config.toml"), "{report:?}");
        assert!(report[0].contains("default settings"), "{report:?}");
    }

    #[test]
    fn a_notifications_entry_that_is_not_a_table_gives_the_defaults_and_a_warning() {
        let folder = Folder::new();
        let file = folder.load("notifications = 5\n");
        assert_eq!(file.settings().config, NotificationsConfig::default());
        assert_eq!(file.startup_report().len(), 1);
    }

    #[test]
    fn another_apps_bad_table_does_no_harm() {
        let folder = Folder::new();
        let file = folder.load("panel = 5\n\n[notifications]\nhistory-cap = 9\n");
        assert_eq!(file.settings().config.history_cap, 9);
        assert_eq!(file.startup_report(), Vec::<String>::new());
    }

    #[test]
    fn a_warning_is_new_only_once() {
        let before = vec!["history-cap is wrong".to_string()];
        assert_eq!(new_warnings(&before, &before), Vec::<String>::new());

        let mut now = before.clone();
        now.push("dnd-default is wrong".to_string());
        let new = new_warnings(&before, &now);
        assert_eq!(new.len(), 1, "{new:?}");
        assert!(new[0].contains("dnd-default"), "{new:?}");
    }

    #[test]
    fn the_old_file_hint_appears_only_when_the_file_exists() {
        let old = Folder::new();
        let new = Path::new("/new/midgard");
        assert_eq!(leftover_warning_in(&old.0, new), None);

        old.write("notifications.toml", "history-cap = 5\n");
        let warning = leftover_warning_in(&old.0, new).expect("a leftover file");
        assert!(warning.contains(&old.0.join("notifications.toml").display().to_string()));
        assert!(warning.contains("/new/midgard/config.toml"), "{warning}");
        assert!(warning.contains("[notifications]"), "{warning}");
        assert_eq!(warning.lines().count(), 1);
    }

    #[test]
    fn the_old_file_is_neither_read_nor_changed() {
        let folder = Folder::new();
        folder.write("notifications.toml", "history-cap = 5\n");

        let file = ConfigFile::open(Some(&folder.0));
        let _ = leftover_warning_in(&folder.0, &folder.0);

        assert_eq!(file.settings().config, NotificationsConfig::default());
        assert_eq!(
            fs::read_to_string(folder.0.join("notifications.toml")).unwrap(),
            "history-cap = 5\n"
        );
        assert!(!folder.0.join("config.toml").exists());
    }

    #[test]
    fn the_old_file_is_looked_for_where_the_old_version_looked() {
        let dir = |saola: Option<&str>, xdg: Option<&str>, home: Option<&str>| {
            old_config_dir(
                saola.map(Into::into),
                xdg.map(Into::into),
                home.map(Into::into),
            )
        };
        assert_eq!(
            dir(Some("/saola"), Some("/xdg"), Some("/home/u")),
            Some(PathBuf::from("/saola"))
        );
        assert_eq!(
            dir(None, Some("/xdg"), Some("/home/u")),
            Some(PathBuf::from("/xdg/saola"))
        );
        assert_eq!(
            dir(Some(""), Some(""), Some("/home/u")),
            Some(PathBuf::from("/home/u/.config/saola"))
        );
        assert_eq!(dir(None, None, None), None);
    }

    /// The whole way through the library's watcher: a broken edit is reported
    /// as an error (the daemon then keeps what it has), and the next good edit
    /// arrives as new settings.
    #[tokio::test]
    async fn a_broken_edit_is_an_error_and_a_good_one_is_news() {
        let folder = Folder::new();
        let file = folder.load("[notifications]\nhistory-cap = 5\n");
        let mut stream = Box::pin(events(&file));
        let wait = Duration::from_secs(10);

        folder.write("config.toml", "[notifications\n");
        let event = tokio::time::timeout(wait, stream.next()).await;
        assert!(matches!(event, Ok(Some(Event::Error(_)))), "{event:?}");

        folder.write("config.toml", "[notifications]\nhistory-cap = 6\n");
        let event = tokio::time::timeout(wait, stream.next()).await;
        let Ok(Some(Event::Changed(settings))) = event else {
            panic!("expected new settings, got {event:?}");
        };
        assert_eq!(settings.config.history_cap, 6);
    }
}
