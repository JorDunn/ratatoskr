//! Notification history on disk, so that it is still there after a restart.
//!
//! The store (`store.rs`) is the model; this file only makes a SQLite
//! database, `~/.local/state/midgard/ratatoskr/state.db`, follow it. The
//! database is opened with [`midgard_config::state`], whose module docs say
//! how it treats damaged files, upgrades and file modes.
//!
//! # A thread of its own (teaching note)
//!
//! Every database call can wait: for the disk, or up to five seconds for
//! another program that has the file open. `update` may not wait, or the
//! toasts freeze. So one plain thread owns the database, and the two sides
//! only talk through channels:
//!
//! - [`Change`]s go to the thread over a [`std::sync::mpsc`] channel without a
//!   bound, so sending never blocks.
//! - The saved entries come back once, over a [`oneshot`] channel that
//!   `main.rs` turns into a message. Changes sent before that are not lost:
//!   they wait in the channel, and the thread reads the old rows first.
//!
//! # Errors
//!
//! None of them stops the daemon. Without a usable database the thread logs
//! why and ends. Later sends then fail, which is ignored, and history lives in
//! memory only.
//!
//! # Deleted text
//!
//! Notifications can hold private text, so a delete has to be real.
//! `secure_delete` makes SQLite overwrite what it deletes in the database
//! file. The write-ahead log (`state.db-wal`) still has the old pages then, so
//! it is emptied after each removal and once at the start.

#[cfg(test)]
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime};

use iced::futures::channel::oneshot;
use midgard_config::state::rusqlite::{self, params};
use midgard_config::state::{self, Database, Upgrade};

use crate::store::{Change, EntryKey, SavedNotification, SavedRows, Urgency};

/// The app's folder in the Midgard state folder.
const APP: &str = "ratatoskr";

/// The steps that make the tables. Released steps are permanent: never change,
/// reorder or remove one, only add to the end.
///
/// - `id` gives the order of the list. An entry that is replaced keeps it.
/// - `urgency` is the byte of the freedesktop hint: 0 low, 1 normal, 2
///   critical.
/// - `arrived_at` is in milliseconds since 1970, in UTC.
const UPGRADES: &[Upgrade] = &[|tx| {
    tx.execute_batch(
        "CREATE TABLE notification (
            id INTEGER PRIMARY KEY,
            app_name TEXT NOT NULL,
            title TEXT NOT NULL,
            body TEXT NOT NULL,
            urgency INTEGER NOT NULL,
            arrived_at INTEGER NOT NULL
        ) STRICT",
    )
}];

/// Which state folder to use. It is passed in, so that no test opens the
/// user's own.
#[derive(Debug, Clone)]
pub enum Place {
    /// The user's Midgard state folder.
    User,
    #[cfg(test)]
    Folder(PathBuf),
}

/// The sending end of the thread that owns the database.
#[derive(Debug)]
pub struct History {
    changes: mpsc::Sender<Change>,
    #[cfg(test)]
    thread: Option<thread::JoinHandle<()>>,
}

impl History {
    /// Starts the thread, which opens the database and sends back what it
    /// holds. The receiver gives an error if there is no usable database.
    pub fn start(place: Place) -> (Self, oneshot::Receiver<SavedRows>) {
        let (changes, inbox) = mpsc::channel();
        let (loaded, rows) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("history".to_string())
            .spawn(move || run(&place, &inbox, loaded));
        if let Err(err) = &thread {
            tracing::warn!(
                error = %err,
                "ratatoskr: could not start the history thread — keeping history in memory only"
            );
        }
        let history = Self {
            changes,
            #[cfg(test)]
            thread: thread.ok(),
        };
        (history, rows)
    }

    /// Queues one change. Never waits.
    pub fn send(&self, change: Change) {
        // An error means that the thread ended, and it has logged why.
        let _ = self.changes.send(change);
    }

    /// Waits until everything that was sent is written.
    #[cfg(test)]
    pub fn finish(self) {
        drop(self.changes);
        if let Some(thread) = self.thread {
            thread.join().expect("the history thread does not panic");
        }
    }
}

/// The thread's whole life: open, send back the old rows, then follow the
/// store until `main.rs` drops its [`History`].
fn run(place: &Place, inbox: &mpsc::Receiver<Change>, loaded: oneshot::Sender<SavedRows>) {
    // Returning drops `loaded`, which tells the other side that nothing comes.
    let Some((mut log, rows)) = Log::open(place) else {
        return;
    };
    let _ = loaded.send(rows);
    log.empty_wal_if_needed();

    while let Ok(change) = inbox.recv() {
        log.apply(change);
        // All that is waiting first, so that a burst empties the write-ahead
        // log once and not after each change.
        for change in inbox.try_iter() {
            log.apply(change);
        }
        log.empty_wal_if_needed();
    }
}

