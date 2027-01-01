//! Packages: Hesson code from another directory or from git.
//!
//! A program has one version of each package, because classes are global. `solve` looks for the
//! newest versions that suit everyone. What it finds goes into `Hesson.lock`, and as long as
//! that fits what the projects ask for, git is not needed any more.
use crate::project::{cache, find_root, settings};
use crate::{fail, LIBS};
use hesson_syntax::canonical;
use semver::{Version, VersionReq};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use toml::{Table, Value};

/// `--locked`: a program must not change Hesson.lock
pub static LOCKED: AtomicBool = AtomicBool::new(false);
pub const LOCK: &str = "Hesson.lock";
const NOTE: &str = "# Written by hsn: the exact versions that this project uses. Keep it in version control.\n";

#[derive(Clone, Debug, PartialEq)]
enum Place {
    Path(PathBuf),
    Git(String),
}

/// What somebody asks for in `[packages]`.
#[derive(Clone, Debug)]
struct Want {
    name: String,
    place: Place,
    version: Option<VersionReq>,
    /// `branch`, `tag` or `rev`, and its name
    pick: Option<(String, String)>,
    /// Who asks, and whether that is the project itself, whose word is final
    by: String,
    main: bool,
}

#[derive(Clone)]
pub struct Package {
    pub name: String,
    pub dir: PathBuf,
    pub version: Version,
    place: Place,
    pick: Option<(String, String)>,
    rev: Option<String>,
    manifest: Table,
    main: bool,
    /// Who wants which version
    reasons: Vec<String>,
}

/// A package in Hesson.lock
#[derive(Clone)]
struct Locked {
    git: String,
    pick: Option<(String, String)>,
    rev: String,
    version: Version,
}

fn show(place: &Place) -> String {
    match place {
        Place::Path(p) => p.display().to_string(),
        Place::Git(u) => u.clone(),
    }
}

/// Names become directories, so they have nothing special in them.
pub fn good_name(n: &str) -> bool {
    n.starts_with(|c: char| c.is_ascii_lowercase()) && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn same_git(a: &str, b: &str) -> bool {
    let plain = |u: &str| u.trim_end_matches('/').trim_end_matches(".git").to_string();
    plain(a) == plain(b)
}

fn same(a: &Place, b: &Place) -> bool {
    match (a, b) {
        (Place::Git(a), Place::Git(b)) => same_git(a, b),
        _ => a == b,
    }
}

/// The packages that a Hesson.toml asks for. `dir` is where its paths start.
fn wants(t: &Table, dir: &Path, by: &str, main: bool, remote: bool) -> Result<Vec<Want>, String> {
    let Some(all) = t.get("packages") else { return Ok(vec![]) };
    let all = all.as_table().ok_or("`packages` must be a table")?;
    let mut out = vec![];
    for (name, v) in all {
        if !good_name(name) {
            return Err(format!("`{name}` cannot be the name of a package; use small letters, digits, `-` and `_`"));
        }
        if LIBS.iter().any(|l| l.0 == name) {
            return Err(format!("`{name}` cannot be the name of a package, because that library comes with Hesson"));
        }
        if t.get("dependencies").and_then(|d| d.get(name)).is_some() {
            return Err(format!("`{name}` is in [packages] and in [dependencies]; a Hesson package belongs in the first, a crate in the second"));
        }
        let Some(v) = v.as_table() else {
            return Err(format!("say where the package `{name}` is, such as {name} = {{ git = \"https://...\", version = \"1.0\" }} or {name} = {{ path = \"../{name}\" }}"));
        };
        let text = |k: &str| match v.get(k) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(format!("`{k}` of the package `{name}` must be a text")),
        };
        if let Some(k) = v.keys().find(|k| !["git", "path", "version", "branch", "tag", "rev"].contains(&k.as_str())) {
            return Err(format!("the package `{name}` has an unknown setting `{k}`"));
        }
        let version = text("version")?.map(|s| VersionReq::parse(&s).map_err(|e| format!("the version {s:?} of the package `{name}` is not valid: {e}"))).transpose()?;
        let mut picks = vec![];
        for k in ["branch", "tag", "rev"] {
            picks.extend(text(k)?.map(|s| (k.to_string(), s)));
        }
        if let Some((k, s)) = picks.iter().find(|(_, s)| s.is_empty() || s.starts_with('-') || s.contains([':', '^', '~', ' '])) {
            return Err(format!("the {k} {s:?} of the package `{name}` is not valid"));
        }
        let place = match (text("git")?, text("path")?) {
            (Some(u), None) if u.is_empty() || u.starts_with('-') => return Err(format!("the address of the package `{name}` is not valid")),
            // A repository on this computer
            (Some(u), None) if u.starts_with('.') => Place::Git(plain(&dir.join(u)).display().to_string()),
            (Some(u), None) => Place::Git(u),
            (None, Some(_)) if remote => return Err(format!("its package `{name}` has a path, which only works on the computer of its author; it needs a git address")),
            (None, Some(p)) => Place::Path(plain(&dir.join(p))),
            _ => return Err(format!("the package `{name}` needs either `git` or `path`")),
        };
        if picks.len() > 1 || !picks.is_empty() && matches!(place, Place::Path(_)) {
            return Err(format!("the package `{name}` can have one of `branch`, `tag` and `rev`, and only with `git`"));
        }
        out.push(Want { name: name.clone(), place, version, pick: picks.pop(), by: by.into(), main });
    }
    Ok(out)
}

