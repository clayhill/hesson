//! Projects, `Hesson.toml` and build directories.
use crate::{fail, packages, rustc, setup};
use hesson_syntax::canonical;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone)]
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
    /// Leave out the line numbers, for the smallest file
    pub strip: bool,
    /// For `hsn profile`
    pub frames: bool,
    /// An extension of Ruby
    pub ruby: bool,
    /// Where `Hesson.toml` is
    pub root: Option<PathBuf>,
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

pub fn settings(root: &Path) -> toml::Table {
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
    /// Built with other options, so everything needs a place of its own.
    pub fn profiled(mut self) -> Project {
        self.frames = true;
        self.target.push("profile");
        self.dir.as_mut_os_string().push("_profile");
        self
    }
    /// In a place of its own, because cargo gives the program the same name.
    pub fn stripped(mut self) -> Project {
        self.strip = true;
        self.target.push("strip");
        self
    }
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
    /// The same versions of crates for everything in a project, and as `Hesson.lock` has them.
    pub fn take_lock(&self) {
        let own = self.dir.join("Cargo.lock");
        let want = self.root.as_ref().filter(|_| !self.deps.is_empty()).map(|r| packages::locked_crates(r)).unwrap_or_default();
        // Built-in libraries start with the versions they were tested with
        let tested = if self.libs.is_empty() { vec![] } else { crates_in(include_str!("../../../Cargo.lock")) };
        let have = std::fs::read_to_string(&own).ok();
        let now = crates_in(have.as_deref().unwrap_or(""));
        if want.iter().all(|w| now.contains(w)) && (have.is_some() || want.is_empty() && tested.is_empty()) {
            return;
        }
        let major = |t: &toml::Table| {
            let text = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
            (text("name"), text("version").split('.').scan(true, |zero, p| std::mem::replace(zero, *zero && p == "0").then(|| p.to_string())).collect::<Vec<_>>())
        };
        let mut all = want.clone();
        all.extend(tested.into_iter().filter(|t| !want.iter().any(|w| major(w) == major(t))));
        let text: String = all.iter().map(|t| format!("\n[[package]]\n{t}")).collect();
        let _ = std::fs::write(own, format!("version = 4\n{text}"));
    }
    pub fn keep_lock(&self) {
        let Some(root) = &self.root else { return };
        let text = std::fs::read_to_string(self.dir.join("Cargo.lock")).unwrap_or_default();
        let Ok(t) = text.parse::<toml::Table>() else { return };
        let all: Vec<&toml::Table> = t.get("package").and_then(|p| p.as_array()).into_iter().flatten().filter_map(|p| p.as_table()).collect();
        let needs = |p: &toml::Table| -> Vec<String> {
            p.get("dependencies").and_then(|d| d.as_array()).into_iter().flatten().filter_map(|d| d.as_str().map(String::from)).collect()
        };
        // What the crates of the project need. The libraries of Hesson are not part of that
        let text = |p: &toml::Table, k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mut todo = all.iter().find(|p| text(p, "name") == self.name && !p.contains_key("source")).map(|p| needs(p)).unwrap_or_default();
        todo.retain(|d| d != "hesson-std");
        let mut used = vec![false; all.len()];
        while let Some(d) = todo.pop() {
            // `name`, `name version` or `name version (source)`
            let mut parts = d.split(' ');
            let (name, version) = (parts.next().unwrap_or(""), parts.next());
            for (i, p) in all.iter().enumerate() {
                if text(p, "name") == name && version.is_none_or(|v| text(p, "version") == v) && !std::mem::replace(&mut used[i], true) {
                    todo.extend(needs(p));
                }
            }
        }
        // A crate on this computer has no fixed version
        let list = all.iter().zip(used).filter(|(p, u)| *u && p.contains_key("source")).map(|(p, _)| (*p).clone()).collect();
        packages::lock_crates(root, list);
    }

    pub fn in_root(root: &Path, name: &str) -> Project {
        let deps = packages::crates(root);
        let out = root.join(".hesson");
        Project { name: name.into(), dir: out.join(name), target: out.join("target"), std: out.join("hesson-std"), deps, libs: vec![], triple: None, strip: false, frames: false, ruby: false, root: Some(root.into()) }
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
        Project { dir: cache.join("scripts").join(&name), target: cache.join("target"), std: cache.join("hesson-std"), name, deps: toml::Table::new(), libs: vec![], triple: None, strip: false, frames: false, ruby: false, root: None }
    }
}

fn crates_in(lock: &str) -> Vec<toml::Table> {
    let t: toml::Table = lock.parse().unwrap_or_default();
    t.get("package").and_then(|p| p.as_array()).into_iter().flatten().filter_map(|p| p.as_table()).filter(|p| p.contains_key("source")).cloned().collect()
}

