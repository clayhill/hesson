//! `hsn debug`, from the terminal and the way an editor talks to it.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

fn root() -> PathBuf {
    hesson_syntax::canonical(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn hsn() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_hsn"));
    c.current_dir(root()).env("HESSON_CACHE", root().join("target/hsn-cache")).env("NO_COLOR", "1");
    c.stdin(Stdio::piped()).stdout(Stdio::piped());
    c
}

/// Types the commands in `steps.txt`, and compares everything that appears with `steps.out`.
#[test]
fn terminal() {
    let dir = root().join("tests/debug");
    let mut c = hsn().args(["debug", "tests/debug/steps.hsn"]).stderr(Stdio::piped()).spawn().unwrap();
    c.stdin.take().unwrap().write_all(&std::fs::read(dir.join("steps.txt")).unwrap()).unwrap();
    let o = c.wait_with_output().unwrap();
    let got = String::from_utf8(o.stdout).unwrap() + "---\n" + &String::from_utf8(o.stderr).unwrap();
    if std::env::var_os("UPDATE").is_some() {
        std::fs::write(dir.join("steps.out"), &got).unwrap();
    }
    assert_eq!(got, std::fs::read_to_string(dir.join("steps.out")).unwrap());
    assert_eq!(o.status.code(), Some(1));
}

struct Editor {
    child: Child,
    to: ChildStdin,
    from: BufReader<ChildStdout>,
    seq: u64,
    /// Events that came before the answer
    events: Vec<Value>,
}

impl Editor {
    fn message(&mut self) -> Value {
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert!(self.from.read_line(&mut line).unwrap() > 0, "hsn stopped");
            match line.trim().split_once(": ") {
                Some((_, n)) => length = n.parse().unwrap(),
                None => break,
            }
        }
        let mut body = vec![0; length];
        self.from.read_exact(&mut body).unwrap();
        serde_json::from_slice(&body).unwrap()
    }
    fn ask(&mut self, command: &str, arguments: Value) -> Value {
        self.seq += 1;
        let body = json!({ "seq": self.seq, "type": "request", "command": command, "arguments": arguments }).to_string();
        write!(self.to, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        loop {
            let m = self.message();
            if m["type"] == "response" {
                assert_eq!((m["request_seq"].as_u64(), m["command"].as_str()), (Some(self.seq), Some(command)));
                return m;
            }
            self.events.push(m);
        }
    }
    fn wait(&mut self, event: &str) -> Value {
        loop {
            if let Some(i) = self.events.iter().position(|e| e["event"] == event) {
                return self.events.remove(i);
            }
            let m = self.message();
            self.events.push(m);
        }
    }
    fn top(&mut self) -> (u64, String) {
        let s = self.ask("stackTrace", json!({ "threadId": 1 }));
        let f = &s["body"]["stackFrames"][0];
        assert!(f["source"]["path"].as_str().unwrap().ends_with("steps.hsn"));
        (f["line"].as_u64().unwrap(), f["name"].as_str().unwrap().into())
    }
}

#[test]
fn editor() {
    let mut child = hsn().args(["debug", "--dap"]).spawn().unwrap();
    let (to, from) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()));
    let mut e = Editor { child, to, from, seq: 0, events: vec![] };
    // A copy, because the other test builds the same program at the same time
    let file = root().join("target/test-debug/steps.hsn");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::copy(root().join("tests/debug/steps.hsn"), &file).unwrap();
    assert_eq!(e.ask("initialize", json!({}))["body"]["supportsConfigurationDoneRequest"], true);
    // A mistake in the program arrives as text, and does not end anything
    assert_eq!(e.ask("launch", json!({ "program": root().join("tests/errors/arity.hsn") }))["success"], false);
    assert!(e.wait("output")["body"]["output"].as_str().unwrap().contains("arity.hsn:"));
    assert_eq!(e.ask("launch", json!({ "program": file }))["success"], true);
    e.wait("initialized");
    let b = e.ask("setBreakpoints", json!({ "source": { "path": file }, "breakpoints": [{ "line": 8 }, { "line": 12 }, { "line": 900 }] }));
    let b = &b["body"]["breakpoints"];
    // An empty line stands for the next one with code
    assert_eq!((&b[0]["line"], &b[1]["line"], &b[2]["verified"]), (&json!(8), &json!(15), &json!(false)));
    e.ask("setBreakpoints", json!({ "source": { "path": file }, "breakpoints": [{ "line": 8 }] }));
    e.ask("configurationDone", json!({}));
    assert_eq!(e.wait("stopped")["body"]["reason"], "breakpoint");
    assert_eq!(e.top(), (8, "Account#deposit".into()));
    assert_eq!(e.ask("scopes", json!({ "frameId": 1 }))["body"]["scopes"][0]["variablesReference"], 1);
    let vars = e.ask("variables", json!({ "variablesReference": 1 }));
    assert!(vars["body"]["variables"].as_array().unwrap().iter().any(|v| v["name"] == "@balance" && v["value"] == "5"), "{vars}");
    assert_eq!(e.ask("evaluate", json!({ "expression": "amount" }))["body"]["result"], "10");
    assert_eq!(e.ask("evaluate", json!({ "expression": "nothing" }))["success"], false);
    e.ask("stepOut", json!({}));
    e.wait("stopped");
    assert_eq!(e.top(), (16, "twice".into()));
    e.ask("setBreakpoints", json!({ "source": { "path": file }, "breakpoints": [] }));
    e.ask("continue", json!({}));
    // `debugger` in the program
    assert_eq!(e.wait("stopped")["body"]["reason"], "step");
    assert_eq!(e.top(), (32, "main program".into()));
    e.ask("next", json!({}));
    assert_eq!(e.wait("output")["body"]["output"], "[86, 88]\n");
    e.wait("stopped");
    e.ask("continue", json!({}));
    assert_eq!(e.wait("exited")["body"]["exitCode"], 1);
    // It can arrive in several parts
    let rest: String = e.events.iter().filter_map(|e| e["body"]["output"].as_str()).collect();
    assert!(rest.contains("steps.hsn:33"), "{rest}");
    e.wait("terminated");
    e.ask("disconnect", json!({}));
    assert!(e.child.wait().unwrap().success());
}