/// Without `..`, and the same whether the directory exists or not
fn plain(p: &Path) -> PathBuf {
    if let Ok(p) = canonical(p) {
        return p;
    }
    let mut out = PathBuf::new();
    for c in std::path::absolute(p).unwrap_or(p.into()).components() {
        match c {
            std::path::Component::ParentDir => {
                out = canonical(&out).unwrap_or(out);
                out.pop();
            }
            c => out.push(c),
        }
    }
    match (out.parent().and_then(|d| canonical(d).ok()), out.file_name()) {
        (Some(d), Some(n)) => d.join(n),
        _ => out,
    }
}

/// The version in a Hesson.toml, and whether this `hsn` can use the package.
fn version(name: &str, t: &Table) -> Result<Version, String> {
    let p = t.get("package").and_then(|p| p.as_table()).ok_or(format!("the package `{name}` has no [package] in its Hesson.toml"))?;
    let own = p.get("name").and_then(|n| n.as_str()).unwrap_or("");
    if own != name {
        return Err(format!("the package is called `{own}` and not `{name}`; use that name in [packages]"));
    }
    suits(name, t)?;
    let v = p.get("version").and_then(|v| v.as_str()).unwrap_or("0.0.0");
    Version::parse(v).map_err(|e| format!("the version {v:?} of `{name}` is not valid: {e}; it needs three numbers, such as 1.0.0"))
}

/// `hesson = "0.2"` in `[package]`: the versions of Hesson that it works with.
fn suits(name: &str, t: &Table) -> Result<(), String> {
    let Some(req) = t.get("package").and_then(|p| p.get("hesson")).and_then(|v| v.as_str()) else { return Ok(()) };
    let me = Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
    match VersionReq::parse(req) {
        Ok(r) if r.matches(&me) => Ok(()),
        Ok(_) => Err(format!("`{name}` needs Hesson {req}, and this is {me}")),
        Err(e) => Err(format!("`hesson = {req:?}` of `{name}` is not valid: {e}")),
    }
}

// ---- git ----

fn git(dir: Option<&Path>, args: &[&str], more: &[(&str, &Path)]) -> Result<String, String> {
    let mut c = Command::new("git");
    if let Some(d) = dir {
        c.arg("--git-dir").arg(d);
    }
    c.args(["-c", "core.autocrlf=false", "-c", "core.symlinks=false", "-c", "core.hooksPath=/dev/null", "-c", "advice.detachedHead=false"]);
    c.args(args).envs(more.iter().copied()).stdin(Stdio::null());
    for v in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        if !more.iter().any(|m| m.0 == v) {
            c.env_remove(v);
        }
    }
    if !std::io::stdin().is_terminal() {
        c.env("GIT_TERMINAL_PROMPT", "0");
    }
    let r = c.output().map_err(|_| "cannot run `git`, which is needed for packages".to_string())?;
    if !r.status.success() {
        return Err(String::from_utf8_lossy(&r.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&r.stdout).trim_end().to_string())
}

/// The copies of repositories on this computer, which all projects share.
struct Repos;

/// What this run of `hsn` has fetched already
static FETCHED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

impl Repos {
    fn dir(&self, url: &str) -> Result<PathBuf, String> {
        let mut h = DefaultHasher::new();
        url.hash(&mut h);
        let d = cache().join("git").join(format!("{:016x}", h.finish()));
        if !d.join("HEAD").is_file() {
            git(None, &["init", "--quiet", "--bare", &d.display().to_string()], &[])?;
        }
        Ok(d)
    }
    /// Gets what is new, at most once in each run of `hsn`.
    fn fetch(&mut self, url: &str) -> Result<PathBuf, String> {
        let d = self.dir(url)?;
        if FETCHED.lock().unwrap().get_or_insert_with(HashSet::new).insert(url.into()) {
            eprintln!("Fetching {url}");
            let lock = std::fs::File::create(d.join("hsn.lock")).and_then(|f| f.lock().map(|_| f));
            git(Some(&d), &["fetch", "--quiet", "--force", "--prune", "--no-tags", "--", url, "+HEAD:refs/hesson/head", "+refs/heads/*:refs/heads/*", "+refs/tags/*:refs/tags/*"], &[])
                .map_err(|e| format!("cannot fetch {url}\n{e}"))?;
            drop(lock);
        }
        Ok(d)
    }
    /// The repository with this commit in it
    fn with(&mut self, url: &str, rev: &str) -> Result<PathBuf, String> {
        let d = self.dir(url)?;
        let there = |d: &Path| git(Some(d), &["cat-file", "-e", &format!("{rev}^{{commit}}")], &[]).is_ok();
        if !there(&d) {
            self.fetch(url)?;
            if !there(&d) {
                return Err(format!("{url} has no commit {rev}"));
            }
        }
        Ok(d)
    }
    fn commit(&self, d: &Path, name: &str) -> Option<String> {
        git(Some(d), &["rev-parse", "--verify", "--quiet", "--end-of-options", &format!("{name}^{{commit}}")], &[]).ok()
    }
    fn releases(&self, d: &Path) -> Result<Vec<(Version, String)>, String> {
        let all = git(Some(d), &["for-each-ref", "--format=%(refname)", "refs/tags"], &[])?;
        let mut v: Vec<_> = all.lines().filter_map(|t| {
            let n = t.strip_prefix("refs/tags/")?;
            Some((Version::parse(n.strip_prefix('v').unwrap_or(n)).ok()?, t.to_string()))
        }).collect();
        v.sort();
        v.reverse();
        Ok(v)
    }
}

