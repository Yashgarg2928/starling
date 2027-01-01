//! Notes in the daemon log when Starling stops responding, and what it was stuck on.
//! A freeze leaves nothing else behind: local clients only see "the pipe stayed busy".

use std::{
    ops::{Deref, DerefMut},
    panic::Location,
    sync::{Mutex, MutexGuard, mpsc},
    time::{Duration, Instant},
};

use rusqlite::Connection;
use tracing::warn;

/// Longer than this is worth a line in the log.
const SLOW: Duration = Duration::from_secs(2);
const STALL: Duration = Duration::from_secs(10);

/// The store's connection while one caller uses it. Everyone else waits, so a slow disk or
/// query shows up as a freeze: say which caller held it, or waited for it, and how long.
pub struct Held<'a> {
    conn: Option<MutexGuard<'a, Connection>>,
    at: &'static Location<'static>,
    since: Instant,
}

pub fn hold<'a>(m: &'a Mutex<Connection>, at: &'static Location<'static>) -> Held<'a> {
    let asked = Instant::now();
    let conn = m.lock().expect("store mutex poisoned");
    let since = Instant::now();
    if since - asked > SLOW {
        warn!("store: {}:{} waited {} ms for the database", at.file(), at.line(), (since - asked).as_millis());
    }
    Held { conn: Some(conn), at, since }
}

impl Deref for Held<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn.as_ref().expect("held until dropped")
    }
}

impl DerefMut for Held<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        self.conn.as_mut().expect("held until dropped")
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let took = self.since.elapsed();
        self.conn = None; // let the others go on before writing to the log
        if took > SLOW {
            warn!("store: {}:{} kept the database busy for {} ms", self.at.file(), self.at.line(), took.as_millis());
        }
    }
}

/// What the watcher found after waiting `gap` for a beat that should come every second.
#[derive(Debug, PartialEq)]
enum Seen {
    Fine,
    /// The watcher itself didn't get to run: the laptop slept, or was too busy to run Starling.
    Laptop,
    Stuck,
}

fn judge(beat: bool, gap: Duration) -> Seen {
    if gap > STALL * 2 {
        Seen::Laptop
    } else if beat {
        Seen::Fine
    } else {
        Seen::Stuck
    }
}

/// Watch the async runtime from a thread of its own, which still runs when the runtime's
/// threads are all stuck.
pub fn watch() {
    let (tx, rx) = mpsc::channel::<()>();
    tokio::spawn(async move {
        let mut t = tokio::time::interval(Duration::from_secs(1));
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            t.tick().await;
            if tx.send(()).is_err() {
                return;
            }
        }
    });
    let run = move || {
        loop {
            let from = Instant::now();
            let r = rx.recv_timeout(STALL);
            if r == Err(mpsc::RecvTimeoutError::Disconnected) {
                return;
            }
            match judge(r.is_ok(), from.elapsed()) {
                Seen::Fine => {}
                Seen::Laptop => warn!("stall: Starling didn't run for {} s (the laptop slept, or was too busy)", from.elapsed().as_secs()),
                Seen::Stuck => {
                    warn!("stall: Starling has not responded for {} s", STALL.as_secs());
                    if rx.recv().is_err() {
                        return;
                    }
                    warn!("stall: Starling responds again after {} s", from.elapsed().as_secs());
                }
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("stall-watch".into()).spawn(run) {
        warn!("stall watch not running: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sleeping_laptop_is_not_a_stuck_daemon() {
        assert_eq!(judge(true, Duration::from_secs(1)), Seen::Fine);
        assert_eq!(judge(false, STALL), Seen::Stuck);
        assert_eq!(judge(false, Duration::from_secs(600)), Seen::Laptop);
        assert_eq!(judge(true, Duration::from_secs(600)), Seen::Laptop);
    }

    #[test]
    fn the_database_is_free_again_after_use() {
        let m = Mutex::new(Connection::open_in_memory().unwrap());
        let mut c = hold(&m, Location::caller());
        c.transaction().unwrap().commit().unwrap();
        assert!(m.try_lock().is_err());
        drop(c);
        assert!(m.try_lock().is_ok());
    }
}
