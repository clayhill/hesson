# Hesson

A Ruby-like language with static types, no annotations to write, and native
binaries. Hesson compiles to Rust.

```ruby
class Account
  attr_reader :owner, :balance

  def initialize(@owner, @balance = 0)
  end

  def deposit(amount)
    raise ArgumentError.new("amount must be positive") unless amount.positive?
    @balance += amount
    self
  end
end

accounts = [Account.new("Ann").deposit(100), Account.new("Bob", 20)]
richest = accounts.max_by { |a| a.balance }
puts "#{richest.owner} has #{richest.balance}"
```

Every type here is inferred and checked before the program runs:

```
error: undefined method `upcase` for Nil
 --> main.hsn:3:12
  |
3 | puts first.upcase
  |            ^^^^^^ the receiver is String?, so it can be nil here
  help: check it with `if` first, or use `&.upcase`
```

## Install

You need [Rust](https://rustup.rs), both to build `hsn` and to run it.

```bash
cargo install --path crates/hesson-cli
```

| Command | |
|---|---|
| `hsn new app` | Create a project |
| `hsn run [file.hsn] [args]` | Compile and run a file, or the current project |
| `hsn build [--release] [-o path]` | Compile only |
| `hsn check` | Report type errors without compiling |
| `hsn test` | Run `*_spec.hsn` files |
| `hsn fmt [--check]` | Fix indentation |
| `hsn emit` | Show the generated Rust |

Projects build in `.hesson/`; single files build in `~/.cache/hesson`.

## A tour

**Nil is checked.** `T?` is a `T` or nil. Testing a variable narrows it.

```ruby
user = users.find { |u| u.name == "Ann" }
puts user.email if user
puts user&.email || "nobody"
```

**Methods are templates.** `def add(a, b) = a + b` works for any types that have
a `+`, and is compiled once for each combination. Annotate where you want to:
`def add(a : Int, b : Int) : Int`.

**Classes, modules, generics, blocks, exceptions** work as you expect:

```ruby
module Shape
  abstract def area : Float
end

class Circle
  include Shape
  def initialize(@r : Float); end
  def area = Math::PI * @r ** 2
end

shapes = [Circle.new(1.5), Square.new(2)]
puts shapes.sum { |s| s.area }
```

**Macros** replace runtime metaprogramming. They run in the compiler, and their
output is type-checked like other code.

```ruby
module Json
  def to_json : String
    parts = [] of String
    {% for v in @type.instance_vars %}
      parts << "\"{{v.name}}\":" + @{{v.name}}.to_json
    {% end %}
    "{" + parts.join(",") + "}"
  end
end
```

`attr_accessor`, `property` and `record` are ordinary macros in the
[prelude](crates/hesson-std/src/prelude.hsn). `method_missing` is one too, so a
call it does not handle is still a compile error.
[examples/orm.hsn](examples/orm.hsn) builds an ActiveRecord-style DSL.

**Crates from crates.io** go in `Hesson.toml`, and you call them with a Rust
template:

```toml
[dependencies]
regex = "1"
```

```ruby
extern class Regex = "regex::Regex"
  extern def self.new(pattern : String) : Regex = "regex::Regex::new({&pattern})"
  extern def match?(text : String) : Bool = "{&self}.is_match({&text})"
end

puts Regex.new("[0-9]+").match?("room 101")
```

`{x}` passes a value and `{&x}` a reference. A Rust `Err` is raised as an exception.

**Specs** use a small RSpec-like library:

```ruby
describe "Account" do
  it "adds deposits" do
    expect(Account.new("Ann").deposit(5).balance).to eq(5)
  end
end
```

## Differences from Ruby

- `list[9]` raises when missing; `list[9]?` returns nil.
- `hash[key]` raises on a missing key, unless the code around it deals with nil:
  `hash[key] || 0`, `if hash[key]`, `hash[key].nil?`.
- A value of several types is a union, such as `Int | String`. You can call what all
  of them have; for the rest, test first with `case`, `is_a?` or `respond_to?`.
- A list or hash has one item type everywhere. Adding `"x"` to a list of numbers on
  line 9 makes it `Array(Int | String)` on line 1 too, so `list.sum` no longer compiles.
- `1 == "1"` is an error, not false, unless one side is a union.
- `[1, 2.5]` holds floats, so its first item prints as `1.0`.
- Strings are immutable: `s += "x"`, not `s << "x"`.
- Integers are 64-bit and raise on overflow.
- There is no `eval`, `send` or global variable.
- A recursive method sometimes needs its return type written down. The compiler
  tells you when.

## Not there yet

- Threads or async
- `**options`, nested targets such as `(a, b), c = ...`, and lazy enumerators
- Built-in regular expressions (use the `regex` crate as above)
- An editor language server
- Incremental checking: the whole program is checked on every run
- Collecting reference cycles: they leak
- `hsn fmt` corrects indentation only

## Development

```bash
cargo test
```

This compiles and runs every program in `tests/run`, `tests/errors` and
`examples`, and compares the output with the `.out` file beside it.
About half of the programs in `tests/run` were also run with Ruby and print the
same there (hashes in the style of Ruby 3.4: `{a: 1}`). [docs/DESIGN.md](docs/DESIGN.md) explains how the
compiler works and why.
