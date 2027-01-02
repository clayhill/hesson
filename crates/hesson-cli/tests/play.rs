//! Uses `hsn play` the way its page does, and the way a page that should not get in would.
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Server {
    child: Child,
    port: u16,
    key: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(args: &[&str]) -> Server {
    let root = hesson_syntax::canonical(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
    // Port 0 lets the system choose a free one
    let mut child = Command::new(env!("CARGO_BIN_EXE_hsn")).args(["play", "--no-open", "--port", "0"]).args(args).current_dir(&root)
        .env("HESSON_CACHE", root.join("target/hsn-cache")).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let address = line.trim().strip_prefix("Hesson runs at http://127.0.0.1:").unwrap();
    let (port, key) = address.split_once("/?key=").unwrap();
    Server { port: port.parse().unwrap(), key: key.into(), child }
}

impl Server {
    /// The status and the rest of the answer.
    fn request(&self, first: &str, host: &str, key: Option<&str>, body: &str) -> (u16, String) {
        let mut c = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let key = key.map_or(String::new(), |k| format!("X-Hesson-Key: {k}\r\n"));
        write!(c, "{first} HTTP/1.1\r\nHost: {host}:{}\r\n{key}Content-Length: {}\r\n\r\n{body}", self.port, body.len()).unwrap();
        let mut all = String::new();
        c.read_to_string(&mut all).unwrap();
        let (head, body) = all.split_once("\r\n\r\n").unwrap();
        (head.split(' ').nth(1).unwrap().parse().unwrap(), body.into())
    }
    fn run(&self, code: &str) -> Vec<Value> {
        let (status, body) = self.request("POST /run", "127.0.0.1", Some(&self.key), code);
        assert_eq!(status, 200);
        body.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }
}

fn all(answer: &[Value], key: &str) -> Vec<Value> {
    answer.iter().filter_map(|a| a[key].as_array()).flatten().cloned().collect()
}

fn text(answer: &[Value], key: &str) -> String {
    answer.iter().filter_map(|a| a[key].as_str()).collect()
}

#[test]
fn only_for_its_own_page() {
    let s = start(&[]);
    let page = format!("GET /?key={}", s.key);
    let (status, body) = s.request(&page, "127.0.0.1", None, "");
    assert!(status == 200 && body.contains("class Account"));
    assert!(!body.contains("{{"));
    assert_eq!(s.request(&page, "localhost", None, "").0, 200);

    // A name that someone else pointed at this machine
    assert_eq!(s.request(&page, "evil.example", None, "").0, 403);
    assert_eq!(s.request("POST /run", "evil.example", Some(&s.key), "puts 1").0, 403);
    // A page or a program that does not know the key
    for (first, key) in [("GET /", None), ("GET /?key=", None), ("GET /?key=0", None), ("POST /run", None), ("POST /run", Some("0")), ("POST /stop", None)] {
        let (status, body) = s.request(first, "127.0.0.1", key, "puts 1");
        assert_eq!(status, 403, "{first}");
        assert!(!body.contains(&s.key));
    }
    // The key in the address is only for opening the page
    assert_eq!(s.request(&format!("POST /run?key={}", s.key), "127.0.0.1", None, "puts 1").0, 403);
    assert_eq!(s.request(&format!("GET /run?key={}", s.key), "127.0.0.1", None, "").0, 404);
}

#[test]
fn values_and_types() {
    let s = start(&[]);
    let code = "def twice(x) = x * 2\nlist = []\n12.times { |i| list << twice(i) }\nputs \"é\"\nword = \"a\\nb\"\nif list.size > 3\n  word\nend\nnil\n";
    let a = s.run(code);
    let types: Vec<(u64, String)> = all(&a, "lines").iter().map(|l| (l["line"].as_u64().unwrap(), l["types"][0].as_str().unwrap().into())).collect();
    let want = [(0, "twice(x : Int) : Int"), (1, "Array(Int)"), (2, "Array(Int)"), (4, "String"), (6, "String")];
    assert_eq!(types, want.map(|(l, t)| (l, t.to_string())));
    assert_eq!(text(&a, "out"), "é\n");
    let at = |s: &str| code.find(s).unwrap() as u64;
    let values: Vec<Value> = all(&a, "values").into_iter().filter(|v| v[0] == at("word =") || v[0] == at("list = ")).collect();
    assert_eq!(values, serde_json::json!([[at("list = "), "[]"], [at("word ="), "\"a\\nb\""]]).as_array().unwrap().clone());
    assert!(all(&a, "counts").contains(&serde_json::json!([at("list <<"), 12])));
    assert!(text(&a, "rust").contains("fn twice(x: i64) -> i64"));
    assert_eq!(a.last().unwrap()["done"], 0);

    let a = s.run("x = 1\nx + nil\n");
    assert_eq!(a.last().unwrap()["line"], 1);
    assert!(text(&a, "error").contains("no version of Int `+` accepts Nil"));

    let a = s.run("puts 1\nraise \"no\"\n");
    assert_eq!(text(&a, "err"), "Unhandled exception: no (RuntimeError)\n  at play.hsn:2\n");
    assert_eq!(a.last().unwrap()["done"], 1);
}

#[test]
fn stops() {
    let s = start(&["examples/hello.hsn"]);
    let begin = Instant::now();
    std::thread::scope(|t| {
        let r = t.spawn(|| s.run("sleep 60"));
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(s.request("POST /stop", "127.0.0.1", Some(&s.key), "").0, 200);
        assert_eq!(r.join().unwrap().last().unwrap()["stopped"], true);
    });
    // More output than a page can show
    assert_eq!(s.run("loop { puts \"again and again\" }").last().unwrap()["stopped"], true);
    assert!(begin.elapsed() < Duration::from_secs(50));
}
