# Versions and stability

Hesson has version numbers of three parts, such as 0.1.0. [CHANGELOG.md](../CHANGELOG.md) lists
what changed in each.

## Before 1.0

Hesson is at 0.1, and the language can still change. This is what you can count on now:

- 0.1.1 does not break a program that works with 0.1.0. It only fixes and adds things.
- 0.2.0 may break programs. The changelog then has a section "Breaking changes" that says what
  to write instead. Where that is possible, the compiler error says so too.
- Older versions stay available. `HESSON_VERSION=v0.1.0` gives the [installer](SHIPPING.md#installing-hsn)
  a version, and `hesson = "0.1"` in `Hesson.toml` makes other versions refuse the project.

## From 1.0

A program that compiles with 1.0 and follows the [reference](REFERENCE.md) will compile with every
1.x, and do the same. Something that has to go first gives a warning for at least one
version, and is not removed before 2.0.

These are the exceptions:

- A mistake in the compiler that let a wrong program through, or made it do something else than
  the reference says, can be corrected. The changelog mentions it.
- A security problem can require a change that breaks something.

## What the promise is about

| | |
| --- | --- |
| The language | Everything in [REFERENCE.md](REFERENCE.md) |
| The library | The classes and methods in [LIBRARY.md](LIBRARY.md) and in the output of `hsn doc` |
| The command | The commands and options in `hsn help`, and their exit codes |
| Files | `Hesson.toml` and `Hesson.lock` |

What can change in any version:

- The text of error messages, warnings and backtraces. The class of an exception is part of the promise.
- The generated Rust code, the files in `.hesson` and the cache, and names that start with `__`.
- How fast something is, how much memory it takes and how large the program gets.
- The way `hsn fmt` formats code.
- The names that `hsn` makes for a Rust crate, if the crate or Rust's documentation format changes.
  `Hesson.lock` keeps the version of the crate the same.
- The protocol between `hsn debug` and the program.

New versions add classes and methods. If your program adds a method of the same name to a class of the
library, yours is used. If it has a class with the name of a new one, you
have to rename it or put it in a module. That is why new classes are only added in versions like
1.1.0, and never in 1.0.1.

## Rust

Hesson needs Rust to build programs. A release works with the stable version of Rust of that
moment and with later ones. A newer Hesson can ask for a newer Rust.

## How this is checked

- Every sample in the reference runs in the test suite, and has to print what the page says.
- `scripts/compat.py` runs the test programs and examples of the last release with the compiler of
  today. CI does this for each change. A program that is meant to do something else now has to be in
  `tests/changed.txt`, with the reason.
- The release workflow stops if the changelog says nothing about the version.

## Before it can be 1.0

- The [roadmap](ROADMAP.md) has no more items that would change the language.
- Programs of other people than the authors have been using it for some months.
- Linux, macOS and Windows have all run the whole test suite for a release.

## Making a release

1. Run `python3 scripts/compat.py`, and describe what it finds in the changelog. Changes since the
   last release go in a section "Not released yet" at the top of it.
2. Change `version` in `Cargo.toml` and run `cargo build`, which changes `Cargo.lock`.
3. In `CHANGELOG.md`, replace "Not released yet" by the version and the date, such as
   `## 0.1.0 (2027-01-02)`.
4. Empty `tests/changed.txt`, commit and push. Wait for CI.
5. Start the release workflow by hand on GitHub. It builds `hsn` for all systems and
   installs the results with the scripts on the website, but publishes nothing.
6. Push the tag:

```bash
git tag v0.1.0 && git push origin v0.1.0
```

The same workflow then does it all again, and publishes the files with the text from the changelog.
