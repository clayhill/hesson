# Hesson

Hesson is a programming language that looks a lot like Ruby and compiles to Rust. It
is statically typed, but you rarely have to write a type because the compiler works
them out. There are more examples on the [website](https://clayhill.github.io/hesson/).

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

The compiler checks all of this before the program runs. If you call a method on
something that might be nil, for example, you get this:

```
error: undefined method `upcase` for Nil
 --> main.hsn:3:12
  |
3 | puts first.upcase
  |            ^^^^^^ the receiver is String?, so it can be nil here
note: `find` returns nil when nothing matches
 --> main.hsn:2:9
  |
2 | first = names.find { |n| n.size > 3 }
  |         ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
  help: check it with `if` first, or use `&.upcase`
```

## Install

On macOS and Linux:

```bash
curl -fsSL https://clayhill.github.io/hesson/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://clayhill.github.io/hesson/install.ps1 | iex
```

This puts `hsn` in `~/.hesson/bin`. Hesson needs [Rust](https://rustup.rs) to build your
programs, and the installer offers to get that too if you don't have it. `hsn setup` does
the same later on.

If you have Rust already, you can also build `hsn` from source:

```bash
cargo install --git https://github.com/clayhill/hesson hesson-cli
```

| Command | |
|---|---|
| `hsn new app` | Create a project |
| `hsn run [file.hsn] [args]` | Compile and run a file, or the current project |
| `hsn build [--release] [-o path]` | Compile only |
| `hsn build --target linux` | Compile for [another system](docs/SHIPPING.md) |
| `hsn check` | Report type errors without compiling |
| `hsn test` | Run `*_spec.hsn` files |
| `hsn fmt [--check] [files]` | Format code |
| `hsn emit` | Show the generated Rust |
| `hsn add regex`, `hsn add --git <address>` | Use a crate, or a [package](docs/PACKAGES.md) with Hesson code |
| `hsn update [name]`, `hsn packages` | Take newer versions, or list the current ones |
| `hsn bind regex` | Show what a crate offers |
| `hsn convert app.rb` | Rewrite a [Ruby file](docs/RUBY.md) as far as possible |
| `hsn build --ruby`, `hsn gem` | Make an extension or a gem that [Ruby](docs/RUBY.md#replacing-one-slow-part) can use |
| `hsn play [file.hsn]` | Try out code in the browser |
| `hsn repl [file.hsn]` | Try out code in the terminal, line by line |
| `hsn debug [file.hsn]` | Run a program step by step in the [debugger](docs/DEBUGGING.md#the-debugger) |
| `hsn profile [file.hsn]` | Show which methods and lines [take the time](docs/DEBUGGING.md#where-the-time-goes) |
| `hsn doc` | Make a page about your project from its comments |
| `hsn doc String#center` | Explain a class or method |
| `hsn lsp` | Language server for [editors](docs/EDITORS.md) |
| `hsn setup` | Check that Rust is there, or install it |

`hsn play` opens a page where you can change a program and run it. Next to each line it shows
the value and the type, and below that the output and the generated Rust. The page is only
available on your own machine.

`hsn repl` is a console like `irb`. It shows the value and the type of everything you enter:

```
1> words = %w[pear fig banana]
=> ["pear", "fig", "banana"] : Array(String)
2> words.find { |w| w.size > 9 }
=> nil : String?
```

It compiles your lines as one program, and runs the earlier ones again for each new line.
You don't notice that, because nothing is printed, written or sent a second time. But after a
slow calculation, every next line is slow too if you kept the result in a variable.

Build files go in `.hesson/` for a project and in `~/.cache/hesson` for a single file.

## A tour

The [tutorial](docs/TUTORIAL.md) goes slower than this, and ends with a complete program. The
[reference](docs/REFERENCE.md) has every part of the language.

### Nil

`T?` means a `T` or nil. Once you have tested a variable, the compiler knows it isn't
nil.

```ruby
user = users.find { |u| u.name == "Ann" }
puts user.email if user
puts user&.email || "nobody"
```

### Methods and types

`def add(a, b) = a + b` works for any two types you can add. The compiler makes a
separate version for each combination you use. You can write the types yourself if you
prefer: `def add(a : Int, b : Int) : Int`.

### Classes and modules

These work much as they do in Ruby, with abstract methods added. There are also
generics, blocks and exceptions.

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

### Macros

Where Ruby would use metaprogramming at run time, Hesson has macros. They run in the
compiler, and the code they produce is type-checked like the rest of your program.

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

`attr_accessor`, `property` and `record` are written this way too, and you can read them
in the [prelude](crates/hesson-std/src/prelude.hsn). `method_missing` is also a macro,
so it can reject a call it doesn't know at compile time. For something bigger,
[examples/orm.hsn](examples/orm.hsn) is a small ORM in the style of ActiveRecord.

### Rust crates

`hsn add regex` adds the crate to `Hesson.toml`. Then require it by name:

```toml
[dependencies]
regex = "1.13"
```

```ruby
require "regex"

dates = Regex.new("(\\d{4})-(\\d{2})")
puts dates.match?("in 2026-12")
puts dates.replace_all("from 2024-01 to 2025-02") { |found| found[1]&.as_str || "" }
```

`hsn` reads the crate's API and makes the classes and methods for it. This takes a few
seconds the first time. `hsn bind regex` prints what you can call, with the first
paragraph of each comment, and lists what was left out and why.

The names are the ones from the Rust documentation, with a few changes: `is_match` is
`match?`, `len` is `size` and `iter` is `to_a`. An `Option` is a value or nil, and an `Err`
is raised as an exception.
[docs/BINDINGS.md](docs/BINDINGS.md) explains the rest, including how to write a binding
by hand when you need Rust that the generated ones don't cover.

### Packages

Hesson code can come from git or from another directory:

```bash
hsn add --git https://example.com/colors.git
hsn add --path ../tables
```

`Hesson.lock` has the exact versions of packages and crates, and `hsn update` looks for newer
ones. `hsn new --lib colors` starts a package. [docs/PACKAGES.md](docs/PACKAGES.md) has the
rules for versions.

### JSON, HTTP and the command line

Regular expressions work as they do in Ruby, and JSON, an HTTP client and an option parser
come with `hsn`:

```ruby
require "http"

release = HTTP.get("https://api.github.com/repos/rust-lang/rust/releases/latest").json
if m = release["tag_name"].as_s.match(/(\d+)\.(\d+)/)
  puts "The latest Rust is #{m[0]}"
end
```

[docs/LIBRARY.md](docs/LIBRARY.md) describes them.

### Threads

Threads share all objects, and another one goes on when this one waits. `Parallel` is for
calculations: it uses all cores, and works on copies.

```ruby
threads = urls.map { |url| Thread.new { HTTP.get(url).body.size } }
p threads.map { |t| t.value }

p Parallel.map(1..4) { |n| n * n }.sum
```

### Your own small languages

A block can run with another object as `self`, a class body can call class methods, and
`**options` collects named arguments. Those three make up most Ruby DSLs:

```ruby
class Server
  def initialize
    @port = 80
    @hosts = []
  end

  def port(n)
    @port = n
  end

  def host(name, **options)
    @hosts << "#{name} #{options}"
  end

  def to_s = "port #{@port}: #{@hosts.join(", ")}"
end

def server(&block)
  s = Server.new
  s.instance_eval(&block)
  s
end

puts server {
  port 8080
  host "example.org", https: true
}
```

This prints `port 8080: example.org {https: true}`. The types are still checked: `prt 8080` is a
compile error that suggests `port`. [examples/web.hsn](examples/web.hsn) is a small web
framework in the style of Sinatra.

### Specs

`hsn test` comes with a small library modelled on RSpec:

```ruby
describe "Account" do
  it "adds deposits" do
    expect(Account.new("Ann").deposit(5).balance).to eq(5)
  end
end
```

## Differences from Ruby

- `list[9]` raises if there is no such item. Use `list[9]?` to get nil.
- `hash[key]` raises if the key is missing, unless the code around it handles nil:
  `hash[key] || 0`, `if hash[key]`, `hash[key].nil?`.
- A value that can have several types is a union, such as `Int | String`. You can call
  any method that all of the types have. For anything else, check the type first with
  `case`, `is_a?` or `respond_to?`.
- A list or hash has the same item type everywhere. If you add `"x"` to a list of
  numbers on line 9, it is an `Array(Int | String)` on line 1 as well, and `list.sum`
  no longer compiles.
- `1 == "1"` is a compile error unless one side is a union. In Ruby it is false.
- `[1, 2.5]` holds floats, so its first item prints as `1.0`.
- You can't change a string in place, so write `s += "x"` where Ruby has `s << "x"`.
- Integers are 64-bit and raise on overflow.
- `eval`, `send` and global variables don't exist.
- You sometimes have to write the return type of a recursive method. The compiler tells
  you when.

[docs/RUBY.md](docs/RUBY.md) shows what to write instead of `eval`, `send` and the rest. It also
explains how to convert a Ruby file, and how to call Hesson code from a Ruby program.

## What is missing

- Async crates, such as those built on `tokio`. [Threads](docs/LIBRARY.md#threads) work.
- Nested targets such as `(a, b), c = ...`, and lazy enumerators
- An HTTP server
- Syntax colouring and a VS Code extension

The [roadmap](docs/ROADMAP.md) says what comes next, and [STABILITY.md](docs/STABILITY.md) what a new
version can and cannot break.

## Speed

When a program calculates, Hesson is in the same range as Crystal and Go, and 7 to 18 times as
fast as Ruby with YJIT. It is slower than Crystal and Go with text, sorting, many small objects
and threads that wait for each other, and with JSON even slower than Ruby.
[docs/BENCHMARKS.md](docs/BENCHMARKS.md) has all results.

## Development

```bash
cargo test
```

This compiles and runs the programs in `tests/run`, `tests/errors` and `examples`, and compares
what it prints with the `.out` file next to it. About half of the programs in
`tests/run` were also run with Ruby and gave the same output, with hashes printed the
way Ruby 3.4 does it (`{a: 1}`).

If you want to know how the compiler works, read [docs/DESIGN.md](docs/DESIGN.md).