/// The open database.
struct Log {
    database: Database,
    /// The highest row id at the start. The store counts new entries from 1,
    /// so entry `n` gets row `newest_old_row + n`: after all old ones, in the
    /// order of arrival.
    newest_old_row: i64,
    /// Whether the write-ahead log may hold deleted text.
    wal_needs_emptying: bool,
    /// Whether a failed change was logged. A full disk would otherwise fill
    /// the journal too.
    warned: bool,
}

impl Log {
    /// Opens the database and reads it. Logs what is wrong, once. `None` means
    /// that history lives in memory only.
    fn open(place: &Place) -> Option<(Self, SavedRows)> {
        let opened = match place {
            Place::User => state::open(APP, UPGRADES),
            #[cfg(test)]
            Place::Folder(folder) => state::open_in(folder, APP, UPGRADES),
        };
        let Some(database) = opened.database else {
            let reason = opened.error.map(|error| error.to_string());
            tracing::warn!(
                "ratatoskr: cannot use the saved history — keeping history in memory only: {}",
                reason.unwrap_or_default()
            );
            return None;
        };
        if let Some(error) = opened.error {
            tracing::warn!("ratatoskr: the saved history was replaced: {error}");
        }

        match prepare(&database) {
            Ok(rows) => {
                let log = Self {
                    database,
                    newest_old_row: rows.last().map_or(0, |(row, _)| *row),
                    // The last run may have been killed right after a delete.
                    wal_needs_emptying: true,
                    warned: false,
                };
                Some((log, rows))
            }
            Err(error) => {
                tracing::warn!(
                    "ratatoskr: cannot read the saved history — keeping history in memory \
                     only: {error}"
                );
                None
            }
        }
    }

    fn apply(&mut self, change: Change) {
        let deletes = !matches!(change, Change::Save(..));
        match self.write(change) {
            Ok(()) => self.wal_needs_emptying |= deletes,
            Err(error) => self.warn(&error),
        }
    }

    fn write(&mut self, change: Change) -> rusqlite::Result<()> {
        match change {
            Change::Save(key, entry) => {
                let mut save = self.database.prepare_cached(
                    "INSERT INTO notification (id, app_name, title, body, urgency, arrived_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT (id) DO UPDATE SET
                         app_name = excluded.app_name,
                         title = excluded.title,
                         body = excluded.body,
                         urgency = excluded.urgency,
                         arrived_at = excluded.arrived_at",
                )?;
                save.execute(params![
                    self.row(key),
                    entry.app_name,
                    entry.summary,
                    entry.body,
                    urgency_to_byte(entry.urgency),
                    to_millis(entry.posted_at),
                ])?;
            }
            Change::Remove(keys) => {
                let rows: Vec<i64> = keys.into_iter().map(|key| self.row(key)).collect();
                // One transaction: a lowered cap can remove hundreds of rows.
                let transaction = self.database.transaction()?;
                {
                    let mut remove =
                        transaction.prepare_cached("DELETE FROM notification WHERE id = ?1")?;
                    for row in rows {
                        remove.execute([row])?;
                    }
                }
                transaction.commit()?;
            }
            Change::Clear => {
                self.database.execute("DELETE FROM notification", [])?;
            }
        }
        Ok(())
    }

    fn row(&self, key: EntryKey) -> i64 {
        match key {
            EntryKey::Restored(row) => row,
            EntryKey::New(number) => self.newest_old_row.saturating_add(number),
        }
    }

    /// Copies the write-ahead log into the database and cuts it to nothing.
    /// Another program that is reading the file can prevent that; the next
    /// change then tries again.
    fn empty_wal_if_needed(&mut self) {
        if !self.wal_needs_emptying {
            return;
        }
        let blocked = self
            .database
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                row.get::<_, bool>(0)
            });
        match blocked {
            Ok(blocked) => self.wal_needs_emptying = blocked,
            Err(error) => self.warn(&error),
        }
    }

    fn warn(&mut self, error: &rusqlite::Error) {
        if !self.warned {
            self.warned = true;
            tracing::warn!(
                "ratatoskr: could not update the saved history (later failures are not \
                 logged): {error}"
            );
        }
    }
}

