# Hesson design

Hesson aims to feel like Ruby and compile to safe Rust. This file records the
decisions that shape the compiler and why they were made.

## Pipeline

```
.hsn ──lexer/parser──▶ AST ──collect──▶ classes, defs, macros
                                          │
        ┌── macro interpreter ◀───────────┤ (expansion happens on demand)
        ▼                                 ▼
      new AST ──────────────▶ type inference ──▶ typed HIR ──▶ Rust source ──▶ cargo
                                                                   │
                                     line table: Rust line ──▶ .hsn line
```

| Crate | Job |
|---|---|
| `hesson-syntax` | Lexer, parser, AST, diagnostics, formatter |
| `hesson-macro` | Interpreter for `{% %}` / `{{ }}` templates |
| `hesson-typeck` | Whole-program inference; produces the typed HIR |
| `hesson-codegen` | HIR to Rust text plus the line table |
| `hesson-std` | Runtime crate, plus the prelude written in Hesson |
| `hesson-lsp` | The language server, `hsn lsp` |
| `hesson-cli` | The `hsn` binary, with `hsn play` and `hsn repl` |
| `hesson-web` | The type checker as WebAssembly, for the playground on the website |

## Decisions

### Methods are instantiated per call, not generalised
An unannotated `def add(a, b)` is a template, as in Crystal. Every distinct
combination of argument types is checked and compiled separately. This keeps
duck typing (`x.name` works on anything with a `name`) with no trait bounds to
write, and every type is concrete before Rust is generated. Classic
Hindley-Milner needs a principal type for `a + b`, which method calls on unknown
receivers do not have.

Within an instantiation, inference uses unification variables. So `[]` needs no
annotation if a later `<<` settles its element type, which Crystal does not do.

When a body needs a type that is not known yet, the checker first looks ahead at
the statements after it, which often reveal the type (`list.on_add { |x| x.go }`
followed by `list.add(1)`). Then the body is set aside and retried once more of the
program has been seen. If nothing moves any more, the newest waiting method may
pick a default among overloads. An unknown type is never assumed to be nil,
because that would compile to a wrong answer instead of an error. What remains
is reported, with a request to annotate.

Two last resorts keep small programs free of annotations. A recursive method whose
result depends only on itself goes by the rest of the expression
(`1 + (kids.map(&:depth).max || 0)` is an Int), and a literal `[]` that nothing is
ever added to stays empty. If such a guess leads to an error, the original problem
is reported instead.

