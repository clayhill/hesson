# Roadmap

Crystal already offers Ruby-like syntax, inference, unions, macros and native programs.
So the order here follows one question: what gives someone a reason to choose Hesson?
First the things only Hesson would have, then what makes it pleasant every day, then what
lets others depend on it. The results of step 1 are in this order already.

## Done

- **Type inference, first round.** 23 realistic Ruby programs, about 2,900 lines, print
  the same in Ruby and Hesson; they are in `tests/run`.
- **Union types**, such as `Int | String`, so mixed arrays, hashes with mixed values and
  `if` branches of different types work as in Ruby.

Hardening goes on during every step, whenever a new program shows a gap. Known gaps:

- `define_method`, `send` and others; see [Ruby DSL techniques](#ruby-dsl-techniques)
- Nested targets (`(a, b), c = ...`), lazy enumerators and `Hash#default=`
- No name for a union (`alias`)
- An instance variable has one type for all objects of a class, so a `Stack` used for
  both numbers and strings holds the union

## Phase 1: a reason to choose Hesson

1. **Proof on a real program.** Write a tool of 1,000 lines or more that uses several
   crates, with handwritten bindings, and the same tool in Crystal. Let a few Ruby
   developers try Hesson without help. Measure the time from saving to running too.
   *Status: the tool exists in both languages, and [PROOF.md](PROOF.md) has the
   results. The order below follows from them. Trying it with Ruby developers is still open.*
2. **A decision on threads and async.** Objects use single-threaded reference counts.
   Decide the design now, because it shapes the crate bindings and the standard library;
   building it is step 11.
   *Done: threads share objects and take turns, heavy work runs on copies, and there is no
   `async`. [CONCURRENCY.md](CONCURRENCY.md) has the reasons and the rules.*
3. **Automatic crate bindings.** Add a crate to `Hesson.toml` and call it, without
   writing `extern def` by hand. This is the clearest advantage Hesson could have.
   *Done: `require "regex"` is enough, and `hsn bind regex` shows what it offers.
   `regex`, `serde_json`, `rusqlite`, `ureq` and `url` work, and the link checker from step 1
   has no handwritten Rust left. [BINDINGS.md](BINDINGS.md) describes how it works and what it
   leaves out.* Still open:
   - It uses an unsupported switch of stable Rust (`RUSTC_BOOTSTRAP`) and a format that can
     change between Rust versions.
   - Async functions are left out.
   - Traits that the program would have to implement, fixed-size arrays and `Read`/`Write`
     parameters are left out.
   - A borrowed parameter that another object stores is left out.
4. **The library every tool needs**: JSON, regular expressions, an HTTP client and
   command-line options, with Ruby's names where they fit. Mostly thin layers over good
   crates, so it builds on step 3.
   *Done: they come with `hsn`, and the link checker uses all four. [LIBRARY.md](LIBRARY.md)
   shows how they work.* Still open:
   - A build with one of them compiles its crates again for every new project.
   - `JSON::Serializable` does not know dates, unions or other names for a key.
   - HTTP has no cookies, file uploads or proxies.
5. **The core of Ruby's DSLs**: blocks with their own `self`, calls in a class body and
   `**options`. They are the first three items under
   [Ruby DSL techniques](#ruby-dsl-techniques), and most of what makes Ruby feel like Ruby.
   *Done: [web.hsn](../examples/web.hsn) is a small Sinatra made with them, and
   [DESIGN.md](DESIGN.md#blocks-with-their-own-self) explains the types.* Still open:
   - The type of `self` in a block cannot be written down; it is always inferred.
   - A block is either run with another `self` everywhere or nowhere.
   - `**hash` cannot fill ordinary parameters, because its keys are only known at run time.
   - A class body accepts calls and assignments, but no `if` or loop.

## Phase 2: pleasant every day

6. **Errors that explain themselves.** With inference, a mistake can show up far from its
   cause. Show where each type came from, and suggest the fix. A number added to a
   list of texts, for example, is reported where the list is used, not where it was added.
   *Done: an error now also shows the places the type came from, such as the call that
   passed a text or the `if` without an `else`. [DESIGN.md](DESIGN.md#errors-that-name-their-cause)
   has an example.* Still open:
   - The compiler stops at the first error.
   - The values a block is given are not traced back to the method that calls it.
7. **A fast edit-and-run loop.** A build after a small edit takes 0.4 s at 1,000 lines.
   Measure it at 10,000 and 50,000 lines too. Then add incremental checking and generate
   Rust in pieces, so that a small change does not rebuild everything. Every run checks
   the whole program today, and the language server needs this first.
   *Done, except that checking is not incremental: it became fast enough without. A check
   takes 0.1 s at 10,000 lines and 0.6 s at 50,000, and a build after an edit 0.9 s and
   3.2 s. Before, `hsn` gave up on the 10,000 lines we tried.
   [DESIGN.md](DESIGN.md#large-programs) has the rest.* Still open:
   - Keep the types of unchanged methods, if programs get so large that it matters.
   - `rustc` goes through the whole program for every build.
8. **Language server and local playground.** Both need the type of every expression, so
   build that part once.
   - `hesson-lsp`: live errors, hover types, go to definition.
   - `hsn play`: a local server that opens a page in the browser, like `crystal play`.
     Edit code, run it, and see the value and the inferred type of each line, and the
     generated Rust. It accepts connections from the same machine only, because it runs
     any code it is given.
   *Done. The language server is `hsn lsp`, and [EDITORS.md](EDITORS.md) has the settings for
   Neovim and Helix.* Still open:
   - Try it in those editors, and make an extension for VS Code.
   - Syntax colouring, completion and renaming.
   - Values of conditions and arguments in `hsn play`.
9. **The rest of the standard library**: processes, directories, dates, CSV and logging,
   with Ruby's names where they fit.
   *Done. [LIBRARY.md](LIBRARY.md) describes all of it.* Still open:
   - Time zones by name, and files that are not text.
   - A program that runs in the background while yours goes on.
10. **Easy installation and shipping.** Install `hsn` without cloning the repository, and
    set up the Rust toolchain if it is missing. Build for other platforms with one option,
    make static Linux programs, and support Windows, which CI does not test today.
    *Done: an installer for each system, `hsn setup` for Rust, and `hsn build --target`.
    [SHIPPING.md](SHIPPING.md) has the details.* Still open:
    - The installer needs a first release: push a tag such as `v0.1.0`.
    - Homebrew, winget and Linux packages.
11. **Threads**: `Thread`, `Queue`, `Mutex` and `Parallel`, as decided in step 2.
    *Done. [LIBRARY.md](LIBRARY.md#threads) shows how to use them, and
    [CONCURRENCY.md](CONCURRENCY.md) what they cost.* Still open:
    - Crates that need an async runtime, such as `tokio`.
    - Stopping a thread from outside.

## Phase 3: something others can depend on

12. **A way in from Ruby**, in this order:
    - Build a Hesson file as a Ruby gem extension, so a team can replace one slow part of
      an existing app.
    - `hsn convert app.rb` rewrites a single Ruby file as far as it can, and lists the lines
      that need a person. It does not convert gems or whole projects.
    - A guide for Ruby developers, which starts where the converter stops.

    *Done. [RUBY.md](RUBY.md) is the guide, and covers the other two.* Still open:
    - Extensions for Ruby on Windows, and building one for Linux on another system.
    - Converting a project with several files in one go.
13. **Learning material**: API docs generated from source (`hsn doc`), a tutorial, an
    interactive console (`hsn repl`) and a public playground. The playground can start
    with only the type checker, running in the browser; running strangers' code needs a
    sandboxed server.
    *Done: `hsn doc`, [the tutorial](TUTORIAL.md), `hsn repl`, and a playground with the type
    checker.* Still open:
    - Running programs in the playground.
    - Comments for the library methods that have none. `hsn doc` shows only their types.
    - A console that keeps the value of a slow calculation, which now runs again each time.
14. **Packages.** Share Hesson code: dependencies from git or a path, a lock file,
    versions, and later a place to find packages.
    *Done: [PACKAGES.md](PACKAGES.md) describes them.* Still open:
    - A place to find packages. `hsn add` needs the address.
    - Different versions of a package in one program. Classes are global, so there is one.
15. **Memory without surprises.** Reference cycles leak today. Add weak references, then
    a way to find or collect cycles.
    *Done: circles are found and freed while the program runs, as
    [DESIGN.md](DESIGN.md#a-search-for-circles-only-where-they-can-exist) describes, and there
    are `WeakRef`, `weak_property` and `GC`.* Still open:
    - A circle through an object from a crate, such as a callback that the crate keeps.
    - The search starts after a number of new objects, whatever their size. A few objects with
      very large lists can wait long for it; `GC.start` helps.
16. **A real formatter**: `hsn fmt` corrects only indentation today.
    *Done: it also sets the spaces inside lines and the empty lines, as
    [DESIGN.md](DESIGN.md#the-formatter-checks-itself) describes, and editors can use it
    through `hsn lsp` or `hsn fmt -`.* Still open:
    - Long lines are not split, and short ones are not joined.
    - Code inside `#{}`, macro bodies and `{% %}` stays as it is.
17. **Debugging and profiling**: stack traces with `.hsn` lines, a debugger that steps
    through Hesson code, and profiles that show Hesson method names.
    *Done: [DEBUGGING.md](DEBUGGING.md) describes all three.* Still open:
    - Expressions, conditions and the variables of callers in the debugger, and stopping where
      an exception is raised.
    - Profiles of memory, and profiles on Windows.
    - Full stack traces on a Mac other than the one that built the program.
18. **Published benchmarks** against Ruby, Crystal and Go: speed, memory, program size and
    compile time, including the ones Hesson loses.
    *Done: [BENCHMARKS.md](BENCHMARKS.md).* Still open, in the order of what would help most:
    - Reading and writing JSON without a tree of values in between. It is slower than Ruby now,
      and takes two to three times the memory of the others.
    - Words that are views on the line they come from.
    - Measuring on Linux and on Intel.
19. **Stability.** A written language reference, versioned releases with a changelog, and
    a promise about what will not break.
    *Done: [REFERENCE.md](REFERENCE.md), [STABILITY.md](STABILITY.md) and the
    [changelog](../CHANGELOG.md).* Still open:
    - The first release itself, which starts with a tag.
    - What 1.0 still needs; STABILITY.md has the list.

## Phase 4: something people use

20. **Release 0.1.0.** The installer on the website only works once there is a release. CI
    has to pass on Linux, macOS and Windows first. [STABILITY.md](STABILITY.md#making-a-release)
    has the steps.
21. **Faster JSON and text.** Read JSON straight into objects and write it without a tree of
    values in between, and make words views on the line they come from. Then measure again for
    [BENCHMARKS.md](BENCHMARKS.md).
22. **An extension for VS Code**, with syntax colouring, completion and renaming. This is also
    the first test of the language server and the debugger in a real editor.
23. **All errors at once.** The compiler stops at the first one, which is slow work in a larger
    program or a converted Ruby file.
24. **An HTTP server, and async crates** such as those built on `tokio`. First decide how they
    fit with threads that take turns; [CONCURRENCY.md](CONCURRENCY.md) has the current design.
25. **More of Ruby's DSL techniques**: `define_method`, `send` with known names, module hooks
    and `prepend`. Convert a few real gems to see which ones matter most. The list is under
    [Ruby DSL techniques](#ruby-dsl-techniques).

## Ruby DSL techniques

What Ruby DSLs commonly use and Hesson cannot do yet, most important first. Step 25 takes the
first ones; add the others when a real program needs them.

1. **Generated methods**: `define_method`, also in a loop over names in a class body,
   with names known at compile time. Macros cover this today.
2. **Dispatch by name**: `send` and `public_send`, for names from a known set of methods.
3. **Module hooks**: `self.included(base)` with `base.extend(ClassMethods)`, and
   `self.inherited(subclass)`. Only the `macro included` and `macro inherited` forms work.
4. **Wrapping and scoped extensions**: `prepend`, and refinements (`refine`, `using`).
5. **Operators a class can define**: unary `+` and `!`.
6. **Procs**: `f >> g`, `f << g`, `curry` and `arity`.
7. **Classes and methods made on the spot**: `Class.new(Parent) { ... }`, `class_eval`
   and methods on one object (`def obj.name`).
8. **Reflection**: `instance_variable_get` and `instance_variable_set`, with names known
   at compile time, and `const_missing`.

Gaps in macros:

- `method_missing` cannot reach the block of the call (`call.block`); `yield` does work.
- A definition cannot be a macro argument: `memoize def slow`.
- `macro finished` is accepted but never runs.

Probably never: `eval` of a string, and `send` with any name made at run time. Neither
can be checked before the program runs.
