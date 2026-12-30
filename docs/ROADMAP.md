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

- `**options`, `define_method` and regular expression literals; see
  [Ruby DSL techniques](#ruby-dsl-techniques)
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
3. **Automatic crate bindings.** Add a crate to `Hesson.toml` and call it, without
   writing `extern def` by hand. This is the clearest advantage Hesson could have.
   - Read a crate's public API and generate the classes and methods, with their docs.
     Rustdoc's JSON output is the likely source; check first whether it needs a nightly
     Rust toolchain.
   - Map the common types: `String`/`&str`, numbers, `Option` to `T?`, `Result` to an
     exception, `Vec`, `HashMap`, structs, enums and closures.
   - Borrowed results, lifetimes, generics and traits have no direct match in Hesson.
     Decide what is copied, what is wrapped and what is skipped, and say so clearly when
     something is skipped.
   - Handwritten `extern def` stays, to fix or extend what is generated. Let a binding
     span several lines, or call a function in a Rust file.
   - Wrap types that cannot be copied automatically. Today that takes `Rc` and `RefCell`
     by hand.
   - Done when a few popular crates of different kinds, such as `regex`, `serde_json`,
     `rusqlite` and `ureq`, work without a handwritten binding. Async crates wait for
     step 11.
4. **The library every tool needs**: JSON, regular expressions, an HTTP client and
   command-line options, with Ruby's names where they fit. Mostly thin layers over good
   crates, so it builds on step 3.
5. **The core of Ruby's DSLs**: blocks with their own `self`, calls in a class body and
   `**options`. They are the first three items under
   [Ruby DSL techniques](#ruby-dsl-techniques), and most of what makes Ruby feel like Ruby.

## Phase 2: pleasant every day

6. **Errors that explain themselves.** With inference, a mistake can show up far from its
   cause. Show where each type came from, and suggest the fix. A number added to a
   list of texts, for example, is reported where the list is used, not where it was added.
7. **A fast edit-and-run loop.** A build after a small edit takes 0.4 s at 1,000 lines.
   Measure it at 10,000 and 50,000 lines too. Then add incremental checking and generate
   Rust in pieces, so that a small change does not rebuild everything. Every run checks
   the whole program today, and the language server needs this first.
8. **Language server and local playground.** Both need the type of every expression, so
   build that part once.
   - `hesson-lsp`: live errors, hover types, go to definition.
   - `hsn play`: a local server that opens a page in the browser, like `crystal play`.
     Edit code, run it, and see the value and the inferred type of each line, and the
     generated Rust. It accepts connections from the same machine only, because it runs
     any code it is given.
9. **The rest of the standard library**: processes, directories, dates, CSV and logging,
   with Ruby's names where they fit.
10. **Easy installation and shipping.** Install `hsn` without cloning the repository, and
    set up the Rust toolchain if it is missing. Build for other platforms with one option,
    make static Linux programs, and support Windows, which CI does not test today.
11. **Threads or async**, as decided in step 2.

## Phase 3: something others can depend on

12. **A way in from Ruby.** Build a Hesson file as a Ruby gem extension, so a team can
    replace one slow part of an existing app. Add a guide for Ruby developers.
13. **Learning material**: API docs generated from source (`hsn doc`), a tutorial, an
    interactive console (`hsn repl`) and a public playground. The playground can start
    with only the type checker, running in the browser; running strangers' code needs a
    sandboxed server.
14. **Packages.** Share Hesson code: dependencies from git or a path, a lock file,
    versions, and later a place to find packages.
15. **Memory without surprises.** Reference cycles leak today. Add weak references, then
    a way to find or collect cycles.
16. **A real formatter**: `hsn fmt` corrects only indentation today.
17. **Debugging and profiling**: stack traces with `.hsn` lines, a debugger that steps
    through Hesson code, and profiles that show Hesson method names.
18. **Published benchmarks** against Ruby, Crystal and Go: speed, memory, program size and
    compile time, including the ones Hesson loses.
19. **Stability.** A written language reference, versioned releases with a changelog, and
    a promise about what will not break.

## Ruby DSL techniques

What Ruby DSLs commonly use and Hesson cannot do yet, most important first. Items 1 to 3
are step 5 above. The rest have no step of their own: add them when a real program needs
them.

1. **Blocks with their own `self`**: `instance_eval` and `instance_exec`, so
   `configure { port 80 }` works without a block parameter. The compiler must know the
   type of `self` in the block; stored blocks are the harder case.
2. **Calls in a class body**: `rule "x"` or `before { ... }` where `rule` and `before`
   are class methods, run at program start in source order. Only definitions and macro
   calls are allowed there today.
3. **`**options`** in parameters, for HTML attributes or `where(a: 1, b: 2)`.
4. **Generated methods**: `define_method`, also in a loop over names in a class body,
   with names known at compile time. Macros cover this today.
5. **Dispatch by name**: `send` and `public_send`, for names from a known set of methods.
6. **Module hooks**: `self.included(base)` with `base.extend(ClassMethods)`, and
   `self.inherited(subclass)`. Only the `macro included` and `macro inherited` forms work.
7. **Wrapping and scoped extensions**: `prepend`, and refinements (`refine`, `using`).
8. **Regular expression literals** and `=~`.
9. **Operators a class can define**: unary `+`, `~`, `!` and `=~`; and `===` used by
   `when` on a value of another type.
10. **Procs**: `f >> g`, `f << g`, `curry` and `arity`.
11. **Classes and methods made on the spot**: `Class.new(Parent) { ... }`, `class_eval`
    and methods on one object (`def obj.name`).
12. **Reflection**: `instance_variable_get` and `instance_variable_set`, with names known
    at compile time, and `const_missing`.

Gaps in macros:

- `method_missing` cannot reach the block of the call (`call.block`); `yield` does work.
- A definition cannot be a macro argument: `memoize def slow`.
- `@type.subclasses` and similar do not exist.
- `macro finished` is accepted but never runs.

A trap to remove: `class Integer` silently makes a new class, because the type is called
`Int`. It should be an alias or an error.

Probably never: `eval` of a string, and `send` with any name made at run time. Neither
can be checked before the program runs.