/// The newest crates that Hesson.toml allows. Returns what changed.
pub fn update_crates(root: &Path, name: Option<&str>) -> Vec<String> {
    let pr = Project::in_root(root, "update");
    let old = packages::locked_crates(root);
    if pr.deps.is_empty() {
        packages::lock_crates(root, vec![]);
        return vec![];
    }
    setup::rust();
    rustc::write_runtime(&pr);
    rustc::write(&pr.dir.join("Cargo.toml"), &rustc::manifest(&pr));
    rustc::write(&pr.dir.join("src/main.rs"), "fn main() {}\n");
    pr.take_lock();
    let mut c = Command::new("cargo");
    c.args(["update", "--quiet", "--manifest-path"]).arg(pr.dir.join("Cargo.toml")).args(name);
    match c.output() {
        Ok(r) if r.status.success() => pr.keep_lock(),
        Ok(r) => fail(String::from_utf8_lossy(&r.stderr).trim().trim_start_matches("error: ")),
        Err(_) => fail("cannot run `cargo`; try `hsn setup`"),
    }
    let text = |t: &toml::Table, k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let new = packages::locked_crates(root);
    let versions = |l: &[toml::Table], n: &str| l.iter().filter(|t| text(t, "name") == n).map(|t| text(t, "version")).collect::<Vec<_>>().join(", ");
    let mut names: Vec<String> = new.iter().map(|t| text(t, "name")).collect();
    names.dedup();
    names.iter().filter_map(|n| {
        let (a, b) = (versions(&old, n), versions(&new, n));
        (!a.is_empty() && a != b).then(|| format!("{n} {a} -> {b}"))
    }).collect()
}

/// The file that a project starts with: `src/main.hsn`, or `src/<name>.hsn` of a package.
pub fn main_file(root: &Path) -> Option<PathBuf> {
    let name = settings(root).get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str()).map(|n| format!("src/{n}.hsn"));
    std::iter::once("src/main.hsn".to_string()).chain(name).map(|f| root.join(f)).find(|f| f.is_file())
}

pub fn create(name: &str, lib: bool) {
    let dir = Path::new(name);
    if dir.exists() {
        fail(format!("`{name}` already exists"));
    }
    let pkg = sanitize(&dir.file_name().map_or("app".into(), |n| n.to_string_lossy()));
    let class: String = pkg.split(['_', '-']).map(|w| w.chars().enumerate().map(|(i, c)| if i == 0 { c.to_ascii_uppercase() } else { c }).collect::<String>()).collect();
    if lib && !packages::good_name(&pkg) {
        fail(format!("`{pkg}` cannot be the name of a package; use small letters, digits, `-` and `_`"));
    }
    let toml = format!("[package]\nname = \"{pkg}\"\nversion = \"0.1.0\"\n\n# Other Hesson code; `hsn add --git <address>` adds a line here\n[packages]\n\n# Crates from crates.io, which `hsn add <name>` adds\n[dependencies]\n");
    let mut files = vec![("Hesson.toml".to_string(), toml), (".gitignore".into(), ".hesson/\ndoc/\n".into())];
    let mut put = |f: &str, text: String| files.push((f.into(), text));
    if lib {
        put(&format!("src/{pkg}.hsn"), format!("# Everything is in a module, because other packages may have classes with the same names\nmodule {class}\n  class Greeter\n    attr_reader :name\n\n    def initialize(@name : String)\n    end\n\n    def greeting\n      \"Hello, #{{name}}!\"\n    end\n  end\nend\n"));
        put(&format!("spec/{pkg}_spec.hsn"), format!("require \"../src/{pkg}\"\n\ndescribe \"{class}::Greeter\" do\n  it \"greets by name\" do\n    expect({class}::Greeter.new(\"Ada\").greeting).to eq(\"Hello, Ada!\")\n  end\nend\n"));
    } else {
        put("src/greeter.hsn", "class Greeter\n  attr_reader :name\n\n  def initialize(@name : String)\n  end\n\n  def greeting\n    \"Hello, #{name}!\"\n  end\nend\n".into());
        put("src/main.hsn", "require \"./greeter\"\n\nputs Greeter.new(\"Hesson\").greeting\n".into());
        put("spec/greeter_spec.hsn", "require \"../src/greeter\"\n\ndescribe \"Greeter\" do\n  it \"greets by name\" do\n    expect(Greeter.new(\"Ada\").greeting).to eq(\"Hello, Ada!\")\n  end\nend\n".into());
    }
    for (f, text) in files {
        let p = dir.join(f);
        if let Err(e) = std::fs::create_dir_all(p.parent().unwrap()).and_then(|_| std::fs::write(&p, text)) {
            fail(format!("cannot write {}: {e}", p.display()));
        }
    }
    println!("Created {name}\n\n  cd {name}\n{}  hsn test", if lib { "" } else { "  hsn run\n" });
}