Cost: a changed method can change types anywhere, so every check looks at the whole
program. [Large programs](#large-programs) has the times.

### Errors that name their cause
With inference, the place where a type goes wrong is often not where the mistake is. So
an error shows up to three more places: what a method returned, what a variable was set
to, what a call passed, or what was added to a list.

```
error: undefined method `price` for String
 --> cart.hsn:8:34
  |
8 |   def total = @items.sum { |i| i.price }
  |                                  ^^^^^ this is String | Item, so it can be String here
note: the list gets a String here
 --> cart.hsn:6:15
  |
6 |     @items << item
  |               ^^^^
note: `item` is a String in this call
  --> cart.hsn:16:10
   |
16 | cart.add("pear")
   |          ^^^^^^
```

Collecting this takes time, and a program without errors does not need it. The checker
therefore runs again after an error, this time writing down where each value came from
(`trace.rs`). It then walks back from the value that did not fit.

### Nil is a type
`T?` is `Option<T>`. Calling a method on a `T?` is a compile error. `if x`,
`unless x`, `x.nil?`, `return unless x`, `&&` and `case/when` narrow local
variables for good. They also narrow things that give the same value each time,
such as `@name`, `node.left` and `@cells[i]`, until something assigns to them. A
method called in between could still change those, so the generated code checks
again and raises, where Ruby would raise a `NoMethodError` for nil.

Where the code deals with nil anyway (`stack.pop || 0`, `if seen[key]`,
`while job = queue.shift`), methods that would raise on a missing item return nil,
as in Ruby.

A variable that receives both `nil` and a `T` becomes `T?` automatically. So does
one that is read where it might not have been assigned.

### Unions
Types with nothing in common join into a union, `Int | String`, wherever two values
meet: branches, variables, items, results. Classes with a shared superclass still join
into that class, and `Int` and `Float` into `Float`. A union is a sorted set without
nil; `Int | String | Nil` is `(Int | String)?`.

In Rust it is an enum with one variant per member. A method call is checked once per
member and becomes a `match`, so different members may even return different types.
If a union is passed where no version of a method takes all members, the call is
split the same way. `case`, `is_a?` and `respond_to?` leave the members that match,
and `else` the others.

**Widening.** `list = [1]` followed, perhaps in another method, by `list << "x"` needs
an item type that only the second line knows. Each literal owns the type variable for
its items, and variables that must stay equal are linked. On a mismatch the checker
follows the links back to the literals, gives those the wider type and starts over.
A written type is never widened. If a widened list then breaks other code, the error
names the line that added the second type.

`[1, "a"]` starts as a tuple, because `pair[0] + 1` should work. Used as a list it
acts as `Array(Int | String)`. If it is ever changed, its literal becomes a real array
in the same way, so all names for it see the change.

### Reference semantics without borrow panics
Objects, arrays and hashes are shared references, as in Ruby. Each instance
variable is its own cell, and the runtime never holds a `RefCell` borrow while
user code runs. A Hesson program therefore cannot hit `BorrowMutError`, even when
it mutates an array while iterating over it. One `RefCell` around the whole
object would not give that guarantee.

`Rc`, not `Arc<Mutex<_>>`: atomic reference counts would slow down all code, up to
twice in our tests. Threads take turns instead; see [CONCURRENCY.md](CONCURRENCY.md).

### A search for circles, only where they can exist
Reference counts free an object as soon as nothing uses it, but not objects that refer to
each other in a circle. For those, the runtime keeps a list of objects and now and then counts
the references between them. An object with more references than that is in use from
elsewhere, by a variable for example, and so is everything it leads to. The others are freed.
A reference that the search does not know about counts as use from elsewhere, so a mistake
there can keep garbage but never frees something that is in use.

The checker knows all types, and that keeps the list short ([cycles.rs](../crates/hesson-typeck/src/cycles.rs)).
An object is only in it if:

- its type can lead back to itself, through variables, lists, hashes and stored blocks, and
- one of those references can be made after the object. A new object can only refer to older
  ones, so a tree that never changes after `initialize` has no circles.

The others cost nothing extra. A listed object costs about 20 ns more, which includes its share of
the searches: the next one comes when the number of objects has doubled. A program that does
nothing but make 4.5 million tree nodes takes 0.16 s instead of 0.08 s. Each worker of `Parallel` has
a list of its own.

Objects that come from a crate are not searched. A circle through one of those stays.

Strings are immutable, as in Crystal. Use `+` or interpolation.

### Class hierarchies are closed enums
The whole program is visible, so a class with subclasses becomes a Rust `enum`
over its concrete descendants, and dynamic dispatch is a `match`. Modules used as
types work the same way. There are no vtables, and `case animal when Dog` is an
ordinary pattern match. Classes without subclasses are plain structs.

### Exceptions unwind
`raise` unwinds the stack and `rescue` is `catch_unwind`. The alternative,
returning `Result` from everything that can raise, would infect almost every
function, because indexing and division can raise. The normal path costs nothing.
Integer overflow raises instead of wrapping, in release builds too.

### Stack traces come from Rust
`raise` keeps a `std::backtrace::Backtrace`. Rust knows the file and line of every call in it,
also of calls that the optimiser inlined, as long as the program has line tables. The generated
program has two tables of its own: from Rust lines to `.hsn` lines, and from the line where a
Rust function starts to the name of the method. So nothing is counted while the program runs
normally, and looking up the lines happens only when somebody asks for them.

A block and a `begin` are both closures in Rust. A frame of `rt::catch` or `rt::attempt` between
a closure and the function around it means that it was a `begin`, and then both are one line of
the trace.

Following the stack takes time for every call on it, so with more than 2 MB of stack in use only
the line of the `raise` is kept.

### Blocks
Blocks given to `each`, `times`, `upto`, `loop` and similar become Rust loops.
Other blocks become non-escaping closures. `next`, `break` and `return` have Ruby
semantics everywhere; from inside a closure, `break` and `return` unwind to the
call, so they are slower there than in a loop.

A block that is stored (`@listeners << block`, `->(x) { ... }`) keeps one type,
which may become known only when it is called. Stored blocks whose results are
never used may each return something else.

### Blocks with their own `self`
`instance_eval` passes `self` to the block as a hidden first value, so the type of `self`
is inferred like the type of any block parameter. A stored block carries it in its
type. If nothing ever runs the block with another `self`, the hidden value disappears and
it is an ordinary proc. Inside the block, a call without a receiver goes to the new `self`
first, and then to a function. It does not fall back to the object outside, and neither does
Ruby. Local variables from outside remain visible.

### Code in a class body
`get "/books" do ... end` in a class body becomes a hidden class method, called from the main
program at that point. So it runs in source order, with the class as `self`. The method must
be defined above it. `@name` in a class method is a variable of that one class, and a
subclass has its own, as in Ruby. `@name = 1` directly in a class body is different: it is the
default for new objects.

### `**options`
The named arguments that no parameter takes become a `Hash(Symbol, T)`, where `T` can be a
union. `f(**hash)` needs a method with `**`. If one of its other parameters is still open,
that is an error, because the hash might hold a key with that name.

### Libraries that come with `hsn`
JSON, HTTP, options and regular expressions are Hesson files inside `hsn`, over small Rust
modules of the runtime. Each module is behind a Cargo feature, so a program only
compiles the crates it uses.

### Collections are eager
Collection methods are eager, as in Ruby: `map` allocates an array.

### The core library is written in Hesson
`Array#map`, `Comparable`, `attr_accessor` and so on live in `prelude.hsn`. Only
primitives are Rust, declared with the same `extern def` that users have for
calling crates:

```ruby
extern def sqrt(x : Float) : Float = "{x}.sqrt()"
```

### Crate bindings are proposed, then checked by rustc
`require "regex"` reads the crate's API from rustdoc's JSON and proposes a Rust function for
each method. `cargo check` then rejects the ones that do not compile. The generator can
therefore try several types for a generic parameter without knowing Rust's trait rules.
[BINDINGS.md](BINDINGS.md) has the details, including what keeps borrowed values safe.

### One version of each package
Classes are global and can be reopened, so two versions of a package would be mixed into
one. `hsn` therefore searches for a set of versions that suits everyone, newest first, and
goes back to an older one if the newest does not fit. What it finds is in `Hesson.lock`. A
build first tries with the lock file alone, and only asks git if that fails. All packages
share one Cargo project, so their crates are combined into one list of dependencies.
[PACKAGES.md](PACKAGES.md) has the rules.

### Hand-written lexer and parser
Ruby's grammar is context-sensitive (`foo -1` against `foo - 1`, newlines before
`.`, `{` as block or hash). Parser combinators handle that badly.

