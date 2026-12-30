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
