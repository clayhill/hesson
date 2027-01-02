# Shipping a program

`hsn build --release` makes one file that runs on its own. Whoever gets it needs neither
Hesson nor Rust.

```bash
hsn build --release -o count count.hsn
```

A small program is around 550 kB on a Mac and 1.4 MB for Linux. A good part of that is the
names and line numbers for [stack traces](DEBUGGING.md#in-a-program-you-give-away). Without
them it is 400 and 530 kB:

```bash
hsn build --release --strip -o count count.hsn
```

## Other systems

`--target` builds for another system than the one you are on:

```bash
hsn build --release --target linux -o count count.hsn
```

| Name | For | Rust calls it |
| --- | --- | --- |
| `linux` | Linux on Intel and AMD | `x86_64-unknown-linux-musl` |
| `linux-arm` | Linux on ARM, such as a Raspberry Pi 4 or AWS Graviton | `aarch64-unknown-linux-musl` |
| `windows` | Windows on Intel and AMD | `x86_64-pc-windows-gnu` |
| `mac` | Macs with an M processor | `aarch64-apple-darwin` |
| `mac-intel` | Older Macs | `x86_64-apple-darwin` |

Any other name from `rustc --print target-list` is passed on to Rust. That may need a linker
that you install yourself.

The first time, `hsn` asks `rustup` for the Rust library of that system, about 30 MB.

| Building on | Linux programs | Windows programs | Mac programs |
| --- | --- | --- | --- |
| macOS | yes | with `brew install mingw-w64` | yes |
| Linux | yes | with `sudo apt install mingw-w64` | no |
| Windows | yes | yes | no |

Programs for macOS need Apple's own system libraries, which only a Mac has.

## Linux programs are static

With `--target linux` or `linux-arm` the program contains its C library too. It runs on any
distribution, old or new, and in an empty container:

```dockerfile
FROM scratch
COPY count /count
ENTRYPOINT ["/count"]
```

A plain `hsn build` on Linux uses the C library of that machine. The result does not start on
a distribution with an older one, so use `--target linux` for a program you give away.

## Crates with C code

Some Rust crates contain C. To build those for another system you need a C compiler for that
system. For Linux, `hsn` finds one that is called `x86_64-linux-musl-gcc` or
`aarch64-linux-musl-gcc`. You can also name it yourself, the way the crates expect:

```bash
CC_x86_64_unknown_linux_musl=my-gcc hsn build --target linux
```

`require "http"` works without, if `clang` is installed, as it is with Apple's command-line
tools. HTTPS then uses the `ring` library, which lacks one thing: a key exchange that will
still be safe when quantum computers can break the usual ones. `hsn` prints a note about it.

## Installing hsn

The [installer](../README.md#install) puts `hsn` in `~/.hesson/bin`. To update, run it
again. To remove Hesson, delete `~/.hesson` and `~/.cache/hesson`.

| Variable | What it does |
| --- | --- |
| `HESSON_HOME` | Install in another directory than `~/.hesson` |
| `HESSON_VERSION` | Install that version, such as `v0.1.0`, and not the latest |

On Windows, Rust uses the linker of Visual Studio. If that is not there, `hsn setup` installs
the version of Rust that brings its own.