### The formatter checks itself
`hsn fmt` has one layout and no settings. It sets the indentation, the spaces inside lines
and the empty lines. Where a line ends is up to the author. Columns that are lined up in the
source, such as the `then` of several `when` lines, stay lined up.

Spaces can have a meaning: `puts -1` prints a number and `puts - 1` subtracts. The parser
therefore tells the formatter what each token is for (`Role` in `parser.rs`), so there is no
second set of rules that could disagree with it. Before anything is written, the result is
parsed too. If its syntax tree or any character other than a space is different, `hsn fmt`
reports a mistake of its own and leaves the file alone.

It leaves the text of strings, heredocs and macros as it is. 5,000 lines take less than 0.1 s.

### Errors belong to Hesson
The type checker should reject every bad program before Rust sees it. If `rustc`
does report an error, `hsn` maps it to the `.hsn` line. Outside `extern def`
templates that is a compiler bug, and it is reported as one.

## Where Hesson differs from Ruby

- `array[i]` and `hash[k]` raise when missing, unless nil is dealt with on the spot;
  `array[i]?` and `hash[k]?` return `T?`.
- No `eval`, `send` or `define_method`. Macros cover those uses.
- Strings are immutable, so `freeze` does nothing.
- `{1, "a"}` is a tuple, printed as `[1, "a"]`. `[1, "a"]` is one until it is changed.
- Comparing types that can never be equal is an error, except for members of a union
  and in `when` inside a method with untyped parameters, where it is false.
- `a.zip(b)` raises when `b` is shorter, instead of filling up with nil.
- `value.class` gives a `Class` with `name`, `superclass` and `==`, not a full object.
- Plain values (numbers, booleans, symbols) have no `object_id` or `equal?`.
- Integers are 64-bit and raise `OverflowError`.
- Any parameter can be passed by name.

## Large programs

`tests/scale/generate.py` writes a program of any size, in files of 150 lines that call
each other. On an Apple laptop, with a release build of `hsn`:

| Lines | `hsn check` | First build | Build after an edit | Run again |
|---|---|---|---|---|
| 1,000 | 0.03 s | 0.5 s | 0.35 s | 0.01 s |
| 10,000 | 0.12 s | 2.2 s | 0.9 s | 0.01 s |
| 50,000 | 0.6 s | 10.2 s | 3.2 s | 0.02 s |

The edit changes a text in one method. An edit that uses a library method with new types
takes longer, 1.2 s at 10,000 lines and 5 s at 50,000.

**Checking.** When a value turns out to have a wider type than was thought, for example an
instance variable that is also set to nil, everything that used it has to be checked
again. The checker used to start over at each of those, so the time grew with the square
of the size, and it gave up on a program of 10,000 lines. Now it notes the wider type and
goes on, to find as many as it can before it starts over. Errors in such a round do not
count, because they may come from the type that was too narrow.

Types are still worked out from nothing every time. Keeping those of unchanged methods is
possible, but a change in one method can widen a variable that any other uses, so the
bookkeeping would touch most of the checker. That is worth it when 0.1 s for 10,000 lines
is too slow.

