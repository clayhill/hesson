# A real program in Hesson and Crystal

Step 1 of the [roadmap](ROADMAP.md): write a tool of more than 1,000 lines that uses
several crates, write it again in Crystal, and compare. Measured in December 2026 on an
Apple M6, with Rust 1.100 and Crystal 1.22.3.

The tool finds broken links on a website. It crawls the pages, follows redirects, obeys
`robots.txt`, reads the sitemap, checks `#anchors`, and remembers earlier runs in SQLite so
it can report what is new. It writes text, JSON, CSV or HTML.

- [`apps/linkcheck`](../apps/linkcheck): Hesson, with handwritten bindings for `ureq`,
  `url`, `regex`, `serde_json` and `rusqlite`
- [`apps/linkcheck-crystal`](../apps/linkcheck-crystal): Crystal, with its standard library
  and a handwritten SQLite binding
- [`apps/testsite`](../apps/testsite): a small website with one of every problem

This page describes the first version of the tool, from before bindings were generated
(commit `62c7931`). The tool now uses generated bindings; see the
[note at the end](#afterwards).

On the test site both give the same report in all four formats, apart from the wording of
one message that comes from a library.

## Results

| | Hesson | Crystal |
| --- | --- | --- |
| Lines, without comments and blank lines | 1,007 | 1,067 |
| of which bindings | 60 | 69 |
| Type check after a small edit | 0.02 s | 0.45 s |
| Build after a small edit | 0.4 s | 1.0 s |
| Optimised build after a small edit | 12.0 s | 5.7 s |
| First build, with all crates | 18 s | not measured |
| 501 pages, 25,001 links: total time | 0.32 s | 0.10 s |
| the same: processor time of the program | 0.20 s | 0.07 s |
| the same: memory | 27 MB | 54 MB |
| Size of the optimised program | 7.7 MB | 1.4 MB |

How to read these numbers:

- The timing site runs on the same computer and answers at once. On a real website both
  programs mostly wait for the network. Neither checks links in parallel; Crystal has
  fibers for that, and Hesson had nothing at the time.
- The programs were run two or three times each, so treat small differences as noise.
- The Hesson program contains SQLite, and Crystal's uses the one that comes with macOS.
  That explains part of the difference in size.
- The Hesson version has its own option parser (55 lines), because there is none in the
  standard library. Crystal has one, and JSON, CSV, HTTP, regular expressions and URLs too.
- The same author (Claude) wrote both, Hesson first. The second version of a program is always easier,
  so I did not compare how long the writing took.

## What was good

- All five bindings worked the first time they compiled in a small test. They take 60
  lines together.
- Hardly any types had to be written. Crystal wants them for most instance variables and
  every empty list or hash.
- One-line methods (`def ok? = ...`) account for much of the difference in length.
- `HtmlBuilder`, the settings with generated setters, and `include ToJson` show that
  macros and `method_missing` hold up in a real program. In Crystal the same builder ran
  into a parser error without a file name or line number.

## What the program uncovered

Fixed, each with a test unless noted:

1. `next` and `break` inside a `begin` with `retry` acted on the wrong loop. The program
   compiled and gave a wrong answer.
2. `x ||= value` in a loop forgot the value from the previous round. Also a wrong answer
   without an error.
3. With several versions of a method, a value that could be nil or have several types went
   to the version without a type, even when there was a version for that very type. Usually
   an error, sometimes a wrong answer.
4. A method that ended in `retry if ...` could suddenly return nil.
5. `return error if error` did not count as a nil check when `error` is an attribute of
   the object itself.
6. Hash literals did not work in macro code, and `method_missing` could not see the names
   of named arguments.
7. A stored block that ignores its argument was rejected. This still happens when every
   block given to that method ignores it.
8. An empty list with no known type gave an error about a method that had nothing to do
   with it. The error now points at the list.
9. `File.delete` was missing (no test of its own; the specs of the link checker use it).
10. Every character of a text took its own piece of memory. Letters, digits and other
    ASCII characters no longer do, which cut the processor time from 0.33 to 0.20 s.

Not fixed:

- There is no character type, so comparing characters compares texts. That is probably
  much of the remaining difference in speed, but I did not measure it in detail.
- A binding is one line of Rust in a string. The SQLite query is about 500 characters
  long. A binding should be able to span lines, or call a function in a Rust file.
- Many Rust types must be wrapped in `Rc` or `RefCell` by hand, and a value passed to a
  template may be gone at the end of its Rust statement. You need to know Rust well to get
  this right, and the error shows generated Rust.
- `keys([])` works in Ruby, and in Hesson it needs `[] of String`.
- Optimised builds take twice as long as Crystal's.

## Error messages

I made the same six mistakes in both programs.

| Mistake | Hesson | Crystal |
| --- | --- | --- |
| Misspelled method | right place, suggests the name | the same |
| Possible nil ignored | right place, lists three ways to fix it | right place, no advice |
| Argument missing | right place, shows the definition | the same |
| Misspelled variable | right place, suggests the name | right place, no suggestion |
| Text where a number belongs | shows where it is compared, inside the method | the same |
| Number added to a list of texts | shows where the list is used, in another file | right place |

The last one is the price of inference: Hesson decides that the list holds both and only
complains when something needs text. Nothing in the message names the line with the mistake.

## What changed in the roadmap

- **Threads and async stay next.** A link checker is the kind of program that should do
  many things at once, and this one can't.
- **Automatic bindings come after that, with two additions**: bindings of several lines,
  and automatic wrapping of types that cannot be copied. Five crates took 60 lines, so
  typing was not the problem. Knowing which Rust to write was.
- **JSON, regular expressions, HTTP and command-line options moved forward**, to right
  after the bindings. Almost every tool needs them, and Crystal has them.
- **Error messages moved ahead of the edit-and-run loop.** At this size a rebuild takes
  0.4 s, so speed is not a problem yet. The error about the list was.

Writing real programs should go on. This one found three bugs that could give wrong
answers without an error, after 23 test programs had passed.

Still open from step 1: letting a few Ruby developers try Hesson without help.

## Afterwards

Step 3 of the roadmap gave Hesson generated bindings, and the link checker moved to them.
Its `extern def`s are gone. On a site of 301 pages the report is the same as before, and so
are the time (0.14 s) and memory (19 MB). The first check of the project takes about 10
seconds longer, to read the five crates.

Since step 4 of the roadmap, JSON, regular expressions, HTTP and options come with Hesson, and
the link checker uses those. Only `url` and `rusqlite` are still crates in its `Hesson.toml`,
and its own option parser is gone.
