//! Bindings for the crates in Hesson.toml, made when a program requires one.
//!
//! rustdoc can write a crate's API as JSON. Stable Rust does that only with
//! `RUSTC_BOOTSTRAP`, so everything that depends on it stays in this file.
use crate::project::{find_root, settings, Project};
use crate::rustc::{manifest, write, write_runtime};
use crate::{fail, setup, LIBS, PRELUDE, REGEXP};
use hesson_bind::{generate, World};
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Part of the cache key: raise it when the same crate gives other bindings.
const VERSION: u32 = 2;

fn lib(name: &str) -> String {
    name.replace('-', "_")
}

/// The project and the crate, if `require` names a dependency and not a file.
pub fn wanted(main: Option<&Path>, from: &Path, name: &str) -> Option<(PathBuf, String)> {
    if name.contains(['/', '.']) {
        return None;
    }
    let owner = find_root(std::path::absolute(from).ok()?.parent()?)?;
    // A package has to name its own crates, but the whole program shares them
    settings(&owner).get("dependencies")?.as_table()?.keys().find(|k| lib(k) == lib(name))?;
    let root = main.map_or(owner, PathBuf::from);
    let pr = project(&root);
    let key = pr.deps.keys().find(|k| lib(k) == lib(name))?.clone();
    Some((root, key))
}

fn project(root: &Path) -> Project {
    Project::in_root(root, "bindings")
}

fn cargo(pr: &Project, args: &[&str]) -> Output {
    setup::rust();
    let mut c = Command::new("cargo");
    c.args(args).arg("--quiet").arg("--manifest-path").arg(pr.dir.join("Cargo.toml"));
    c.env("CARGO_TARGET_DIR", &pr.target).env("RUSTC_BOOTSTRAP", "1").env("RUSTDOCFLAGS", "-Zunstable-options --output-format json --cap-lints allow");
    c.output().unwrap_or_else(|_| fail("cannot run `cargo`; try `hsn setup`"))
}

fn doc(pr: &Project, package: &str) -> Result<String, String> {
    let r = cargo(pr, &["doc", "--no-deps", "-p", package]);
    if !r.status.success() {
        return Err(String::from_utf8_lossy(&r.stderr).trim().to_string());
    }
    let dir = pr.target.join("doc");
    std::fs::read_to_string(dir.join(format!("{}.json", lib(package)))).map_err(|e| format!("rustdoc wrote no JSON: {e}"))
}

fn hash(parts: &[&str]) -> String {
    let mut h = DefaultHasher::new();
    (VERSION, env!("CARGO_PKG_VERSION"), parts).hash(&mut h);
    format!("{:016x}", h.finish())
}