// ---- choosing ----

struct Solver {
    root: PathBuf,
    repos: Repos,
    locked: BTreeMap<String, Locked>,
    /// Only what is in the lock file, without looking at git
    only_locked: bool,
    steps: usize,
}

impl Solver {
    fn place_of(&self, name: &str, rev: &str) -> PathBuf {
        self.root.join(".hesson/packages").join(format!("{name}-{}", &rev[..rev.len().min(12)]))
    }

    fn git_package(&mut self, w: &Want, url: &str, rev: String, known: Option<Version>) -> Result<Package, String> {
        let dir = self.place_of(&w.name, &rev);
        let text = match std::fs::read_to_string(dir.join("Hesson.toml")) {
            Ok(t) => t,
            Err(_) => {
                let d = self.repos.with(url, &rev)?;
                git(Some(&d), &["show", &format!("{rev}:Hesson.toml")], &[]).map_err(|_| format!("{url} has no Hesson.toml, so it is not a Hesson package"))?
            }
        };
        let manifest: Table = text.parse().map_err(|e| format!("Hesson.toml of `{}` has a mistake: {e}", w.name))?;
        let own = version(&w.name, &manifest)?;
        Ok(Package { name: w.name.clone(), dir, version: known.unwrap_or(own), place: w.place.clone(), pick: w.pick.clone(), rev: Some(rev), manifest, main: w.main, reasons: vec![] })
    }

    /// The `n`th choice for a package, the best one first.
    fn candidate(&mut self, w: &Want, n: usize) -> Option<Result<Package, String>> {
        let url = match &w.place {
            Place::Path(p) => {
                if n > 0 {
                    return None;
                }
                let read = || {
                    let text = std::fs::read_to_string(p.join("Hesson.toml")).map_err(|_| format!("there is no Hesson.toml in {}, where the package `{}` should be", p.display(), w.name))?;
                    let manifest: Table = text.parse().map_err(|e| format!("{}: {e}", p.join("Hesson.toml").display()))?;
                    let version = version(&w.name, &manifest)?;
                    Ok(Package { name: w.name.clone(), dir: p.clone(), version, place: w.place.clone(), pick: None, rev: None, manifest, main: w.main, reasons: vec![] })
                };
                return Some(read());
            }
            Place::Git(u) => u.clone(),
        };
        let held = self.locked.get(&w.name).filter(|l| same_git(&l.git, &url) && l.pick == w.pick && w.version.as_ref().is_none_or(|r| r.matches(&l.version))).cloned();
        if let (Some(l), 0) = (&held, n) {
            return Some(self.git_package(w, &url, l.rev.clone(), Some(l.version.clone())));
        }
        if self.only_locked {
            return (n == 0).then(|| Err(format!("{LOCK} has no `{}` that fits", w.name)));
        }
        let n = n - held.is_some() as usize;
        self.newer(w, &url, n, held.map(|l| l.version)).transpose()
    }