**Rust.** Each source file becomes a Rust module, and `rustc` compiles only the modules
that changed. That works if a change leaves the others alone, so names of functions are
made from their types (`array_map_3fa2b1`) and not numbered, and the table that maps Rust
lines to source lines has a module of its own. A method of the library goes in the module
of the class it is used with. `hsn emit` still prints one file with short names.

What remains at 50,000 lines is mostly `rustc` going through the whole crate to see what
changed. Several crates would avoid that, but methods in different files can call each
other in a circle, and crates cannot.

**Nothing changed.** `hsn run` keeps a list of the files a program was built from. If they
are the same it starts the program at once. Projects that use crates still ask cargo.

## Editors and `hsn play`

While it checks a program, the checker can note the type and the definition of every
expression (`hesson-typeck/src/notes.rs`). A method that is checked for several types gets
all of them.

`hsn analyse` returns those notes as JSON, with the first error. It is a command for tools:
it reads `{"entry": path, "texts": {path: text}, "play": false}`, where `texts` has the files
that were changed but not saved. The language server and `hsn play` both start it as a
separate process for each check. A check that is out of date can then be stopped halfway, and
a crash in the checker does not take the editor's server with it. Starting a process takes
a few milliseconds.

The language server checks 0.15 s after the last key press. At 1,000 lines an error shows up
0.2 s after the change, at 10,000 lines 0.4 s and at 50,000 lines 1.6 to 1.8 s. If the text has changed
since the last check, it compares both texts to find the place that is meant.

For `hsn play` the checker adds code after each statement that reports its value. That is
done on typed code, so the types stay as they were, apart from rare programs where asking
for a value too early leads to a wrong guess. Those are compiled again with fewer values,
or with none. All programs in `tests/run` and `examples` print the same with and without it.
The first ten values of a statement are kept, and after that they are only counted.

The page can run any code, so other programs must not be able to use it:

- The server listens on 127.0.0.1 only.
- Every request needs a random key that is in the address `hsn play` prints. Other websites
  in the same browser do not know it.
- Requests for another host name are refused, because a website can point its own name at
  127.0.0.1.
- The page may not load anything from elsewhere or be shown inside another page.

This does not limit the program you run. It can do whatever you can.

The playground on the website is the same page (`play.html`) without the parts that run
something. `hesson-web` is the checker compiled to WebAssembly. It loads the library and one
file, and gives the same answer as `hsn play` gives for a program that it does not run. A test
writes `site/play.html` and `site/library.html`, and the website workflow builds the checker.

## `hsn debug`

A debugger such as `lldb` sees the Rust program: variables with other names, objects behind
counters and cells, and library code between two lines of Hesson. So `hsn debug` does not use
one. It builds the program with a check before every statement, which asks whether there is a
breakpoint on that line or somebody is stepping. If so, the program calls `inspect` on the
variables and sends the text to `hsn`, over a connection on the same computer that only opens
with a key. This works the same on every system, and shows values as `p` does.

The checker adds these statements while it infers types, because `inspect` is an ordinary
method that has to be compiled for each type. A block keeps the number of the method call that
it was written in. That is how "next" knows that the block of `map` belongs to the method, and
a method that `map` calls does not.

A loop of 30 million rounds with two statements takes 0.6 seconds this way, and 0.2 seconds in
an ordinary debug build.

## `hsn profile`

The program sends each of its threads a signal a thousand times a second. The handler follows
the frame pointers on the stack and writes down the return addresses, and how much processor
time the thread has had since the last time. A thread that waits has had none and does not
count. At the end the addresses go to a file, and `hsn` looks them up in the line tables with
the `addr2line` crate. The result of that is lines of Rust, which the tables for stack traces
turn into lines of Hesson.

Rust's own standard library and the C library may lack frame pointers, and then a caller can be
missing. To find the direct caller, the handler also writes down the link register on ARM, and
on Intel the first thing on the stack that looks like a return address.

## `hsn repl`

A new line can change the type of a variable from an earlier one: `x = []` is a list of
integers once there is an `x << 1`. So there is no way to add a piece to a program that is
already running. The console makes a new program of all lines and runs it from the start.

To make that invisible, the runtime keeps a journal (`replay.rs`). Whatever depends on the
world outside the program, or changes it, goes through `known` and `keep`: files, other
programs, HTTP, the clock, random numbers and what someone types. The first time, the answer is
written down. In the next run it comes from the journal and nothing happens. Output and `sleep`
do nothing until the program arrives at the new line. Anything new in the runtime that touches
the outside world has to do the same.

- A line that raises an exception or doesn't compile is not kept, and neither is its journal.
- A line that changes nothing, such as `fib(30)`, does not run again. `Pure` in `repl.rs`
  decides that from a list of methods that are known to be harmless.
- The journal can hold secrets, so its directory is only readable by the user, and it is
  deleted at the end.
- Crates from `Hesson.toml` know nothing of the journal, so their calls do happen again.
