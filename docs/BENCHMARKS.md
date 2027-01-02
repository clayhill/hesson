# Benchmarks

Eleven small programs, each written in Hesson, Crystal, Go and Ruby. They are in
[bench](../bench), do the same work in the same way, and print the same. The numbers below are
the median of 3 to 20 runs, start-up included.

When a program calculates, Hesson is in the same range as Crystal and Go, sometimes ahead and
sometimes behind, and it is 7 to 18 times as fast as Ruby with YJIT. In the tests with trees,
sorting, words, JSON and threads it is the slowest of the three compiled languages, and with
JSON even slower than Ruby.

## Time

<!-- time -->
| Test | Hesson | Crystal | Go | Ruby with YJIT | Ruby |
| --- | ---: | ---: | ---: | ---: | ---: |
| Planets: calculating with floats in objects | 140 ms | 149 ms | 136 ms | 2,509 ms | 8,454 ms |
| Primes up to 50 million: one large list | 166 ms | 133 ms | 117 ms | 2,614 ms | 2,805 ms |
| Areas of 3,000 shapes: calling methods of subclasses | 148 ms | 73 ms | 205 ms | 1,026 ms | 5,889 ms |
| `map`, `select`, `reject` and `sum` | 268 ms | 587 ms | 253 ms | 2,096 ms | 4,508 ms |
| Trees: making and freeing many objects | 139 ms | 65 ms | 64 ms | 251 ms | 569 ms |
| Sorting a million people by age and by name | 337 ms | 265 ms | 263 ms | 783 ms | 1,049 ms |
| Counting words in 300,000 lines | 260 ms | 190 ms | 131 ms | 368 ms | 430 ms |
| Regular expressions over the same text | 46 ms | 145 ms | 1,157 ms | 1,001 ms | 1,016 ms |
| Reading and writing 300,000 users as JSON | 417 ms | 232 ms | 178 ms | 203 ms | 202 ms |
| Two threads that wait for each other 300,000 times | 630 ms | 28 ms | 43 ms | 903 ms | 910 ms |
| Printing one line | 1.9 ms | 2.7 ms | 2.1 ms | 14 ms | 15 ms |
<!-- end -->

Hesson is last in the JSON test, behind Ruby. It reads the text into a tree of values, makes
objects from that, and builds another tree for writing. Crystal and Go turn text into objects
directly, and Ruby's library is C.

Two threads that wait for each other take 15 to 25 times as long as in Go and Crystal. Hesson
uses threads of the system, so for each message one goes to sleep and another wakes up. Crystal
and Go switch between fibers and goroutines inside the program.

Counting words takes twice as long as in Go. In Hesson every word is a new string that counts
its references, and in Go it is a view on the line.

In the sorting test most of the time goes to comparing names. Every comparison asks two objects
for their name, and counts two references up and down again.

With the trees a third of the time goes to freeing them, which Hesson does when the last
reference goes. Crystal and Go do that on other processor cores while the program continues.
They finish first, but use more processor time in total:

<!-- processor -->
| Test | Hesson | Crystal | Go |
| --- | ---: | ---: | ---: |
| Trees: making and freeing many objects | 136 ms | 156 ms | 176 ms |
| `map`, `select`, `reject` and `sum` | 267 ms | 951 ms | 342 ms |
| Counting words in 300,000 lines | 258 ms | 330 ms | 143 ms |
| Sorting a million people by age and by name | 335 ms | 313 ms | 300 ms |
| Reading and writing 300,000 users as JSON | 411 ms | 261 ms | 202 ms |
<!-- end -->

Crystal is twice as fast as Hesson with the shapes. Hesson wins the regular expressions by a
wide margin, thanks to Rust's `regex` crate.

## Memory

The most that the program had in use at any moment.