/// The file with the bindings of a crate, made if it is missing or old.
pub fn file(root: &Path, name: &str) -> Result<PathBuf, String> {
    let mut pr = project(root);
    let out = pr.std.with_file_name("bind");
    pr.dir = out.join(lib(name));
    // Cargo tells packages in one target directory apart by name
    pr.name = format!("bind_{}", lib(name));
    let dep = pr.deps[name].clone();
    let package = dep.get("package").and_then(|p| p.as_str()).unwrap_or(name).to_string();
    let krate = lib(name);
    let hsn = out.join(format!("{krate}.hsn"));
    let stamp = out.join(format!("{krate}.stamp"));
    let old = std::fs::read_to_string(&stamp).unwrap_or_default();
    setup::rust();
    let rustc = Command::new("rustc").arg("-V").output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    // Published versions do not change; the source of a local crate does
    let local = dep.get("path").is_some();
    let mut key = hash(&[&pr.deps.to_string(), &rustc]);
    if !local && old == key && hsn.is_file() {
        return Ok(hsn);
    }

    write_runtime(&pr);
    write(&pr.dir.join("Cargo.toml"), &manifest(&pr));
    pr.take_lock();
    let source = pr.dir.join("src/lib.rs");
    if !source.is_file() {
        write(&source, "");
    }
    if !local || old.is_empty() {
        eprintln!("Reading the crate {name}, once...");
    }
    let json = doc(&pr, &package).map_err(|e| format!("cannot read the crate `{name}`\n{e}"))?;
    if local {
        key = hash(&[&key, &json]);
        if old == key && hsn.is_file() {
            return Ok(hsn);
        }
    }
    let mut world = World::new(&krate, &json).map_err(|e| format!("cannot read the crate `{name}`: {e}"))?;
    for (other, path) in world.exported.clone() {
        // Without it, only the types of that crate are missing
        if let Ok(j) = doc(&pr, &other).or_else(|_| doc(&pr, &other.replace('_', "-"))) {
            let _ = world.add(&path, &j);
        }
    }
    let mut b = generate(&world, &krate, &core_names());

    // rustc has the last word on each function
    for round in 0.. {
        let (text, lines) = b.candidates();
        write(&source, &text);
        let r = cargo(&pr, &["check", "--message-format=json"]);
        if r.status.success() {
            break;
        }
        let mut bad = HashSet::new();
        for line in String::from_utf8_lossy(&r.stdout).lines() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
            let m = &v["message"];
            if v["reason"] != "compiler-message" || m["level"] != "error" {
                continue;
            }
            if std::env::var_os("HESSON_BIND_DEBUG").is_some() {
                eprintln!("{}", m["rendered"].as_str().unwrap_or(""));
            }
            for s in m["spans"].as_array().into_iter().flatten().filter(|s| s["is_primary"] == true) {
                // An error inside a macro points at the crate; its callers say where it was used
                let mut s = s;
                while !s["expansion"].is_null() && s["file_name"].as_str().is_none_or(|f| !f.ends_with("src/lib.rs")) {
                    s = &s["expansion"]["span"];
                }
                let at = s["line_start"].as_u64().unwrap_or(0) as u32;
                let i = lines.partition_point(|l| l.0 <= at);
                if i > 0 {
                    bad.insert(lines[i - 1].1);
                }
            }
        }
        if bad.is_empty() || round > 20 {
            return Err(format!("cannot check the bindings of `{name}`\n{}", String::from_utf8_lossy(&r.stderr).trim()));
        }
        bad.into_iter().for_each(|id| b.reject(id));
    }
    pr.keep_lock();
    let (text, rust) = b.render();
    write(&out.join(format!("bind_{krate}.rs")), &rust);
    write(&hsn, &text);
    write(&stamp, &key);
    Ok(hsn)
}

/// Classes and modules that every program has.
fn core_names() -> HashSet<String> {
    [PRELUDE, REGEXP].into_iter().chain(LIBS.iter().map(|l| l.1)).flat_map(str::lines).filter_map(|l| {
        let l = l.strip_prefix("extern ").unwrap_or(l);
        let l = ["class ", "module ", "struct ", "enum "].iter().find_map(|k| l.strip_prefix(k))?;
        Some(l.split(|c: char| !c.is_alphanumeric() && c != '_').next()?.to_string())
    }).collect()
}

/// The Rust behind the bindings, without the functions this program does not call.
pub fn used(pr: &Project, texts: &[&str]) -> Vec<(String, String)> {
    let dir = pr.std.with_file_name("bind");
    let mut out = vec![];
    for d in pr.deps.keys() {
        let name = format!("bind_{}", lib(d));
        let calls: HashSet<&str> = texts.iter().flat_map(|t| t.split(&format!("{name}::")).skip(1).collect::<Vec<_>>()).map(|s| s.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '#').next().unwrap()).collect();
        if calls.is_empty() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(dir.join(format!("{name}.rs"))) else { continue };
        let mut parts = text.split("#[track_caller]\npub fn ");
        let mut s = parts.next().unwrap_or("").to_string();
        for p in parts {
            if calls.contains(p.split(['(', '<']).next().unwrap()) {
                s.push_str("#[track_caller]\npub fn ");
                s.push_str(p);
            }
        }
        out.push((name, s));
    }
    out
}

/// `hsn bind regex`
pub fn show(name: &str) {
    let here = std::env::current_dir().unwrap();
    let Some(root) = find_root(&here) else { fail("no Hesson.toml found") };
    let Some(key) = project(&root).deps.keys().find(|k| lib(k) == lib(name)).cloned() else {
        fail(format!("add `{name}` to [dependencies] in Hesson.toml first"))
    };
    let f = file(&root, &key).unwrap_or_else(|e| fail(e));
    print!("{}", std::fs::read_to_string(f).unwrap_or_default());
}