    fn newer(&mut self, w: &Want, url: &str, n: usize, held: Option<Version>) -> Result<Option<Package>, String> {
        let d = match &w.pick {
            // A commit never changes
            Some((k, rev)) if k == "rev" => self.repos.with(url, rev)?,
            _ => self.repos.fetch(url)?,
        };
        if let Some((kind, name)) = &w.pick {
            if n > 0 {
                return Ok(None);
            }
            let full = match kind.as_str() {
                "branch" => format!("refs/heads/{name}"),
                "tag" => format!("refs/tags/{name}"),
                _ => name.clone(),
            };
            let rev = self.repos.commit(&d, &full).ok_or(format!("{url} has no {kind} `{name}`"))?;
            return self.git_package(w, url, rev, None).map(Some);
        }
        let all = self.repos.releases(&d)?;
        let plain = all.iter().any(|(v, _)| v.pre.is_empty());
        let fits = |v: &Version| match &w.version {
            Some(r) => r.matches(v),
            None => v.pre.is_empty() || !plain,
        };
        if all.is_empty() {
            if w.version.is_some() {
                return if n > 0 { Ok(None) } else { Err(format!("{url} has no releases, which are tags such as v1.0.0; leave out `version`, or use `branch`")) };
            }
            if n > 0 {
                return Ok(None);
            }
            let rev = self.repos.commit(&d, "refs/hesson/head").ok_or(format!("{url} is empty"))?;
            return self.git_package(w, url, rev, None).map(Some);
        }
        match all.iter().filter(|(v, _)| fits(v) && Some(v) != held.as_ref()).nth(n) {
            Some((v, tag)) => {
                let rev = self.repos.commit(&d, tag).ok_or(format!("the tag {tag} of {url} is not a commit"))?;
                self.git_package(w, url, rev, Some(v.clone())).map(Some)
            }
            None if n == 0 && held.is_none() => {
                let some: Vec<String> = all.iter().take(5).map(|(v, _)| v.to_string()).collect();
                Err(format!("{} wants `{}` {}, but the newest releases are {}", w.by, w.name, asked(w), some.join(", ")))
            }
            None => Ok(None),
        }
    }

    fn solve(&mut self, mut todo: Vec<Want>, mut chosen: BTreeMap<String, Package>) -> Result<BTreeMap<String, Package>, String> {
        self.steps += 1;
        if self.steps > 5000 {
            return Err("there are too many combinations of versions to try; ask for more exact versions in [packages]".into());
        }
        if todo.is_empty() {
            return Ok(chosen);
        }
        let w = todo.remove(0);
        let reason = format!("{} wants {}", w.by, asked(&w));
        if let Some(c) = chosen.get_mut(&w.name) {
            c.reasons.push(reason);
            agree(c, &w)?;
            return self.solve(todo, chosen);
        }
        let (mut first, mut n) = (None, 0);
        while let Some(c) = self.candidate(&w, n) {
            n += 1;
            let r = c.and_then(|mut c| {
                c.reasons.push(reason.clone());
                agree(&c, &w)?;
                let by = format!("{} {}", c.name, c.version);
                let more = wants(&c.manifest, &c.dir, &by, false, c.rev.is_some()).map_err(|e| format!("{by}: {e}"))?;
                let mut chosen = chosen.clone();
                chosen.insert(w.name.clone(), c);
                self.solve([todo.clone(), more].concat(), chosen)
            });
            match r {
                Ok(all) => return Ok(all),
                // The first choice was the best one, so its problem says the most
                Err(e) => first = first.or(Some(e)),
            }
        }
        Err(first.unwrap_or_else(|| format!("no version of `{}` fits", w.name)))
    }
}

fn asked(w: &Want) -> String {
    match (&w.version, &w.pick) {
        (Some(v), _) => v.to_string(),
        (None, Some((k, n))) => format!("the {k} {n}"),
        _ => "any version".into(),
    }
}

/// Does the version that was chosen suit this one too?
fn agree(c: &Package, w: &Want) -> Result<(), String> {
    if !c.main && !same(&c.place, &w.place) {
        return Err(format!("`{}` comes from two places:\n  {}\n  {}, for {}\nPut the one you want in [packages] of this project.", c.name, show(&c.place), show(&w.place), w.by));
    }
    let other = !c.main && c.pick != w.pick && w.pick.is_some();
    if other || w.version.as_ref().is_some_and(|r| !r.matches(&c.version)) {
        return Err(format!("no version of `{}` suits everyone. With {}:\n  {}", c.name, c.version, c.reasons.join("\n  ")));
    }
    Ok(())
}

// ---- the lock file ----

fn read_lock(root: &Path) -> Table {
    let p = root.join(LOCK);
    match std::fs::read_to_string(&p) {
        Ok(t) => t.parse().unwrap_or_else(|e| fail(format!("{}: {e}\nIf it has a merge conflict, take either side and run `hsn check`.", p.display()))),
        Err(_) => Table::new(),
    }
}

fn entries(t: &Table, name: &str) -> Vec<Table> {
    t.get(name).and_then(|a| a.as_array()).into_iter().flatten().filter_map(|e| e.as_table().cloned()).collect()
}

fn locked(t: &Table) -> BTreeMap<String, Locked> {
    entries(t, "package").into_iter().filter_map(|e| {
        let text = |k: &str| e.get(k).and_then(|v| v.as_str()).map(String::from);
        let pick = ["branch", "tag", "rev"].into_iter().find_map(|k| Some((k.to_string(), text(k)?)));
        let rev = text("commit").filter(|r| r.len() >= 40 && r.chars().all(|c| c.is_ascii_hexdigit()))?;
        Some((text("name")?, Locked { git: text("git")?, pick, rev, version: text("version")?.parse().ok()? }))
    }).collect()
}

