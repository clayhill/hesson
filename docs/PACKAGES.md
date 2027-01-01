# Packages

A package is a directory with Hesson code and a `Hesson.toml`. Other projects can use it from
git, or from a directory on the same computer.

```bash
hsn add --git https://example.com/colors.git
```

This adds a line to `Hesson.toml`:

```toml
[packages]
colors = { git = "https://example.com/colors.git", version = "1.2.0" }
```

`require "colors"` then loads `src/colors.hsn` of the package, and `require "colors/names"`
loads `src/names.hsn`.

Crates from crates.io are in `[dependencies]`; see [Using Rust crates](BINDINGS.md).
`hsn add regex` adds one.

## Which version

| In `Hesson.toml` | What you get |
| --- | --- |
| `version = "1.2"` | the newest release from 1.2.0 up to 2.0.0 |
| `version = "0.3"` | the newest 0.3 |
| `version = "=1.2.0"` | exactly that one |
| `version = ">=1.2, <1.5"` | the newest in between |
| nothing | the newest release, or the default branch if there are none |
| `branch = "main"` | the last commit of a branch |
| `tag = "beta"` | the commit of a tag |
| `rev = "3f2a91c"` | that commit |
| `path = "../colors"` instead of `git` | the files as they are now |

A release is a tag with a version, such as `v1.2.0` or `1.2.0`. The rules for versions are
those of Cargo.

Classes are global, so a program has one version of each package. `hsn` looks for versions
that suit all packages at the same time. If there are none, it says who wants what:

```text
error: no version of `colors` suits everyone. With 2.0.0:
  this project wants ^2
  tables 0.1.0 wants ^1
```

If two packages get `colors` from different places, the line in your own `Hesson.toml`
decides. You can use this to try out a change in a package: point to your copy with `path`.

## Hesson.lock

The first build writes the exact commits to `Hesson.lock`, and the exact versions and
checksums of all crates. Keep this file in version control. Everyone who builds the project
gets the same code, also if somebody moves a tag, and a new release changes nothing until you
ask for it:

```bash
hsn update
```

`hsn update colors` does this for one package or crate. `hsn packages` lists what you use now.

In CI, `hsn test --locked` stops with an error if `Hesson.lock` does not fit `Hesson.toml`.

Repositories are kept in the cache of `hsn`, and the packages themselves in
`.hesson/packages`. Git is only needed for something that is not there yet.

## Making a package

```bash
hsn new --lib colors
```

- `src/colors.hsn` is the file that `require "colors"` loads. It can load others with
  `require "./names"`.
- Put everything in a module. Two packages that both have a class `Parser` would otherwise
  end up with one class that has the methods of both.
- A package can have `[packages]` and `[dependencies]` of its own, and it can only `require`
  what is in there. Crates that several packages use are combined, with all features they ask
  for.
- A package from git cannot have a `path` to another one, because that directory is only on
  your computer.
- `hesson = "0.1"` in `[package]` says which versions of Hesson it works with. `hsn` skips
  releases that do not fit.

To release a version, change it in `Hesson.toml`, commit, and make a tag:

```bash
git tag v1.0.0
git push origin v1.0.0
```

Packages run with the rights of your program, and so do crates, which can also run code while
they are built. Look at what you add.

There is no website to find packages yet.
