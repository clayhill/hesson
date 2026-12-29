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
| `hesson-cli` | The `hsn` binary |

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

Cost: a changed method can change types anywhere, so checking is not incremental.
Annotating instance variables and method signatures is the escape hatch.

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

### Reference semantics without borrow panics
Objects, arrays and hashes are shared references, as in Ruby. Each instance
variable is its own cell, and the runtime never holds a `RefCell` borrow while
user code runs. A Hesson program therefore cannot hit `BorrowMutError`, even when
it mutates an array while iterating over it. One `RefCell` around the whole
object would not give that guarantee.

`Rc`, not `Arc<Mutex<_>>`: Hesson programs are single-threaded today, and atomic
reference counts would tax all code for a feature that does not exist yet.
Reference cycles leak.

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

### Blocks
Blocks given to `each`, `times`, `upto`, `loop` and similar become Rust loops.
Other blocks become non-escaping closures. `next`, `break` and `return` have Ruby
semantics everywhere; from inside a closure, `break` and `return` unwind to the
call, so they are slower there than in a loop.

A block that is stored (`@listeners << block`, `->(x) { ... }`) keeps one type,
which may become known only when it is called. Stored blocks whose results are
never used may each return something else.

Collection methods are eager, as in Ruby: `map` allocates an array.

### The core library is written in Hesson
`Array#map`, `Comparable`, `attr_accessor` and so on live in `prelude.hsn`. Only
primitives are Rust, declared with the same `extern def` that users have for
calling crates:

```ruby
extern def sqrt(x : Float) : Float = "{x}.sqrt()"
```

### Hand-written lexer and parser
Ruby's grammar is context-sensitive (`foo -1` against `foo - 1`, newlines before
`.`, `{` as block or hash). Parser combinators handle that badly.

### Errors belong to Hesson
The type checker should reject every bad program before Rust sees it. If `rustc`
does report an error, `hsn` maps it to the `.hsn` line. Outside `extern def`
templates that is a compiler bug, and it is reported as one.

## Where Hesson differs from Ruby

- `array[i]` and `hash[k]` raise when missing, unless nil is dealt with on the spot;
  `array[i]?` and `hash[k]?` return `T?`.
- No `eval`, `send` or `define_method`. Macros cover those uses.
- Strings are immutable, so `freeze` does nothing.
- `[1, "a"]` and `{1, "a"}` are tuples, printed as `[1, "a"]`.
- `a.zip(b)` raises when `b` is shorter, instead of filling up with nil.
- `value.class` gives a `Class` with `name`, `superclass` and `==`, not a full object.
- Plain values (numbers, booleans, symbols) have no `object_id` or `equal?`.
- Integers are 64-bit and raise `OverflowError`.
- Any parameter can be passed by name.