<!-- memory -->
| Test | Hesson | Crystal | Go | Ruby with YJIT | Ruby |
| --- | ---: | ---: | ---: | ---: | ---: |
| Planets: calculating with floats in objects | 2.0 MB | 3.3 MB | 4.2 MB | 17 MB | 16 MB |
| Primes up to 50 million: one large list | 50 MB | 51 MB | 53 MB | 398 MB | 398 MB |
| Areas of 3,000 shapes: calling methods of subclasses | 2.2 MB | 3.4 MB | 4.3 MB | 17 MB | 16 MB |
| `map`, `select`, `reject` and `sum` | 2.1 MB | 4.4 MB | 12 MB | 134 MB | 133 MB |
| Trees: making and freeing many objects | 139 MB | 137 MB | 76 MB | 134 MB | 133 MB |
| Sorting a million people by age and by name | 150 MB | 140 MB | 70 MB | 143 MB | 142 MB |
| Counting words in 300,000 lines | 17 MB | 12 MB | 16 MB | 28 MB | 27 MB |
| Regular expressions over the same text | 72 MB | 93 MB | 121 MB | 66 MB | 65 MB |
| Reading and writing 300,000 users as JSON | 527 MB | 156 MB | 221 MB | 189 MB | 188 MB |
| Two threads that wait for each other 300,000 times | 2.1 MB | 3.3 MB | 4.3 MB | 17 MB | 16 MB |
| Printing one line | 1.9 MB | 3.2 MB | 4.2 MB | 16 MB | 16 MB |
<!-- end -->

The JSON program shows the cost of those trees again.

## Program size

As the build command leaves it, without removing anything:

<!-- size -->
| Test | Hesson | Crystal | Go |
| --- | ---: | ---: | ---: |
| Printing one line | 0.5 MB | 0.4 MB | 2.4 MB |
| Reading and writing 300,000 users as JSON | 0.7 MB | 0.6 MB | 3.8 MB |
| Regular expressions over the same text | 2.0 MB | 0.5 MB | 2.9 MB |
<!-- end -->

On Linux a Hesson program is about 1.4 MB, or 0.5 MB with `--strip`. A Ruby program is only its
text, but whoever runs it needs Ruby, which takes 72 MB.

## Build time

The median over the eleven programs, after changing a line:

<!-- build -->
|  | Hesson | Crystal | Go |
| --- | ---: | ---: | ---: |
| Debug build after a change | 121 ms | 412 ms | 74 ms |
| Optimised build after a change | 1,804 ms | 2,180 ms | the same |
<!-- end -->

Go always optimises, so it has one number, and it is by far the fastest at it. The very first
build of a Hesson program takes 2 seconds, or 4 when optimised, because it also builds the library.
These programs are tiny. For one of 1,000 lines with SQLite and HTTP, an optimised build took
12 seconds in Hesson and 6 in Crystal, as [PROOF.md](PROOF.md#results) describes.

## What to keep in mind

- All of this was measured on one computer, an Apple M6 with 24 GB of memory. Other processors
  give other proportions.
- Small programs like these say how fast a loop, a list or an object is. They do not say how fast
  your program will be.
- Hesson and Crystal raise an exception when a number gets too large, and Go continues with a
  wrong one. That check costs a little.
- The programs are written the way one normally would, and not tuned for any of the languages.
  For JSON the three compiled languages read into classes and Ruby into hashes.
- One author wrote all of them and knows Hesson best. If one of them can be better without
  becoming strange, a pull request is welcome.

Versions:

<!-- versions -->
- hsn 0.1.0
- rustc 1.100.0 (0ef1bc386 2026-11-09)
- Crystal 1.22.3 (2026-11-13)
- go version go1.27.5 darwin/arm64
- ruby 4.1.0 (2026-12-25 revision 149c31e378) +PRISM [arm64-darwin27]
<!-- end -->

## Measuring it yourself

```bash
cargo build --release
```

```bash
python3 bench/run.py
```

This takes about seven minutes, and leaves out the languages that are not installed. Close other
programs first. `python3 bench/run.py json words` measures only those two, and `--check` only compares
what the programs print. `python3 bench/report.py` puts the results in this page.