/// The numbers differ every time, but not what comes first.
#[test]
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn profile() {
    let dir = root().join("target/test-profile");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("work.hsn");
    std::fs::write(&file, "\
class Work
  def heavy(n)
    count = Hash(String, Int).new(0)
    n.times { |i| count[\"w#{i % 5000}\"] += 1 }
    count.size
  end

  def light(n) = (1..n).sum
end

w = Work.new
puts w.light(1000) + w.heavy(1_500_000)
exit 3
").unwrap();
    let o = hsn().arg("profile").arg(&file).output().unwrap();
    let (out, err) = (String::from_utf8(o.stdout).unwrap(), String::from_utf8(o.stderr).unwrap());
    assert_eq!((out.as_str(), o.status.code()), ("505500\n", Some(3)), "{err}");
    let after = |head: &str| {
        let line = err.lines().skip_while(|l| !l.contains(head)).nth(1).unwrap_or_else(|| panic!("{err}"));
        let (part, rest) = line.split_once('%').unwrap();
        (part.trim().parse::<f64>().unwrap(), rest.to_string())
    };
    let (own, name) = after("total  method");
    assert!(own > 50.0 && name.ends_with("Work#heavy"), "{err}");
    let (own, at) = after("time  line");
    assert!(own > 50.0 && at.contains("work.hsn:4 "), "{err}");
    for name in ["flame.html", "flame.txt"] {
        let to = dir.join(name);
        assert_eq!(hsn().args(["profile", "-o"]).arg(&to).arg(&file).output().unwrap().status.code(), Some(3));
        assert!(std::fs::read_to_string(to).unwrap().contains("Work#heavy"));
    }
}