/// Replaces `package` or `crate` in the lock file, if that changes anything.
fn write_lock(root: &Path, kind: &str, list: Vec<Table>) {
    let mut t = read_lock(root);
    if entries(&t, kind) == list {
        return;
    }
    let p = root.join(LOCK);
    if LOCKED.load(Ordering::Relaxed) {
        fail(format!("{} does not fit Hesson.toml any more, and `--locked` does not let me change it", p.display()));
    }
    t.insert(kind.into(), Value::Array(list.into_iter().map(Value::Table).collect()));
    let mut out = NOTE.to_string();
    for kind in ["package", "crate"] {
        for e in entries(&t, kind) {
            out += &format!("\n[[{kind}]]\n{e}");
        }
    }
    if let Err(e) = std::fs::write(&p, out) {
        fail(format!("cannot write {}: {e}", p.display()));
    }
}

/// The crates in the lock file, as Cargo.lock has them.
pub fn locked_crates(root: &Path) -> Vec<Table> {
    entries(&read_lock(root), "crate")
}
pub fn lock_crates(root: &Path, list: Vec<Table>) {
    write_lock(root, "crate", list)
}

// ---- for the rest of hsn ----

static KNOWN: Mutex<Option<HashMap<PathBuf, Arc<Vec<Package>>>>> = Mutex::new(None);

/// The packages of a project, which are all there afterwards.
pub fn of(root: &Path) -> Arc<Vec<Package>> {
    find(root).unwrap_or_else(|e| fail(e))
}
fn find(root: &Path) -> Result<Arc<Vec<Package>>, String> {
    if let Some(p) = KNOWN.lock().unwrap().as_ref().and_then(|k| k.get(root)) {
        return Ok(p.clone());
    }
    resolve(root, &|_| false)
}

/// `renew` says which packages may become newer than they are in the lock file.
fn resolve(root: &Path, renew: &dyn Fn(&str) -> bool) -> Result<Arc<Vec<Package>>, String> {
    let t = settings(root);
    suits("this project", &t).map_err(|e| e.replace("`this project`", "this project"))?;
    let file = root.join("Hesson.toml");
    let first = wants(&t, root, "this project", true, false).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut list = vec![];
    if !first.is_empty() {
        let all = locked(&read_lock(root));
        let fresh = all.keys().any(|n| renew(n));
        let keep = all.into_iter().filter(|(n, _)| !renew(n)).collect();
        let mut s = Solver { root: root.into(), repos: Repos, locked: keep, only_locked: true, steps: 0 };
        let found = if fresh { Err(String::new()) } else { s.solve(first.clone(), BTreeMap::new()) };
        let found = found.or_else(|_| {
            (s.only_locked, s.steps) = (false, 0);
            s.solve(first, BTreeMap::new())
        })?;
        for p in found.values() {
            unpack(&mut s.repos, p)?;
        }
        list = found.into_values().collect();
    }
    let lock = list.iter().filter_map(|p| {
        let Place::Git(u) = &p.place else { return None };
        let mut e = Table::new();
        let mut put = |k: &str, v: String| e.insert(k.into(), v.into());
        put("name", p.name.clone());
        put("version", p.version.to_string());
        put("git", u.clone());
        put("commit", p.rev.clone()?);
        if let Some((k, v)) = &p.pick {
            put(k, v.clone());
        }
        Some(e)
    }).collect();
    write_lock(root, "package", lock);
    let list = Arc::new(list);
    KNOWN.lock().unwrap().get_or_insert_with(HashMap::new).insert(root.into(), list.clone());
    Ok(list)
}

/// Puts the files of a package in `.hesson/packages`.
fn unpack(repos: &mut Repos, p: &Package) -> Result<(), String> {
    let (Place::Git(url), Some(rev)) = (&p.place, &p.rev) else { return Ok(()) };
    if p.dir.is_dir() {
        return Ok(());
    }
    let d = repos.with(url, rev)?;
    let tmp = p.dir.with_extension(format!("tmp{}", std::process::id()));
    let index = tmp.with_extension("index");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    let r = git(Some(&d), &["checkout", "--quiet", "--force", rev, "--", "."], &[("GIT_WORK_TREE", &tmp), ("GIT_INDEX_FILE", &index)]);
    let _ = std::fs::remove_file(&index);
    r?;
    // Another hsn may have been faster
    if std::fs::rename(&tmp, &p.dir).is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    if p.dir.is_dir() { Ok(()) } else { Err(format!("cannot write {}", p.dir.display())) }
}

impl Package {
    /// The file that `require "name"` or `require "name/part"` loads
    fn file(&self, part: &str) -> PathBuf {
        self.dir.join("src").join(format!("{part}.hsn"))
    }
}

