//! Projects, `Hesson.toml` and build directories.
use crate::fail;
use hesson_syntax::canonical;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

pub struct Project {
    pub name: String,
    /// Generated Cargo project
    pub dir: PathBuf,
    pub target: PathBuf,
    /// The runtime crate
    pub std: PathBuf,
    /// `[dependencies]` from Hesson.toml
    pub deps: toml::Table,
    /// Features of the runtime crate that the program needs
    pub libs: Vec<&'static str>,
    /// Another system to build for
    pub triple: Option<String>,
    /// An extension of Ruby
    pub ruby: bool,
}

pub fn find_root(from: &Path) -> Option<PathBuf> {
    from.ancestors().find(|d| d.join("Hesson.toml").is_file()).map(PathBuf::from)
}

/// Where loose files are built.
pub fn cache() -> PathBuf {
    std::env::var_os("HESSON_CACHE").and_then(|p| std::path::absolute(p).ok()).unwrap_or_else(|| {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or(home.join(".cache")).join("hesson")
    })
}

fn sanitize(n: &str) -> String {
    let s: String = n.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    if s.starts_with(|c: char| c.is_ascii_alphabetic()) { s } else { format!("hsn_{s}") }
}

fn settings(root: &Path) -> toml::Table {
    let file = root.join("Hesson.toml");
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| fail(format!("cannot read {}: {e}", file.display())));
    text.parse().unwrap_or_else(|e| fail(format!("{}: {e}", file.display())))
}

/// `[package]` of the project that a file is in.
pub fn package(entry: &Path) -> Option<(PathBuf, toml::Table)> {
    let root = find_root(canonical(entry).ok()?.parent()?)?;
    let p = settings(&root).get("package").and_then(|p| p.as_table()).cloned().unwrap_or_default();
    Some((root, p))
}

impl Project {
    pub fn binary(&self, release: bool) -> PathBuf {
        if self.ruby {
            let (pre, post) = (std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
            let dir = self.triple.as_ref().map_or(self.target.clone(), |t| self.target.join(t));
            return dir.join(if release { "release" } else { "debug" }).join(format!("{pre}{}{post}", self.name.replace('-', "_")));
        }
        let (dir, exe) = match &self.triple {
            Some(t) => (self.target.join(t), crate::cross::suffix(t)),
            None => (self.target.clone(), std::env::consts::EXE_SUFFIX),
        };
        dir.join(if release { "release" } else { "debug" }).join(format!("{}{exe}", self.name))
    }
    fn locks(&self) -> (PathBuf, PathBuf) {
        // Cargo drops what a program does not use, so each set of libraries has its own file
        let name = if self.libs.is_empty() { "Cargo.lock".into() } else { format!("Cargo-{}.lock", self.libs.join("-")) };
        (self.std.with_file_name(name), self.dir.join("Cargo.lock"))
    }
    /// Bindings and programs of a project must agree on the versions of crates.
    pub fn take_lock(&self) {
        let (shared, own) = self.locks();
        if !self.deps.is_empty() {
            let from = if shared.is_file() { shared } else { self.std.with_file_name("Cargo.lock") };
            if from.is_file() && std::fs::read(&from).ok() != std::fs::read(&own).ok() {
                let _ = std::fs::copy(from, &own);
            }
        }
        // Built-in libraries start with the versions they were tested with
        if !self.libs.is_empty() && !own.is_file() {
            let _ = std::fs::write(own, include_str!("../../../Cargo.lock"));
        }
    }
    pub fn keep_lock(&self) {
        let (shared, own) = self.locks();
        if !self.deps.is_empty() && std::fs::read(&shared).ok() != std::fs::read(&own).ok() {
            let _ = std::fs::copy(own, shared);
        }
    }

    pub fn in_root(root: &Path, name: &str) -> Project {
        let mut deps = match settings(root).get("dependencies") {
            None => toml::Table::new(),
            Some(toml::Value::Table(d)) => d.clone(),
            Some(_) => fail(format!("{}: `dependencies` must be a table", root.join("Hesson.toml").display())),
        };
        // Paths are relative to the project, not to the generated crate
        for (_, d) in deps.iter_mut() {
            if let Some(toml::Value::String(p)) = d.get_mut("path") {
                *p = root.join(&*p).display().to_string();
            }
        }
        let out = root.join(".hesson");
        Project { name: name.into(), dir: out.join(name), target: out.join("target"), std: out.join("hesson-std"), deps, libs: vec![], triple: None, ruby: false }
    }
    pub fn of(entry: &Path) -> Project {
        let entry = canonical(entry).unwrap();
        let stem = sanitize(&entry.file_stem().unwrap().to_string_lossy());
        if let Some(root) = find_root(entry.parent().unwrap()) {
            let t = settings(&root);
            let name = t.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str());
            let name = match name {
                Some(n) if entry == root.join("src/main.hsn") => sanitize(n),
                _ => stem,
            };
            return Project::in_root(&root, &name);
        }
        // Loose files build in a cache directory that shares the compiled runtime
        let cache = cache();
        let mut h = DefaultHasher::new();
        entry.hash(&mut h);
        let name = format!("{stem}_{:08x}", h.finish() as u32);
        Project { dir: cache.join("scripts").join(&name), target: cache.join("target"), std: cache.join("hesson-std"), name, deps: toml::Table::new(), libs: vec![], triple: None, ruby: false }
    }
}

pub fn create(name: &str) {
    let dir = Path::new(name);
    if dir.exists() {
        fail(format!("`{name}` already exists"));
    }
    let pkg = sanitize(&dir.file_name().map_or("app".into(), |n| n.to_string_lossy()));
    let files = [
        ("Hesson.toml", format!("[package]\nname = \"{pkg}\"\nversion = \"0.1.0\"\n\n# Crates from crates.io; `require \"name\"` makes one available\n[dependencies]\n")),
        (".gitignore", ".hesson/\ndoc/\n".into()),
        ("src/greeter.hsn", "class Greeter\n  attr_reader :name\n\n  def initialize(@name : String)\n  end\n\n  def greeting\n    \"Hello, #{name}!\"\n  end\nend\n".into()),
        ("src/main.hsn", "require \"./greeter\"\n\nputs Greeter.new(\"Hesson\").greeting\n".into()),
        ("spec/greeter_spec.hsn", "require \"../src/greeter\"\n\ndescribe \"Greeter\" do\n  it \"greets by name\" do\n    expect(Greeter.new(\"Ada\").greeting).to eq(\"Hello, Ada!\")\n  end\nend\n".into()),
    ];
    for (f, text) in files {
        let p = dir.join(f);
        if let Err(e) = std::fs::create_dir_all(p.parent().unwrap()).and_then(|_| std::fs::write(&p, text)) {
            fail(format!("cannot write {}: {e}", p.display()));
        }
    }
    println!("Created {name}\n\n  cd {name}\n  hsn run\n  hsn test");
}
