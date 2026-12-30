# Roadmap

In order. Each step builds on the one before it.

1. **Harden type inference** (first round done). 23 realistic Ruby programs, about
   2,900 lines, print the same in Ruby and Hesson; they are in `tests/run`. Continue
   whenever a new program shows a gap. Known gaps: `**options`,
   nested targets (`(a, b), c = ...`), lazy enumerators, `Hash#default=`,
   `define_method`, and regular expression literals.
2. **Union types** (done), such as `Int | String`, so mixed arrays, hashes with mixed
   values and `if` branches of different types work as in Ruby. Known gaps: no name
   for a union (`alias`), and an instance variable has one type for all objects of a
   class, so a `Stack` used for both numbers and strings holds the union.
3. **Language server** (`hesson-lsp`): live errors, hover types, go to definition.
   Large projects may need faster checking first, because every run checks the whole
   program.
4. **A real formatter**: `hsn fmt` corrects only indentation today.
5. **Threads or async**. Objects use single-threaded reference counts, so this needs
   a design decision first.

## Ruby DSL techniques

What Ruby DSLs commonly use and Hesson cannot do yet, most important first. This list
is separate from the steps above and has no place in their order yet.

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
