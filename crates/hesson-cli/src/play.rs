//! `hsn play`: a page to try out code, with the value and the type of each line.
//!
//! The page can run any code, so this server is careful about who it listens to. It only
//! accepts connections from this machine, and every request needs the key that is in the
//! address it prints. Another website that is open in the same browser does not know the key.
use crate::fail;
use crate::project::cache;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PAGE: &str = include_str!("play.html");
const PORT: u16 = 7717;
/// A program that prints more than this is stopped
const OUTPUT: usize = 1 << 18;
const CODE: u64 = 4 << 20;

const EXAMPLE: &str = "\
# Change something and run it again.
# The value and type of each line are on the right.
class Account
  attr_reader :balance

  def initialize(@owner : String)
    @balance = 0
  end

  def deposit(amount)
    raise ArgumentError.new(\"nothing to deposit\") if amount <= 0
    @balance += amount
  end
end

account = Account.new(\"Ada\")
[20, 5, 17].each do |amount|
  account.deposit(amount)
end
account

words = %w[pear fig banana]
lengths = words.map { |w| {w, w.size} }.to_h
longest = words.max_by { |w| w.size }
puts \"The longest word is #{longest}\"
";

struct Play {
    key: String,
    port: u16,
    /// The folder to check in, the name of the file there, and where that is
    dir: PathBuf,
    name: String,
    path: PathBuf,
    code: String,
    /// The compiler or program that is running, and a number for each run
    running: Mutex<(u64, Option<Child>)>,
}

fn key() -> String {
    let mut bytes = [0u8; 16];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    if read.is_err() {
        // Every `RandomState` of a program starts from what the system considers random
        use std::hash::{BuildHasher, RandomState};
        for (i, b) in bytes.chunks_mut(8).enumerate() {
            b.copy_from_slice(&RandomState::new().hash_one(i).to_le_bytes());
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn serve(file: Option<PathBuf>, port: Option<u16>, open: bool) {
    let listen = |p| TcpListener::bind((Ipv4Addr::LOCALHOST, p));
    let listener = match port {
        Some(p) => listen(p).unwrap_or_else(|e| fail(format!("cannot use port {p}: {e}"))),
        None => listen(PORT).or_else(|_| listen(0)).unwrap_or_else(|e| fail(format!("cannot start a server: {e}"))),
    };
    let port = listener.local_addr().map_or(PORT, |a| a.port());
    let scratch = cache().join("play");
    if let Err(e) = std::fs::create_dir_all(&scratch) {
        fail(format!("cannot write {}: {e}", scratch.display()));
    }
    let (dir, name, code) = match &file {
        Some(f) => {
            let code = std::fs::read_to_string(f).unwrap_or_else(|e| fail(format!("cannot read {}: {e}", f.display())));
            (std::env::current_dir().unwrap(), f.display().to_string(), code)
        }
        None => {
            // The compiler wants a file, but takes the text from the page
            let f = scratch.join("play.hsn");
            if let Err(e) = std::fs::write(&f, "") {
                fail(format!("cannot write {}: {e}", f.display()));
            }
            (scratch, "play.hsn".into(), EXAMPLE.into())
        }
    };
    let path = dir.join(&name).canonicalize().unwrap_or_else(|e| fail(format!("cannot find {name}: {e}")));
    let play = Arc::new(Play { key: key(), port, dir, name, path, code, running: Mutex::new((0, None)) });
    let address = format!("http://127.0.0.1:{port}/?key={}", play.key);
    println!("Hesson runs at {address}\nPress Ctrl+C to stop.");
    let _ = std::io::stdout().flush();
    if open {
        browse(&address);
    }
    for c in listener.incoming().flatten() {
        let play = play.clone();
        std::thread::spawn(move || {
            let _ = play.answer(c);
        });
    }
}

fn browse(address: &str) {
    let (program, args): (_, &[&str]) = if cfg!(target_os = "macos") { ("open", &[]) } else if cfg!(windows) { ("rundll32", &["url.dll,FileProtocolHandler"]) } else { ("xdg-open", &[]) };
    let _ = Command::new(program).args(args).arg(address).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

fn reply(c: &mut TcpStream, status: &str, kind: &str, more: &str, body: &str) -> std::io::Result<()> {
    write!(
        c,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n{more}Connection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Sends one line of JSON to the page.
fn send(c: &mut TcpStream, v: Value) -> std::io::Result<()> {
    writeln!(c, "{v}")
}

/// What a page may do: nothing from elsewhere, only its own script
fn policy(nonce: &str) -> String {
    format!("Content-Security-Policy: default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n")
}

impl Play {
    fn answer(&self, mut c: TcpStream) -> std::io::Result<()> {
        c.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut input = BufReader::new(c.try_clone()?).take(1 << 16);
        let mut first = String::new();
        input.read_line(&mut first)?;
        let mut words = first.split_whitespace();
        let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let mut head = BTreeMap::new();
        loop {
            let mut line = String::new();
            if input.read_line(&mut line)? == 0 || line.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                head.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        // A website can give its own name the address of this machine
        let host = head.get("host").map_or("", |h| h);
        if !["127.0.0.1", "localhost"].iter().any(|h| host == format!("{h}:{}", self.port)) {
            return reply(&mut c, "403 Forbidden", "text/plain", "", "This address does not belong to hsn play.\n");
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let given = if method == "GET" { query.strip_prefix("key=") } else { head.get("x-hesson-key").map(|k| k.as_str()) };
        let known = given.is_some_and(|g| self.is_key(g));
        match (method, path) {
            ("GET", "/") if known => {
                let nonce = key();
                let data = json!({ "key": self.key, "name": self.name, "code": self.code }).to_string().replace('<', "\\u003c");
                let page = PAGE.replace("{{nonce}}", &nonce).replace("{{data}}", &data);
                reply(&mut c, "200 OK", "text/html", &policy(&nonce), &page)
            }
            ("GET", "/") => reply(&mut c, "403 Forbidden", "text/plain", "", "Open the whole address that hsn play printed, with the key at the end.\n"),
            ("POST", _) if !known => reply(&mut c, "403 Forbidden", "text/plain", "", "The key is missing or wrong.\n"),
            ("POST", "/stop") => {
                self.start(None);
                reply(&mut c, "200 OK", "text/plain", "", "")
            }
            ("POST", "/run") => {
                let length = head.get("content-length").and_then(|n| n.parse().ok()).unwrap_or(0);
                if length > CODE {
                    return reply(&mut c, "413 Content Too Large", "text/plain", "", "This program is too long.\n");
                }
                input.set_limit(length);
                let mut code = String::new();
                input.read_to_string(&mut code)?;
                write!(c, "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n")?;
                self.run(&mut c, &code)
            }
            _ => reply(&mut c, "404 Not Found", "text/plain", "", "There is nothing here.\n"),
        }
    }

    /// Compares all of it, so that the time it takes says nothing about where they differ.
    fn is_key(&self, given: &str) -> bool {
        given.len() == self.key.len() && given.bytes().zip(self.key.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0
    }

    /// Begins a new run, which ends the one before, and returns its number.
    fn start(&self, child: Option<Child>) -> u64 {
        let mut r = self.running.lock().unwrap();
        if let Some(mut old) = r.1.take() {
            let _ = old.kill();
            let _ = old.wait();
        }
        r.0 += 1;
        r.1 = child;
        r.0
    }

    /// Adds a process to run `n`. False if there is a newer run.
    fn join(&self, n: u64, mut child: Child) -> bool {
        let mut r = self.running.lock().unwrap();
        if r.0 != n {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        r.1 = Some(child);
        true
    }

    /// Waits for the process of run `n`, whose output has ended. None if it was stopped.
    fn finish(&self, n: u64) -> Option<Option<i32>> {
        loop {
            let mut r = self.running.lock().unwrap();
            if r.0 != n {
                return None;
            }
            match r.1.as_mut()?.try_wait() {
                Ok(None) => {}
                Ok(Some(s)) => {
                    r.1 = None;
                    return Some(s.code());
                }
                Err(_) => return Some(None),
            }
            drop(r);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn run(&self, c: &mut TcpStream, code: &str) -> std::io::Result<()> {
        let n = self.start(None);
        let begin = Instant::now();
        let mut hsn = Command::new(std::env::current_exe()?);
        let mut child = hsn.arg("analyse").current_dir(&self.dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let (mut stdin, stdout, stderr) = (child.stdin.take().unwrap(), child.stdout.take().unwrap(), child.stderr.take().unwrap());
        if !self.join(n, child) {
            return send(c, json!({ "stopped": true }));
        }
        let texts = BTreeMap::from([(self.path.clone(), code)]);
        let _ = stdin.write_all(json!({ "entry": self.name, "texts": texts, "play": true }).to_string().as_bytes());
        drop(stdin);
        let errors = std::thread::spawn(move || std::io::read_to_string(stderr).unwrap_or_default());
        let answer = std::io::read_to_string(stdout).unwrap_or_default();
        let errors = errors.join().unwrap_or_default();
        if self.finish(n).is_none() {
            return send(c, json!({ "stopped": true }));
        }
        let v: Value = serde_json::from_str(&answer).unwrap_or_default();
        let me = v["files"].as_array().and_then(|f| f.iter().position(|f| f.as_str().is_some_and(|f| self.path == std::path::Path::new(f))));
        if v.is_null() || !v["error"].is_null() {
            let e = &v["error"];
            let here = me.is_some() && e["at"][0].as_u64() == me.map(|m| m as u64);
            let line = here.then(|| line(code, e["at"][1].as_u64().unwrap_or(0) as usize));
            return send(c, json!({ "error": e["text"].as_str().unwrap_or(&errors), "line": line, "lines": lines(&v, me, code) }));
        }
        send(c, json!({ "lines": lines(&v, me, code), "rust": v["rust"], "built": begin.elapsed().as_millis() as u64 }))?;

        let values = cache().join("play").join(format!("values-{}-{n}", std::process::id()));
        let r = self.launch(c, n, v["program"].as_str().unwrap_or(""), &values, code);
        let _ = std::fs::remove_file(&values);
        r
    }

    fn launch(&self, c: &mut TcpStream, n: u64, program: &str, values: &PathBuf, code: &str) -> std::io::Result<()> {
        let _ = std::fs::remove_file(values);
        let begin = Instant::now();
        let mut child = Command::new(program).env("HESSON_PLAY", values).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let (events, inbox) = channel();
        forward("out", child.stdout.take().unwrap(), events.clone());
        forward("err", child.stderr.take().unwrap(), events);
        if !self.join(n, child) {
            return send(c, json!({ "stopped": true }));
        }
        let mut seen = Values { path: values, file: None, rest: String::new() };
        let (mut printed, mut told) = (0, Instant::now());
        loop {
            let last = match inbox.recv_timeout(Duration::from_millis(100)) {
                Ok(first) => {
                    // Whatever else is printed in the next moment goes along, so that a program
                    // that prints line by line does not send a message for each
                    std::thread::sleep(Duration::from_millis(10));
                    let mut parts = vec![first];
                    for (kind, text) in inbox.try_iter().take(100) {
                        match parts.last_mut() {
                            Some(p) if p.0 == kind => p.1.push_str(&text),
                            _ => parts.push((kind, text)),
                        }
                    }
                    for (kind, text) in parts {
                        printed += text.len();
                        self.tell(c, json!({ kind: text }))?;
                    }
                    if printed > OUTPUT {
                        self.start(None);
                        return send(c, json!({ "err": "\nStopped, because this prints more than the page can show.\n", "stopped": true }));
                    }
                    false
                }
                Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => true,
            };
            if last || told.elapsed() > Duration::from_millis(100) {
                told = Instant::now();
                // Also when there is nothing new: writing fails once the page is gone
                self.tell(c, seen.next(code))?;
            }
            if last {
                break;
            }
        }
        match self.finish(n) {
            None => send(c, json!({ "stopped": true })),
            Some(exit) => send(c, json!({ "done": exit, "ran": begin.elapsed().as_millis() as u64 })),
        }
    }

    /// Like `send`, but if the page is gone the program has to stop.
    fn tell(&self, c: &mut TcpStream, v: Value) -> std::io::Result<()> {
        send(c, v).inspect_err(|_| {
            self.start(None);
        })
    }
}

/// Passes on what a program prints, without cutting characters in half.
fn forward(kind: &'static str, mut from: impl Read + Send + 'static, to: Sender<(&'static str, String)>) {
    std::thread::spawn(move || {
        let (mut buf, mut rest) = ([0; 8192], vec![]);
        while let Ok(n) = from.read(&mut buf) {
            rest.extend_from_slice(&buf[..n]);
            let whole = match std::str::from_utf8(&rest) {
                Err(e) if n > 0 && e.error_len().is_none() => e.valid_up_to(),
                _ => rest.len(),
            };
            let text = String::from_utf8_lossy(&rest[..whole]).into_owned();
            rest.drain(..whole);
            if !text.is_empty() && to.send((kind, text)).is_err() || n == 0 {
                return;
            }
        }
    });
}

/// The file in which the program notes the values of its statements.
struct Values<'a> {
    path: &'a PathBuf,
    file: Option<std::fs::File>,
    rest: String,
}

impl Values<'_> {
    /// What was added since the last time.
    fn next(&mut self, code: &str) -> Value {
        if self.file.is_none() {
            self.file = std::fs::File::open(self.path).ok();
        }
        let (mut values, mut counts) = (vec![], vec![]);
        if let Some(f) = &mut self.file {
            let at = f.stream_position().unwrap_or(0);
            // The last character may be there for only a part
            if f.read_to_string(&mut self.rest).is_err() {
                let _ = f.seek(std::io::SeekFrom::Start(at));
            }
        }
        let end = self.rest.rfind('\n').map_or(0, |i| i + 1);
        for l in self.rest[..end].lines() {
            let Some((id, text)) = l.split_once(' ') else { continue };
            let place = |id: &str| id.parse().ok().filter(|i: &usize| *i <= code.len());
            if let Some(id) = id.strip_prefix('#').and_then(place) {
                counts.push(json!([id, text.parse::<u64>().unwrap_or(0)]));
            } else if let Some(id) = place(id) {
                values.push(json!([id, unescape(text)]));
            }
        }
        self.rest.drain(..end);
        json!({ "values": values, "counts": counts })
    }
}

fn unescape(s: &str) -> String {
    let (mut out, mut it) = (String::new(), s.chars());
    while let Some(c) = it.next() {
        out.push(if c != '\\' { c } else {
            match it.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                _ => '\\',
            }
        });
    }
    out
}

fn line(code: &str, at: usize) -> usize {
    code.as_bytes()[..at.min(code.len())].iter().filter(|b| **b == b'\n').count()
}

/// What to show next to each line: the place of the statement, its line, and its types.
/// A method shows what it takes and returns.
fn lines(v: &Value, me: Option<usize>, code: &str) -> Vec<Value> {
    let Some(me) = me else { return vec![] };
    let mut all: Vec<(usize, usize, bool, &Value)> = vec![];
    for n in v["notes"].as_array().into_iter().flatten() {
        let at = |i: usize| n[1][i].as_u64().unwrap_or(0) as usize;
        let own = n[0] == 1 && n[3].as_array().is_some_and(|d| d.contains(&n[1]));
        if at(0) == me && (n[0] == 2 || own) {
            all.push((at(1), at(2), own, &n[2]));
        }
    }
    // The longest first, so that what is inside it on the same line can be left out
    all.sort_by_key(|a| (a.0, usize::MAX - a.1));
    let mut out: Vec<Value> = vec![];
    let mut busy: Option<(usize, usize, bool)> = None;
    for (lo, hi, method, texts) in all {
        let l = line(code, lo);
        if busy.is_some_and(|(on, end, m)| on == l && (m || lo < end)) {
            continue;
        }
        busy = Some((l, hi, method));
        out.push(json!({ "id": lo, "line": l, "method": method, "types": texts }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text() {
        assert_eq!(unescape("a\\nb\\\\n\\r"), "a\nb\\n\r");
        assert_eq!(line("a\nb\nc", 2), 1);
        assert_eq!(line("a", 9), 0);
        assert_ne!(key(), key());
        assert_eq!(key().len(), 32);
    }
}
