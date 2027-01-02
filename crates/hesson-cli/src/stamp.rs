//! Remembers what a program was built from, to start it at once when nothing has changed.
use crate::packages;
use crate::project::Project;
use hesson_syntax::{canonical, SourceMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

fn file(pr: &Project, release: bool) -> PathBuf {
    let kind = if pr.strip { "strip" } else if release { "release" } else { "debug" };
    pr.dir.join(pr.triple.as_ref().map_or(format!("{kind}.stamp"), |t| format!("{kind}-{t}.stamp")))
}

fn hash(p: &Path) -> Option<String> {
    let mut h = DefaultHasher::new();
    std::fs::read(p).ok()?.hash(&mut h);
    Some(format!("{:016x}", h.finish()))
}

/// What else decides how a program comes out: `hsn` itself, and the folder that the file names
/// in messages are relative to.
fn context() -> Option<String> {
    let exe = std::fs::metadata(std::env::current_exe().ok()?).ok()?;
    Some(format!("{} {:?} {}", exe.len(), exe.modified().ok()?, std::env::current_dir().ok()?.display()))
}

/// The program, if it is still what a build would give.
pub fn fresh(pr: &Project, release: bool) -> Option<PathBuf> {
    // Only cargo knows whether a crate has changed
    if !pr.deps.is_empty() {
        return None;
    }
    let text = std::fs::read_to_string(file(pr, release)).ok()?;
    let mut lines = text.lines();
    let same = lines.next() == context().as_deref()
        && lines.all(|l| l.split_once(' ').is_some_and(|(h, p)| hash(Path::new(p)).as_deref() == Some(h)));
    let bin = pr.binary(release);
    if same && bin.is_file() {
        return Some(bin);
    }
    // A build that is interrupted must not leave this next to another program
    let _ = std::fs::remove_file(file(pr, release));
    None
}

pub fn save(pr: &Project, sm: &SourceMap, release: bool) {
    let write = || {
        let mut out = context()?;
        for f in sm.files.iter().filter(|f| !f.internal && f.expanded_from.is_none()) {
            let p = canonical(Path::new(&f.name)).ok()?;
            // What was compiled, which is not what the file holds if it was saved meanwhile
            let mut h = DefaultHasher::new();
            f.text.as_bytes().to_vec().hash(&mut h);
            out.push_str(&format!("\n{:016x} {}", h.finish(), p.display()));
        }
        let root = pr.root.as_ref();
        for p in root.map(|r| packages::manifests(r)).unwrap_or_default().into_iter().chain(root.map(|r| r.join(packages::LOCK)).filter(|p| p.is_file())) {
            out.push_str(&format!("\n{} {}", hash(&p)?, p.display()));
        }
        std::fs::write(file(pr, release), out).ok()
    };
    if write().is_none() {
        let _ = std::fs::remove_file(file(pr, release));
    }
}
