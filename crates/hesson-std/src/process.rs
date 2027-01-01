//! Other programs, and the environment.
use crate::replay::{keep, known};
use crate::{error, Array, Hash, Str};
use std::io::{Read, Write};
use std::process::{Command, ExitStatus, Stdio};

/// One text alone goes to the shell, which knows `|` and `*`. With arguments no shell is
/// involved, so they can have any characters.
fn command(words: &Array<Str>, dir: Option<&str>, env: &Hash<Str, Str>) -> Command {
    crate::flush();
    let words: Vec<Str> = words.iter().collect();
    let mut c = match &words[..] {
        [one] if cfg!(windows) => {
            let mut c = Command::new("cmd");
            shell(&mut c, one);
            c
        }
        [one] => {
            let mut c = Command::new("sh");
            c.arg("-c").arg(one.as_str());
            c
        }
        _ => {
            let mut c = Command::new(words.first().map_or("", |w| w.as_str()));
            c.args(words.iter().skip(1).map(|w| w.as_str()));
            c
        }
    };
    if let Some(d) = dir {
        c.current_dir(d);
    }
    // They are for this program only
    c.env_remove("HESSON_REPL").env_remove("HESSON_PLAY");
    for (k, v) in env.iter() {
        c.env(k.as_str(), v.as_str());
    }
    c
}

#[cfg(windows)]
fn shell(c: &mut Command, line: &str) {
    use std::os::windows::process::CommandExt;
    // `cmd` has its own rules for quotes
    c.arg("/D").arg("/S").arg("/C").raw_arg(format!("\"{line}\""));
}
#[cfg(not(windows))]
fn shell(_: &mut Command, _: &str) {}

/// The exit status, or 128 and the number of the signal that ended the program
fn code(s: ExitStatus) -> i64 {
    #[cfg(unix)]
    if let Some(n) = std::os::unix::process::ExitStatusExt::signal(&s) {
        return 128 + n as i64;
    }
    s.code().unwrap_or(1) as i64
}

fn asked(words: &Array<Str>, dir: &Option<Str>, env: &Hash<Str, Str>) -> String {
    format!("{:?} {dir:?} {:?}", words.iter().collect::<Vec<_>>(), env.iter().collect::<Vec<_>>())
}

/// Runs a program that shares the input and output of this one. None if it cannot start.
pub fn system(words: &Array<Str>, dir: Option<Str>, env: &Hash<Str, Str>) -> Option<i64> {
    if let Some(v) = known(|| format!("system {}", asked(words, &dir, env))) {
        return v;
    }
    let mut c = command(words, dir.as_deref(), env);
    keep(crate::waiting(|| c.status()).ok().map(code))
}

/// Runs a program and keeps what it writes: output, errors and exit status. `errors` says
/// what happens with errors: 0 shows them, 1 keeps them apart, 2 adds them to the output.
#[track_caller]
pub fn capture(words: &Array<Str>, dir: Option<Str>, env: &Hash<Str, Str>, input: Option<Str>, errors: i64) -> (Str, Str, i64) {
    if let Some(v) = known(|| format!("capture {} {input:?} {errors}", asked(words, &dir, env))) {
        return v;
    }
    let name = words.iter().next().map_or(String::new(), |w| w.to_string());
    let bad = |e: std::io::Error| -> ! {
        let why = if e.kind() == std::io::ErrorKind::NotFound { "there is no such program or directory".into() } else { e.to_string() };
        error("IOError", format!("cannot run {name}: {why}"))
    };
    let mut c = command(words, dir.as_deref(), env);
    c.stdin(if input.is_some() { Stdio::piped() } else { Stdio::inherit() });
    let (mut both, pipe) = match std::io::pipe() {
        Ok(p) => p,
        Err(e) => bad(e),
    };
    match errors {
        2 => match pipe.try_clone() {
            Ok(p) => c.stderr(p),
            Err(e) => bad(e),
        },
        1 => c.stderr(Stdio::piped()),
        _ => c.stderr(Stdio::inherit()),
    };
    c.stdout(pipe);
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(e) => bad(e),
    };
    // It holds the writing end, and reading would wait for that forever
    drop(c);
    let (stdin, stderr) = (child.stdin.take(), child.stderr.take());
    let input = input.map(|i| i.as_str().to_string());
    let (mut out, mut err) = (vec![], vec![]);
    // All at the same time, or a full pipe would stop both programs
    let wait = || std::thread::scope(|s| {
        s.spawn(move || {
            if let (Some(mut i), Some(text)) = (stdin, input) {
                // A program may stop before it has read everything
                let _ = i.write_all(text.as_bytes());
            }
        });
        if let Some(mut e) = stderr {
            let err = &mut err;
            s.spawn(move || e.read_to_end(err));
        }
        let _ = both.read_to_end(&mut out);
        child.wait()
    });
    let status = match crate::waiting(wait) {
        Ok(s) => s,
        Err(e) => bad(e),
    };
    let text = |b: Vec<u8>| Str::from(String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()));
    keep((text(out), text(err), code(status)))
}

pub fn pid() -> i64 {
    if let Some(v) = known(|| "pid".into()) {
        return v;
    }
    keep(std::process::id() as i64)
}
/// Seconds on a clock that never goes back
pub fn clock() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    if crate::replay::active() {
        // Each line of `hsn repl` is another process
        let (s, n) = crate::time::now();
        return s as f64 + n as f64 / 1e9;
    }
    START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
}

/// Rust panics on names that cannot exist
fn valid(name: &str) -> bool {
    !name.is_empty() && !name.contains(['=', '\0'])
}
pub fn env(name: &str) -> Option<Str> {
    valid(name).then(|| std::env::var_os(name))?.map(|v| Str::from(v.to_string_lossy().into_owned()))
}
#[track_caller]
pub fn set_env(name: &str, value: Option<Str>) {
    if !valid(name) || value.as_ref().is_some_and(|v| v.contains('\0')) {
        error("ArgumentError", format!("{name:?} cannot be set in the environment"));
    }
    match value {
        Some(v) => std::env::set_var(name, v.as_str()),
        None => std::env::remove_var(name),
    }
}
pub fn all_env() -> Hash<Str, Str> {
    let h = Hash::new();
    let mut v: Vec<_> = std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect();
    v.sort();
    for (k, v) in v {
        h.set(Str::from(k), Str::from(v));
    }
    h
}
/// Puts quotes around a text where the shell needs them
pub fn quote(s: &str) -> Str {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_-.,:+/@%=".contains(c)) {
        return Str::from(s);
    }
    Str::from(format!("'{}'", s.replace('\'', "'\\''")))
}
