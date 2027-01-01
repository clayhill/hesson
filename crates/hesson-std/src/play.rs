//! Tells `hsn play` the values of statements while a program runs.
use std::cell::Cell;
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

/// Statements in a loop report this many values; after that they are only counted
const VALUES: u64 = 10;
const LENGTH: usize = 300;
/// In `hsn repl` there is more room
const LONG: usize = 5000;

struct Play {
    file: Option<File>,
    counts: HashMap<i64, u64>,
}

static PLAY: LazyLock<Mutex<Play>> = LazyLock::new(|| Mutex::new(Play {
    file: std::env::var_os("HESSON_PLAY").and_then(|p| File::create(p).ok()),
    counts: HashMap::new(),
}));

thread_local! {
    /// `inspect` runs code of the program, whose own statements do not count
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

fn play() -> MutexGuard<'static, Play> {
    PLAY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Should the statement `id` report its value?
pub fn wants(id: i64) -> bool {
    let mut p = play();
    if p.file.is_none() || crate::replay::past() || BUSY.with(|b| b.get()) {
        return false;
    }
    let n = p.counts.entry(id).or_insert(0);
    *n += 1;
    let n = *n;
    let yes = n <= VALUES;
    if !yes && n.is_power_of_two() {
        // In case the program is stopped before the end
        if let Some(f) = &mut p.file {
            let _ = f.write_all(format!("#{id} {n}\n").as_bytes());
        }
    }
    BUSY.with(|b| b.set(yes));
    yes
}

pub fn tell(id: i64, text: &str) {
    BUSY.with(|b| b.set(false));
    let short: String = text.chars().take(if crate::replay::active() { LONG } else { LENGTH }).collect();
    let dots = if short.len() < text.len() { "..." } else { "" };
    let line = format!("{id} {}{dots}\n", short.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r"));
    if let Some(f) = &mut play().file {
        let _ = f.write_all(line.as_bytes());
    }
}

/// At the end: how often each statement ran, if that was more than it could report.
pub(crate) fn finish() {
    let mut p = play();
    let text: String = p.counts.iter().filter(|c| *c.1 > VALUES).map(|(id, n)| format!("#{id} {n}\n")).collect();
    if let Some(f) = &mut p.file {
        let _ = f.write_all(text.as_bytes());
    }
}
