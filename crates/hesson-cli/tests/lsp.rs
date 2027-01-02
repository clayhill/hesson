//! Talks to `hsn lsp` the way an editor does.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Editor {
    server: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    id: i64,
}

impl Editor {
    fn start(dir: &Path) -> Editor {
        let mut server = Command::new(env!("CARGO_BIN_EXE_hsn")).arg("lsp").current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        // An answer that never comes would keep CI waiting
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(240));
            eprintln!("the language server takes too long");
            std::process::exit(1);
        });
        let (input, output) = (server.stdin.take(), BufReader::new(server.stdout.take().unwrap()));
        let mut e = Editor { server, input, output, id: 0 };
        let r = e.ask("initialize", json!({ "capabilities": {} }));
        assert_eq!(r["capabilities"]["hoverProvider"], true);
        e.tell("initialized", json!({}));
        e
    }
    fn send(&mut self, v: Value) {
        let s = v.to_string();
        let i = self.input.as_mut().unwrap();
        write!(i, "Content-Length: {}\r\n\r\n{s}", s.len()).unwrap();
        i.flush().unwrap();
    }
    fn tell(&mut self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }
    fn receive(&mut self) -> Value {
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert!(self.output.read_line(&mut line).unwrap() > 0, "the server stopped");
            if let Some(n) = line.strip_prefix("Content-Length: ") {
                length = n.trim().parse().unwrap();
            }
            if line.trim().is_empty() {
                break;
            }
        }
        let mut body = vec![0; length];
        self.output.read_exact(&mut body).unwrap();
        serde_json::from_slice(&body).unwrap()
    }
    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": self.id, "method": method, "params": params }));
        loop {
            let m = self.receive();
            if m["id"] == self.id {
                return if m["error"].is_null() { m["result"].clone() } else { m["error"].clone() };
            }
        }
    }
    /// The messages for `file`, once a check is done.
    fn errors(&mut self, file: &Path) -> Vec<Value> {
        loop {
            let m = self.receive();
            if m["method"] == "textDocument/publishDiagnostics" && m["params"]["uri"] == uri(file) {
                return m["params"]["diagnostics"].as_array().unwrap().clone();
            }
        }
    }
    fn open(&mut self, file: &Path) -> Vec<Value> {
        let text = std::fs::read_to_string(file).unwrap();
        self.tell("textDocument/didOpen", json!({ "textDocument": { "uri": uri(file), "languageId": "hesson", "version": 1, "text": text } }));
        self.errors(file)
    }
    fn change(&mut self, file: &Path, text: &str) {
        self.tell("textDocument/didChange", json!({ "textDocument": { "uri": uri(file), "version": 2 }, "contentChanges": [{ "text": text }] }));
    }
    fn hover(&mut self, file: &Path, line: u32, character: u32) -> String {
        let r = self.ask("textDocument/hover", json!({ "textDocument": { "uri": uri(file) }, "position": { "line": line, "character": character } }));
        r["contents"]["value"].as_str().unwrap_or("").replace("```hesson\n", "").replace("\n```", "")
    }
    /// File, line and column
    fn definition(&mut self, file: &Path, line: u32, character: u32) -> (String, u64, u64) {
        let r = self.ask("textDocument/definition", json!({ "textDocument": { "uri": uri(file) }, "position": { "line": line, "character": character } }));
        let name = r[0]["uri"].as_str().unwrap_or("").rsplit('/').next().unwrap().to_string();
        let at = &r[0]["range"]["start"];
        (name, at["line"].as_u64().unwrap_or(99), at["character"].as_u64().unwrap_or(99))
    }
    fn close(mut self) {
        assert_eq!(self.ask("shutdown", Value::Null), Value::Null);
        self.tell("exit", Value::Null);
        assert!(self.server.wait().unwrap().success());
    }
}

fn uri(p: &Path) -> String {
    let p = p.display().to_string().replace('\\', "/");
    format!("file://{}{p}", if cfg!(windows) { "/" } else { "" })
}

fn folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    hesson_syntax::canonical(&dir).unwrap()
}