/// Sets the connection up and reads all rows, oldest first.
fn prepare(database: &Database) -> rusqlite::Result<SavedRows> {
    // The answer is the new setting, which nothing here has a use for.
    database.query_row("PRAGMA secure_delete = ON", [], |_| Ok(()))?;

    let mut query = database.prepare(
        "SELECT id, app_name, title, body, urgency, arrived_at FROM notification ORDER BY id",
    )?;
    let rows = query.query_map([], |row| {
        let saved = SavedNotification {
            app_name: row.get(1)?,
            summary: row.get(2)?,
            body: row.get(3)?,
            urgency: urgency_from_byte(row.get(4)?),
            posted_at: from_millis(row.get(5)?),
        };
        Ok((row.get(0)?, saved))
    })?;
    rows.collect()
}

fn urgency_to_byte(urgency: Urgency) -> i64 {
    match urgency {
        Urgency::Low => 0,
        Urgency::Normal => 1,
        Urgency::Critical => 2,
    }
}

fn urgency_from_byte(byte: i64) -> Urgency {
    match byte {
        0 => Urgency::Low,
        2 => Urgency::Critical,
        _ => Urgency::Normal,
    }
}

/// Milliseconds since 1970; negative for a time before that.
fn to_millis(time: SystemTime) -> i64 {
    let millis = |span: Duration| i64::try_from(span.as_millis()).unwrap_or(i64::MAX);
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => millis(after),
        Err(before) => -millis(before.duration()),
    }
}