/// The file for `require "name"`, if that is a package of the project or package that `from` is in.
pub fn wanted(main: Option<&Path>, from: &Path, r: &str) -> Option<Result<PathBuf, String>> {
    if r.starts_with('.') {
        return None;
    }
    let (name, part) = r.split_once('/').unwrap_or((r, r));
    let owner = find_root(std::path::absolute(from).ok()?.parent()?)?;
    settings(&owner).get("packages")?.get(name)?;
    let all = match find(main.unwrap_or(&owner)) {
        Ok(all) => all,
        // Shown at the `require`, also in an editor
        Err(e) => return Some(Err(e)),
    };
    let Some(p) = all.iter().find(|p| p.name == name) else {
        return Some(Err(format!("`{name}` is a package of {}, and this project does not have that", owner.display())));
    };
    let f = p.file(part);
    if part.split('/').any(|s| s == "..") || !f.is_file() {
        return Some(Err(format!("the package `{name}` has no src/{part}.hsn")));
    }
    // Short paths make better messages
    let here = std::env::current_dir().ok().and_then(|d| canonical(&d).ok());
    Some(Ok(here.and_then(|h| f.strip_prefix(h).ok().map(PathBuf::from)).unwrap_or(f)))
}

/// Every Hesson.toml that decides what a project is made of.
pub fn manifests(root: &Path) -> Vec<PathBuf> {
    let paths = of(root).iter().filter(|p| p.rev.is_none()).map(|p| p.dir.join("Hesson.toml")).collect::<Vec<_>>();
    [vec![root.join("Hesson.toml")], paths].concat()
}

/// `serde-json` and `serde_json` are the same crate.
fn lib(name: &str) -> String {
    name.replace('-', "_")
}

/// The crates of a project and all its packages.
pub fn crates(root: &Path) -> Table {
    let mut out = Table::new();
    let own = settings(root);
    let all = of(root);
    let each = std::iter::once((root, &own, "this project".to_string())).chain(all.iter().map(|p| (p.dir.as_path(), &p.manifest, p.name.clone())));
    for (dir, t, who) in each {
        let deps = match t.get("dependencies") {
            None => continue,
            Some(Value::Table(d)) => d,
            Some(_) => fail(format!("{}: `dependencies` must be a table", dir.join("Hesson.toml").display())),
        };
        for (name, d) in deps {
            let mut d = d.clone();
            // Paths are relative to the project, not to the generated crate
            if let Some(Value::String(p)) = d.get_mut("path") {
                *p = dir.join(&*p).display().to_string();
            }
            match out.keys().find(|k| lib(k) == lib(name)).cloned() {
                None => {
                    out.insert(name.clone(), d);
                }
                Some(k) => match both(&out[&k], &d) {
                    Some(v) => {
                        out.insert(k, v);
                    }
                    None => fail(format!("the crate `{name}` is needed in two ways that do not go together:\n  {}\n  {d}, for {who}", out[&k])),
                },
            }
        }
    }
    out
}

/// One line of Cargo.toml for two that ask for the same crate.
fn both(a: &Value, b: &Value) -> Option<Value> {
    if a == b {
        return Some(a.clone());
    }
    let split = |v: &Value| {
        let mut t = match v {
            Value::String(s) => Table::from_iter([("version".to_string(), Value::String(s.clone()))]),
            Value::Table(t) => t.clone(),
            _ => return None,
        };
        let version = t.remove("version").and_then(|v| v.as_str().map(String::from));
        let features: Vec<Value> = t.remove("features").and_then(|f| f.as_array().cloned()).unwrap_or_default();
        let default = t.remove("default-features").is_none_or(|d| d != Value::Boolean(false));
        Some((t, version, features, default))
    };
    let ((mut t, v1, f1, d1), (t2, v2, f2, d2)) = (split(a)?, split(b)?);
    if t != t2 {
        return None;
    }
    let version = match (v1, v2) {
        // Cargo looks for one that suits both
        (Some(a), Some(b)) if a != b => Some(format!("{a}, {b}")),
        (a, b) => a.or(b),
    };
    if let Some(v) = version {
        t.insert("version".into(), v.into());
    }
    let mut features = f1;
    features.extend(f2.into_iter().filter(|f| !features.contains(f)).collect::<Vec<_>>());
    if !features.is_empty() {
        t.insert("features".into(), features.into());
    }
    if !(d1 || d2) {
        t.insert("default-features".into(), false.into());
    }
    Some(Value::Table(t))
}

// ---- commands ----

fn here() -> PathBuf {
    find_root(&std::env::current_dir().unwrap()).unwrap_or_else(|| fail("no Hesson.toml found; `hsn new <name>` makes a project"))
}

fn edit(root: &Path, change: impl FnOnce(&mut toml_edit::DocumentMut)) -> String {
    let file = root.join("Hesson.toml");
    let old = std::fs::read_to_string(&file).unwrap_or_else(|e| fail(format!("cannot read {}: {e}", file.display())));
    let mut doc: toml_edit::DocumentMut = old.parse().unwrap_or_else(|e| fail(format!("{}: {e}", file.display())));
    change(&mut doc);
    save(&file, &doc.to_string());
    old
}
fn save(file: &Path, text: &str) {
    if let Err(e) = std::fs::write(file, text) {
        fail(format!("cannot write {}: {e}", file.display()));
    }
}

