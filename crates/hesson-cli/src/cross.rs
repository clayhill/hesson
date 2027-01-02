//! Building for other systems: `hsn build --target linux`.
use crate::{fail, setup};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const NAMES: &[(&str, &str)] = &[
    ("linux", "x86_64-unknown-linux-musl"),
    ("linux-arm", "aarch64-unknown-linux-musl"),
    ("windows", "x86_64-pc-windows-gnu"),
    ("mac", "aarch64-apple-darwin"),
    ("mac-intel", "x86_64-apple-darwin"),
];

fn output(program: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(program).args(args).stderr(Stdio::null()).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// The name that Rust has for a system: one of ours, or already one of Rust's.
pub fn triple(name: &str) -> String {
    if let Some(t) = NAMES.iter().find(|n| n.0 == name) {
        return t.1.into();
    }
    setup::rust();
    let known = output("rustc", &["--print", "target-list"]).unwrap_or_default();
    if known.lines().any(|t| t == name) {
        return name.into();
    }
    let names: Vec<&str> = NAMES.iter().map(|n| n.0).collect();
    fail(format!("cannot build for `{name}`; use {}, or a name from `rustc --print target-list`", names.join(", ")))
}

pub fn suffix(triple: &str) -> &'static str {
    if triple.contains("windows") { ".exe" } else { "" }
}

/// Gets the standard library for the target if it is not there yet.
fn add(triple: &str) {
    let there = output("rustc", &["--print", "target-libdir", "--target", triple]).is_some_and(|d| {
        std::fs::read_dir(d).is_ok_and(|f| f.flatten().any(|f| f.file_name().to_string_lossy().starts_with("libstd-")))
    });
    if there {
        return;
    }
    if !setup::has("rustup") {
        fail(format!("the Rust library for {triple} is not installed\nwith Rust from https://rustup.rs, `hsn` can get it by itself"));
    }
    eprintln!("Getting the Rust library for {triple}, once...");
    // It reports its progress there, and `hsn` keeps standard output for results
    let ok = Command::new("rustup").args(["target", "add", triple]).stdout(Stdio::null()).status().is_ok_and(|s| s.success());
    if !ok {
        fail(format!("rustup could not get the Rust library for {triple}"));
    }
}

/// Tells cargo how to build for `triple`. Returns whether C code can use the headers of that
/// system.
pub fn prepare(c: &mut Command, triple: &str) -> bool {
    add(triple);
    c.arg("--target").arg(triple);
    let host = output("rustc", &["-vV"]).and_then(|v| Some(v.lines().find_map(|l| l.strip_prefix("host: "))?.to_string())).unwrap_or_default();
    if host == triple {
        return true;
    }
    let lower = triple.replace('-', "_");
    let key = |k: &str| format!("CARGO_TARGET_{}_{k}", lower.to_uppercase());
    let set = |k: &str| std::env::var_os(k).is_some();
    let own_cc = set(&format!("CC_{lower}")) || set(&format!("CC_{triple}")) || set("TARGET_CC");
    // Whoever chose a linker knows better
    if set(&key("LINKER")) {
        return own_cc;
    }
    let arch = triple.split('-').next().unwrap_or("");
    if triple.ends_with("-linux-musl") {
        let gcc = format!("{arch}-linux-musl-gcc");
        if setup::has(&gcc) {
            c.env(key("LINKER"), &gcc);
            return true;
        }
        // Everything that is needed comes with Rust
        c.env(key("LINKER"), "rust-lld").env(key("RUSTFLAGS"), "-Clink-self-contained=yes -Clink-arg=--compress-debug-sections=zlib");
        if own_cc {
            return true;
        }
        // `ring` can do without the headers of the C library
        if !setup::has("clang") && arch != std::env::consts::ARCH {
            // Only clang builds for every processor. Without it, a crate with C code says what it misses
            return false;
        }
        let (cc, flags) = if setup::has("clang") {
            ("clang", "-U__musl__ -ffreestanding -nostdlibinc -DRING_CORE_NOSTDLIBINC=1")
        } else {
            ("cc", "-ffreestanding -U_FORTIFY_SOURCE -DRING_CORE_NOSTDLIBINC=1")
        };
        c.env(format!("CC_{lower}"), cc).env(format!("CFLAGS_{lower}"), flags);
        // `ar` on macOS leaves Linux files out
        if let (true, Ok(me)) = (cfg!(target_os = "macos"), std::env::current_exe()) {
            c.env(format!("AR_{lower}"), me).env("HESSON_AR", "1");
        }
        return false;
    }
    if triple.ends_with("-windows-gnu") && !cfg!(windows) {
        let gcc = format!("{arch}-w64-mingw32-gcc");
        if !setup::has(&gcc) {
            let how = if cfg!(target_os = "macos") { "brew install mingw-w64" } else { "sudo apt install mingw-w64" };
            fail(format!("building for Windows needs the MinGW linker `{gcc}`; you can get it with `{how}`"));
        }
        return true;
    }
    if triple.contains("-apple-") && !cfg!(target_os = "macos") {
        fail("programs for macOS can only be built on a Mac, because they need Apple's system libraries");
    }
    true
}

/// `hsn` as the `ar` that C compilers call: `cq library.a file.o ...` adds files, and `s` would
/// make an index, which Rust does by itself. Returns the exit status.
pub fn ar(args: &[String]) -> i32 {
    let (Some(how), Some(lib)) = (args.first(), args.get(1)) else { return 1 };
    if !how.contains(['q', 'r']) {
        return 0;
    }
    match archive(Path::new(lib), &args[2..]) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("cannot write {lib}: {e}");
            1
        }
    }
}

fn archive(lib: &Path, files: &[String]) -> std::io::Result<()> {
    let mut out = std::fs::OpenOptions::new().create(true).append(true).open(lib)?;
    let mut text = vec![];
    if out.metadata()?.len() == 0 {
        text.extend(b"!<arch>\n");
    }
    for f in files {
        let body = std::fs::read(f)?;
        let name = Path::new(f).file_name().unwrap_or_default().to_string_lossy().replace(|c: char| !c.is_ascii(), "_");
        // Longer names need a table. Only their contents matter, so the end is enough
        let name = &name[name.len().saturating_sub(15)..];
        writeln!(text, "{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`", format!("{name}/"), 0, 0, 0, 644, body.len())?;
        text.extend(&body);
        if body.len() % 2 == 1 {
            text.push(b'\n');
        }
    }
    out.write_all(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archives() {
        let dir = std::env::temp_dir().join(format!("hesson-ar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = |n: &str| dir.join(n).display().to_string();
        std::fs::write(path("odd.o"), "abc").unwrap();
        std::fs::write(path("0123456789-é-long-name.o"), "four").unwrap();
        // The way the `cc` crate calls it: files in two rounds, then the index
        assert_eq!(ar(&["cq".into(), path("x.a"), path("odd.o")]), 0);
        assert_eq!(ar(&["cq".into(), path("x.a"), path("0123456789-é-long-name.o")]), 0);
        assert_eq!(ar(&["s".into(), path("x.a")]), 0);
        assert_eq!(ar(&["cq".into(), path("x.a"), path("missing.o")]), 1);
        let got = std::fs::read(path("x.a")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got.len(), 8 + 60 + 4 + 60 + 4);
        assert!(got.starts_with(b"!<arch>\nodd.o/ "));
        assert_eq!(&got[66..68], b"`\n");
        assert_eq!(&got[68..72], b"abc\n", "files start at an even place");
        assert_eq!(&got[130..], b"`\nfour");
    }
}