/// The reverse of [`to_millis`]. A number no clock can show gives 1970, which
/// the age limit then removes.
fn from_millis(millis: i64) -> SystemTime {
    let span = Duration::from_millis(millis.unsigned_abs());
    let time = if millis < 0 {
        SystemTime::UNIX_EPOCH.checked_sub(span)
    } else {
        SystemTime::UNIX_EPOCH.checked_add(span)
    };
    time.unwrap_or(SystemTime::UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicU32, Ordering};

    use iced::futures::executor::block_on;

    use super::*;

    /// A state folder of its own, deleted at the end.
    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let name = format!(
                "ratatoskr-history-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&path).expect("a temporary folder");
            Self(path)
        }

        /// One run of the daemon: send `changes`, and give back what was
        /// there before them.
        fn run(&self, changes: Vec<Change>) -> SavedRows {
            let (history, rows) = History::start(Place::Folder(self.0.clone()));
            for change in changes {
                history.send(change);
            }
            history.finish();
            block_on(rows).expect("the database is usable")
        }

        fn app(&self) -> PathBuf {
            self.0.join(APP)
        }

        /// Whether `text` is anywhere in the app's files.
        fn holds(&self, text: &str) -> bool {
            files(&self.app()).any(|file| {
                let bytes = std::fs::read(file).expect("a readable file");
                bytes
                    .windows(text.len())
                    .any(|part| part == text.as_bytes())
            })
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn files(folder: &Path) -> impl Iterator<Item = PathBuf> {
        let entries = std::fs::read_dir(folder).expect("the app's folder");
        entries.map(|entry| entry.expect("an entry").path())
    }

    fn at(millis: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(millis)
    }

    fn saved(summary: &str) -> SavedNotification {
        SavedNotification {
            app_name: "mail".to_string(),
            summary: summary.to_string(),
            body: "Body \u{1f980}".to_string(),
            urgency: Urgency::Normal,
            posted_at: at(1_766_620_800_123),
        }
    }

    fn save(key: EntryKey, summary: &str) -> Change {
        Change::Save(key, saved(summary))
    }

    fn summaries(rows: &SavedRows) -> Vec<&str> {
        rows.iter().map(|(_, row)| row.summary.as_str()).collect()
    }

    use EntryKey::{New, Restored};

    #[test]
    fn what_is_saved_comes_back_in_order() {
        let folder = Folder::new();
        let critical = SavedNotification {
            urgency: Urgency::Critical,
            ..saved("two")
        };
        let low = SavedNotification {
            urgency: Urgency::Low,
            // Before 1970: a wrong clock must not break anything.
            posted_at: SystemTime::UNIX_EPOCH - Duration::from_millis(5),
            ..saved("three")
        };
        let before = folder.run(vec![
            save(New(1), "one"),
            Change::Save(New(2), critical.clone()),
            Change::Save(New(3), low.clone()),
        ]);
        assert!(before.is_empty());

        let rows = folder.run(vec![save(New(1), "four")]);
        assert_eq!(rows, [(1, saved("one")), (2, critical), (3, low)]);
        let rows = folder.run(vec![]);
        assert_eq!(summaries(&rows), ["one", "two", "three", "four"]);
    }

    #[test]
    fn a_replaced_entry_keeps_its_place_and_a_removed_one_is_gone() {
        let folder = Folder::new();
        folder.run(vec![save(New(1), "one"), save(New(2), "two")]);
        // The same numbers in the next run name other entries.
        folder.run(vec![
            save(New(1), "three"),
            save(New(2), "four"),
            save(New(1), "three, updated"),
            Change::Remove(vec![Restored(1), New(2)]),
        ]);

        let rows = folder.run(vec![]);
        assert_eq!(summaries(&rows), ["two", "three, updated"]);
    }

    #[test]
    fn a_clear_deletes_rows_from_every_run() {
        let folder = Folder::new();
        folder.run(vec![save(New(1), "one")]);
        folder.run(vec![
            save(New(1), "two"),
            Change::Clear,
            save(New(2), "three"),
        ]);
        assert_eq!(summaries(&folder.run(vec![Change::Clear])), ["three"]);
        assert!(folder.run(vec![]).is_empty());
    }

    /// The files are read while the database is still open, because closing it
    /// deletes the write-ahead log.
    #[test]
    fn deleted_text_is_not_left_in_the_files() {
        const SECRET: &str = "the-code-is-4711";
        for delete in [Change::Clear, Change::Remove(vec![New(1)])] {
            let folder = Folder::new();
            // Long enough for pages of its own, too.
            let long = SavedNotification {
                body: SECRET.repeat(1000),
                ..saved(SECRET)
            };
            let place = Place::Folder(folder.0.clone());
            let mut log = Log::open(&place).expect("a database").0;

            log.apply(Change::Save(New(1), long));
            log.apply(save(New(2), "another"));
            log.empty_wal_if_needed();
            assert!(folder.holds(SECRET), "the premise of this test");

            log.apply(delete);
            log.empty_wal_if_needed();
            assert!(!folder.holds(SECRET));
            let wal = std::fs::metadata(folder.app().join("state.db-wal"));
            assert_eq!(wal.expect("the log of an open database").len(), 0);
        }
    }

    #[test]
    fn a_damaged_file_is_put_aside_and_history_starts_again() {
        let folder = Folder::new();
        std::fs::create_dir_all(folder.app()).expect("a folder");
        std::fs::write(folder.app().join("state.db"), "not a database".repeat(500))
            .expect("a file");

        assert!(folder.run(vec![save(New(1), "one")]).is_empty());
        assert_eq!(summaries(&folder.run(vec![])), ["one"]);
        assert!(folder.app().join("state-damaged-1.db").exists());
    }

    #[test]
    fn without_a_usable_folder_there_are_no_rows_and_sending_still_works() {
        let folder = Folder::new();
        let file = folder.0.join("a-file");
        std::fs::write(&file, "").expect("a file");

        let (history, rows) = History::start(Place::Folder(file));
        assert!(block_on(rows).is_err());
        history.send(save(New(1), "one"));
        history.finish();
    }

    /// Runs the thread's work on this thread, where the log can be read.
    fn warnings_of(place: &Place, changes: Vec<Change>) -> String {
        let (sender, inbox) = mpsc::channel();
        for change in changes {
            sender.send(change).expect("the inbox is open");
        }
        drop(sender);
        let (loaded, _rows) = oneshot::channel();
        crate::tests::warnings_logged_by(|| run(place, &inbox, loaded))
    }

    #[test]
    fn a_problem_is_logged_once() {
        let three = || (1..=3).map(|n| save(New(n), "one")).collect::<Vec<_>>();
        let folder = Folder::new();
        let log = warnings_of(&Place::Folder(folder.0.clone()), three());
        assert_eq!(log, "");

        // Without the table every change fails.
        let place = Place::Folder(folder.0.clone());
        let (mut open, _) = Log::open(&place).expect("a database");
        open.database
            .execute_batch("DROP TABLE notification")
            .expect("the table is there");
        let log = crate::tests::warnings_logged_by(|| {
            for change in three() {
                open.apply(change);
            }
        });
        assert_eq!(log.matches("could not update").count(), 1, "{log}");
        drop(open);

        let log = warnings_of(&place, three());
        assert_eq!(log.matches("WARN").count(), 1, "{log}");
        assert!(log.contains("in memory only"), "{log}");

        let unusable = Place::Folder(PathBuf::from("/dev/null/ratatoskr-test"));
        let log = warnings_of(&unusable, three());
        assert_eq!(log.matches("WARN").count(), 1, "{log}");
        assert!(log.contains("in memory only"), "{log}");
    }
}