fn put(doc: &mut toml_edit::DocumentMut, table: &str, name: &str, fields: &[(&str, toml_edit::Value)]) {
    let t = doc.entry(table).or_insert(toml_edit::table());
    t[name] = match fields {
        [("version", v)] => toml_edit::value(v.clone()),
        _ => toml_edit::value(toml_edit::InlineTable::from_iter(fields.iter().cloned())),
    };
}

pub struct Add {
    pub name: Option<String>,
    pub git: Option<String>,
    pub path: Option<String>,
    pub version: Option<String>,
    pub pick: Option<(String, String)>,
    pub features: Option<String>,
}

/// `hsn add`: a crate by its name, a package with `--git` or `--path`.
pub fn add(a: Add) {
    let root = here();
    let Some(place) = a.git.as_ref().or(a.path.as_ref()) else { return add_crate(&root, a) };
    if a.features.is_some() {
        fail("`--features` is for crates");
    }
    // Ask for it under any name, to learn its own
    let mut s = Solver { root: root.clone(), repos: Repos, locked: BTreeMap::new(), only_locked: false, steps: 0 };
    let cwd = std::env::current_dir().unwrap();
    let mut t = Table::new();
    let local = |p: &str| {
        let full = plain(&cwd.join(p));
        // Relative to Hesson.toml, if it was written that way
        if Path::new(p).is_absolute() { p.to_string() } else { relative(&plain(&root), &full) }
    };
    let (kind, place) = match &a.path {
        Some(p) => ("path", local(p)),
        None if place.starts_with('.') => ("git", local(place)),
        None => ("git", place.clone()),
    };
    t.insert(kind.into(), place.clone().into());
    for (k, v) in a.version.iter().map(|v| ("version", v)).chain(a.pick.iter().map(|(k, v)| (k.as_str(), v))) {
        t.insert(k.into(), v.clone().into());
    }
    let asking = |name: &str| wants(&Table::from_iter([("packages".to_string(), Value::Table(Table::from_iter([(name.to_string(), Value::Table(t.clone()))])))]), &root, "this project", true, false);
    let w = asking("package").unwrap_or_else(|e| fail(e.replace(" of the package `package`", "").replace("the package `package`", "it"))).remove(0);
    let name = a.name.clone().unwrap_or_else(|| s.name_of(&w).unwrap_or_else(|e| fail(e)));
    let w = asking(&name).unwrap_or_else(|e| fail(e)).remove(0);
    let p = s.candidate(&w, 0).unwrap().unwrap_or_else(|e| fail(e));
    let released = matches!(&w.place, Place::Git(u) if s.repos.dir(u).and_then(|d| s.repos.releases(&d)).is_ok_and(|r| !r.is_empty()));
    let mut fields = vec![(kind, place.into())];
    match (&a.version, &a.pick) {
        (Some(v), _) => fields.push(("version", v.into())),
        (None, Some((k, v))) => fields.push((k.as_str(), v.into())),
        (None, None) if released => fields.push(("version", p.version.to_string().into())),
        _ => {}
    }
    let old = edit(&root, |d| put(d, "packages", &name, &fields));
    if let Err(e) = resolve(&root, &|n| n == name) {
        save(&root.join("Hesson.toml"), &old);
        fail(e);
    }
    println!("Added the package {name} {}. Use it with: require \"{name}\"", p.version);
}

impl Solver {
    fn name_of(&mut self, w: &Want) -> Result<String, String> {
        let text = match &w.place {
            Place::Path(p) => std::fs::read_to_string(p.join("Hesson.toml")).map_err(|_| format!("there is no Hesson.toml in {}", p.display()))?,
            Place::Git(u) => {
                let d = self.repos.fetch(u)?;
                git(Some(&d), &["show", "refs/hesson/head:Hesson.toml"], &[]).map_err(|_| format!("{u} has no Hesson.toml, so it is not a Hesson package"))?
            }
        };
        let t: Table = text.parse().map_err(|e| format!("its Hesson.toml has a mistake: {e}"))?;
        t.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str()).map(String::from).ok_or("its Hesson.toml has no name".into())
    }
}

fn relative(from: &Path, to: &Path) -> String {
    let (a, b): (Vec<_>, Vec<_>) = (from.components().collect(), to.components().collect());
    let n = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    if n <= 1 {
        return to.display().to_string();
    }
    let up = std::iter::repeat_n("..".to_string(), a.len() - n);
    let parts: Vec<String> = up.chain(b[n..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned())).collect();
    let p = parts.join("/");
    if p.starts_with("..") { p } else { format!("./{p}") }
}