#[test]
fn project() {
    let dir = folder("test-lsp");
    assert!(Command::new(env!("CARGO_BIN_EXE_hsn")).current_dir(&dir).args(["new", "demo"]).output().unwrap().status.success());
    let demo = dir.join("demo");
    let (main, greeter, spec) = (demo.join("src/main.hsn"), demo.join("src/greeter.hsn"), demo.join("spec/greeter_spec.hsn"));
    let mut e = Editor::start(&demo);
    assert!(e.open(&main).is_empty());

    // puts Greeter.new("Hesson").greeting
    assert_eq!(e.hover(&main, 2, 6), "class Greeter");
    assert_eq!(e.hover(&main, 2, 14), "Greeter.new(name : String) : Greeter");
    assert_eq!(e.hover(&main, 2, 30), "Greeter#greeting : String");
    assert_eq!(e.hover(&main, 1, 0), "");
    assert_eq!(e.definition(&main, 2, 30), ("greeter.hsn".into(), 6, 6));
    assert_eq!(e.definition(&main, 2, 6), ("greeter.hsn".into(), 0, 6));
    assert_eq!(e.definition(&main, 0, 12), ("greeter.hsn".into(), 0, 0));

    // A file of the project knows its types from the program that uses it
    assert!(e.open(&greeter).is_empty());
    assert_eq!(e.hover(&greeter, 7, 14), "Greeter#name : String");
    assert_eq!(e.definition(&greeter, 7, 14), ("greeter.hsn".into(), 1, 2));

    // A mistake that is not saved yet, seen from both files
    let good = std::fs::read_to_string(&greeter).unwrap();
    e.change(&greeter, &good.replace("\"Hello, #{name}!\"", "é = 1\n    name + 1"));
    let found = e.errors(&greeter);
    assert_eq!(found.len(), 1);
    assert!(found[0]["message"].as_str().unwrap().contains("Int"), "{found:?}");
    assert_eq!(found[0]["range"]["start"], json!({ "line": 8, "character": 11 }));
    // What was known before the mistake is still there
    assert_eq!(e.hover(&main, 2, 30), "Greeter#greeting : String");
    assert_eq!(e.hover(&greeter, 1, 0), "");

    // Text that cannot be parsed, and back
    e.change(&greeter, "class Greeter\n  def (");
    assert_eq!(e.errors(&greeter).len(), 1);
    e.change(&greeter, &format!("# one more line\n{good}"));
    assert!(e.errors(&greeter).is_empty());
    assert_eq!(e.definition(&main, 2, 30), ("greeter.hsn".into(), 7, 6));

    assert!(e.open(&spec).is_empty());
    assert_eq!(e.definition(&spec, 4, 37), ("greeter.hsn".into(), 7, 6));

    let layout = |e: &mut Editor, text: &str| {
        e.change(&greeter, text);
        let _ = e.errors(&greeter);
        e.ask("textDocument/formatting", json!({ "textDocument": { "uri": uri(&greeter) }, "options": {} }))
    };
    let edits = layout(&mut e, &good.replace("  ", ""));
    assert_eq!(edits[0]["newText"], json!(good));
    assert_eq!(edits[0]["range"]["start"], json!({ "line": 0, "character": 0 }));
    assert_eq!(layout(&mut e, "class Greeter\n  def ("), json!([]));
    assert_eq!(layout(&mut e, &good), json!([]));

    assert_eq!(e.ask("textDocument/rename", json!({}))["code"], -32601);

    // A mistake in the project file is an error, not the end
    let toml = std::fs::read_to_string(demo.join("Hesson.toml")).unwrap();
    std::fs::write(demo.join("Hesson.toml"), "[package\n").unwrap();
    e.tell("textDocument/didSave", json!({ "textDocument": { "uri": uri(&main) } }));
    let _ = e.errors(&main);
    std::fs::write(demo.join("Hesson.toml"), toml).unwrap();
    e.tell("textDocument/didSave", json!({ "textDocument": { "uri": uri(&main) } }));
    assert!(e.errors(&main).is_empty());
    e.close();
}

#[test]
fn single_file() {
    let file = folder("test-lsp-file").join("a b.hsn");
    std::fs::write(&file, "class Counter\n  def initialize\n    @n = 0\n  end\n\n  def add(by)\n    @n += by\n  end\n\n  def unused(x)\n    x\n  end\nend\n\nc = Counter.new\nc.add(2)\nitems = []\nitems << \"a\" << \"b\"\nputs items.map { |s| s.size }.sum\ndef show(v) = v\nshow(1)\nshow(\"x\")\n").unwrap();
    let mut e = Editor::start(file.parent().unwrap());
    let mark = |s: &str| s.replace(' ', "%20");
    let text = std::fs::read_to_string(&file).unwrap();
    let doc = json!({ "uri": mark(&uri(&file)) });
    e.tell("textDocument/didOpen", json!({ "textDocument": { "uri": doc["uri"], "text": text } }));
    loop {
        let m = e.receive();
        if m["method"] == "textDocument/publishDiagnostics" {
            assert_eq!(m["params"], json!({ "uri": doc["uri"], "diagnostics": [] }));
            break;
        }
    }
    let encoded = PathBuf::from(mark(&file.display().to_string()));
    let mut hover = |line, at| e.hover(&encoded, line, at);
    assert_eq!(hover(6, 5), "@n : Int");
    assert_eq!(hover(5, 7), "Counter#add(by : Int) : Int");
    assert_eq!(hover(9, 7), "Counter#unused(x)Nothing calls this, so it has not been checked.".replace(")N", ")\nN"));
    assert_eq!(hover(16, 0), "items : Array(String)");
    assert_eq!(hover(18, 12), "Enumerable#map(&block : String -> Int) : Array(Int)");
    assert_eq!(hover(18, 18), "s : String");
    assert_eq!(hover(19, 9), "v : Int\nv : String");
    assert_eq!(e.definition(&encoded, 6, 5).1, 2);
    e.close();
}
