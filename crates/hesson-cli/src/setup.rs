//! Finds Rust, or installs it.
use crate::fail;
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Once;

fn runs(program: &str) -> bool {
    Command::new(program).arg("--version").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// Is there a program with this name to run?
pub fn has(program: &str) -> bool {
    let exe = format!("{program}{}", std::env::consts::EXE_SUFFIX);
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(&exe).is_file()))
}

/// Where rustup puts its programs
fn cargo_bin() -> Option<PathBuf> {
    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from).or_else(|| {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| PathBuf::from(h).join(".cargo"))
    })?;
    Some(home.join("bin"))
}

/// Rust may be installed without being in the PATH of this terminal yet.
fn find() -> bool {
    if has("cargo") {
        return true;
    }
    let Some(dir) = cargo_bin() else { return false };
    if !dir.join(format!("cargo{}", std::env::consts::EXE_SUFFIX)).is_file() {
        return false;
    }
    let old = std::env::var_os("PATH").unwrap_or_default();
    match std::env::join_paths(std::iter::once(dir).chain(std::env::split_paths(&old))) {
        Ok(p) => std::env::set_var("PATH", p),
        Err(_) => return false,
    }
    true
}

/// Makes sure that `cargo` can be run, once per run of `hsn`.
pub fn rust() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if find() {
            return;
        }
        if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
            fail("Hesson needs Rust to build programs, and it is not installed\nrun `hsn setup` in a terminal, or install it from https://rustup.rs");
        }
        install();
    });
}

/// `hsn setup`
pub fn run() {
    if find() {
        let version = Command::new("rustc").arg("--version").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        println!("Found {}", if version.is_empty() { "cargo" } else { &version });
    } else {
        install();
    }
    if let Some(help) = no_linker() {
        fail(format!("Rust is there, but it cannot finish programs without a linker\n{help}"));
    }
    println!("Hesson is ready. Try `hsn new demo` or `hsn play`.");
}

/// What to do if the system has no linker, which Rust does not bring along everywhere
pub fn no_linker() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        // `cc` is always there, but only asks to install the real one
        let ok = Command::new("xcode-select").arg("-p").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
        (!ok).then_some("install Apple's command-line tools with `xcode-select --install`")
    } else if cfg!(windows) {
        // Visual Studio is found through the registry, so only a build can tell
        None
    } else {
        (!has("cc")).then_some("install a C compiler, for example with `sudo apt install build-essential` or `sudo dnf install gcc`")
    }
}

fn install() {
    eprint!(
        "Hesson uses Rust to build programs, and it is not installed yet.\n\
         rustup, the official installer, can do that now. It downloads around 100 MB from rust-lang.org,\n\
         puts it in your home directory and adds it to your PATH.\n\n\
         Install Rust? [Y/n] "
    );
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    let read = std::io::stdin().lock().read_line(&mut answer).unwrap_or(0);
    if read == 0 || !matches!(answer.trim().to_lowercase().as_str(), "" | "y" | "yes") {
        fail("Hesson cannot build programs without Rust; you can also install it from https://rustup.rs");
    }
    let mut c;
    if cfg!(windows) {
        // Without Visual Studio, the version of Rust that brings its own linker
        let host = if has_visual_studio() { "" } else { " --default-host x86_64-pc-windows-gnu" };
        c = Command::new("powershell");
        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command"]);
        c.arg(format!(
            "$ErrorActionPreference = 'Stop'; $f = Join-Path ([IO.Path]::GetTempPath()) 'rustup-init.exe'; \
             [Net.ServicePointManager]::SecurityProtocol = 'Tls12'; $ProgressPreference = 'SilentlyContinue'; \
             Invoke-WebRequest -UseBasicParsing https://win.rustup.rs/x86_64 -OutFile $f; \
             & $f -y --profile minimal{host}; $r = $LASTEXITCODE; Remove-Item $f; exit $r"
        ));
    } else {
        if !has("curl") {
            fail("this needs `curl`; install that first, or install Rust from https://rustup.rs");
        }
        c = Command::new("sh");
        // The script goes to a variable first, so that half a download is never run
        c.args(["-c", "s=$(curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs) && printf '%s\\n' \"$s\" | sh -s -- -y --profile minimal"]);
    }
    let ok = c.status().is_ok_and(|s| s.success());
    if !ok || !find() || !runs("cargo") {
        fail("Rust could not be installed; try it from https://rustup.rs");
    }
}

fn has_visual_studio() -> bool {
    std::env::var_os("ProgramFiles(x86)").is_some_and(|p| PathBuf::from(p).join("Microsoft Visual Studio/Installer/vswhere.exe").is_file())
}