fn add_crate(root: &Path, a: Add) {
    let Some(name) = a.name else { fail("usage: hsn add <crate>, hsn add --git <address> or hsn add --path <directory>") };
    if a.pick.is_some() {
        fail("`--branch`, `--tag` and `--rev` go with `--git`");
    }
    crate::setup::rust();
    // Cargo knows the newest version
    let dir = root.join(".hesson/add");
    crate::rustc::write(&dir.join("src/main.rs"), "fn main() {}\n");
    let toml = dir.join("Cargo.toml");
    save(&toml, "[package]\nname = \"add\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n");
    let what = a.version.map_or(name.clone(), |v| format!("{name}@{v}"));
    let mut c = Command::new("cargo");
    c.args(["add", "--quiet", "--manifest-path"]).arg(&toml);
    if let Some(f) = &a.features {
        c.args(["--features", f]);
    }
    let r = c.arg("--").arg(&what).output().unwrap_or_else(|e| fail(format!("cannot run `cargo`: {e}")));
    if !r.status.success() {
        fail(String::from_utf8_lossy(&r.stderr).trim().trim_start_matches("error: "));
    }
    let made: Table = std::fs::read_to_string(&toml).unwrap_or_default().parse().unwrap_or_default();
    let Some((name, v)) = made.get("dependencies").and_then(|d| d.as_table()).and_then(|d| d.iter().next()) else { fail("cargo added nothing") };
    let version = v.as_str().or(v.get("version").and_then(|v| v.as_str())).unwrap_or("*").to_string();
    let mut fields = vec![("version", version.clone().into())];
    if let Some(f) = v.get("features").and_then(|f| f.as_array()) {
        fields.push(("features", toml_edit::Value::Array(f.iter().filter_map(|f| f.as_str()).collect())));
    }
    edit(root, |d| put(d, "dependencies", name, &fields));
    println!("Added the crate {name} {version}. Use it with: require \"{name}\"");
}

/// `hsn remove`
pub fn remove(name: &str) {
    let root = here();
    let mut found = false;
    edit(&root, |d| for t in ["packages", "dependencies"] {
        found |= d.get_mut(t).and_then(|t| t.as_table_like_mut()).is_some_and(|t| t.remove(name).is_some());
    });
    if !found {
        fail(format!("`{name}` is not in Hesson.toml"));
    }
    resolve(&root, &|_| false).unwrap_or_else(|e| fail(e));
    if crates(&root).is_empty() {
        lock_crates(&root, vec![]);
    }
    println!("Removed {name}");
}

/// `hsn update`: the newest versions that Hesson.toml allows, of everything or of one.
pub fn update(name: Option<&str>) {
    let root = here();
    let old = locked(&read_lock(&root));
    let crates = crates(&root);
    let is_crate = name.is_some_and(|n| crates.keys().any(|k| lib(k) == lib(n)) || locked_crates(&root).iter().any(|c| c.get("name").and_then(|c| c.as_str()).is_some_and(|c| lib(c) == lib(n))));
    if let Some(n) = name.filter(|n| !is_crate && !of(&root).iter().any(|p| p.name == *n)) {
        fail(format!("this project does not use `{n}`"));
    }
    let new = resolve(&root, &|n| !is_crate && name.is_none_or(|w| w == n)).unwrap_or_else(|e| fail(e));
    let mut changes = vec![];
    for p in new.iter() {
        match old.get(&p.name) {
            Some(o) if Some(&o.rev) != p.rev.as_ref() && p.rev.is_some() => changes.push(format!("{} {} -> {}", p.name, o.version, if o.version == p.version { format!("{} ({})", p.version, &p.rev.as_ref().unwrap()[..8]) } else { p.version.to_string() })),
            _ => {}
        }
    }
    if name.is_none() || is_crate {
        changes.extend(crate::project::update_crates(&root, name));
    }
    for c in &changes {
        println!("{c}");
    }
    if changes.is_empty() {
        println!("Everything is as new as Hesson.toml allows");
    }
}

/// `hsn packages`
pub fn list() {
    let root = here();
    let all = of(&root);
    for p in all.iter() {
        let from = match (&p.place, &p.pick, &p.rev) {
            (Place::Git(u), Some((k, n)), _) if k != "rev" => format!("{u}, {k} {n}"),
            (Place::Git(u), _, Some(r)) => format!("{u}, {}", &r[..12.min(r.len())]),
            (place, ..) => show(place),
        };
        println!("{} {}  {from}", p.name, p.version);
    }
    for (name, d) in crates(&root) {
        let v = locked_crates(&root).iter().filter(|c| c.get("name").and_then(|n| n.as_str()).is_some_and(|n| lib(n) == lib(d.get("package").and_then(|p| p.as_str()).unwrap_or(&name)))).filter_map(|c| c.get("version")?.as_str().map(String::from)).collect::<Vec<_>>();
        println!("{name} {}  crate", if v.is_empty() { d.get("version").or(Some(&d)).and_then(|v| v.as_str()).unwrap_or("").to_string() } else { v.join(", ") });
    }
}
