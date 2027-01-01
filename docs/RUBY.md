# Coming from Ruby

There are two ways to bring Ruby code along. You can [convert a file](#converting-a-file), or
keep the Ruby program and [replace one slow part](#replacing-one-slow-part) with Hesson.

## Converting a file

```bash
hsn convert report.rb
```

This writes `report.hsn` next to the Ruby file, and never over a file that exists. It rewrites
what it can, runs the type checker, and lists the lines you have to look at:

```
Wrote report.hsn

One line needs your attention:

report.hsn:17  Row.new(h["name"], Date.parse(h["date"]), h["items"].sum { |i| i["price"] * i["n"] })
  expected String, found JSON::Value; convert it with `.to_s` or string interpolation

After you changed these, `hsn check report.hsn` tells if there is more.
```

It converts one file at a time. For a file that needs others, convert those first. Gems are
out of reach: look for a Rust crate that does the same, and read
[Using Rust crates](BINDINGS.md).

Some of what it does for you:

| Ruby | Hesson |
| --- | --- |
| `text << "x"`, when `text` is a variable of this method | `text += "x"` |
| `name.upcase!` | `name = name.upcase` |
| `$1` after `=~` | `m[1]`, with `m = line.match(...)` |
| `@count` in `def self.add` | `@@count`, which starts as nil in the class |
| `attr_accessor` in `class << self` | the methods it stands for |
| `if x = list.shift` | `if x = list.shift?` |
| `if __FILE__ == $0` | the code inside it |
| `DATA.read` | a heredoc at the top |
| `$stderr`, `Integer`, `require_relative "a"` | `STDERR`, `Int`, `require "./a"` |

Run the Ruby program and the Hesson program with the same input and compare what they print.
The type checker finds most differences, but not all.

## What to do with the rest

### A list or hash that starts empty

`[]` gets its type from what you put in it. If nothing in the program does, write it down:

```ruby
names = [] of String
ages = {} of String => Int
puts names.size + ages.size
```

### Something that can be nil

`find`, `match`, `hash[key]?` and `ENV["HOME"]?` can give nil, and the compiler makes you
decide what happens then.

```ruby
ages = {"Ann" => 41}

if age = ages["Bob"]?
  puts age + 1
else
  puts "no Bob"
end
puts ages["Ann"]? || 0
```

In Ruby `list[9]`, `first`, `last`, `shift`, `pop`, `min` and `max` give nil when there is
nothing. In Hesson they raise, so most code can use the result without a check. Put a `?`
after them to get nil.

### A string that someone else changes

Strings never change. A method that added to its argument returns the new text:

```ruby
def add_line(text, line) = text + line + "\n"

page = ""
page = add_line(page, "Hello")
page = add_line(page, "Bye")
puts page
```

Inside one method `text += "x"` is fine, also in a loop. For text from many places, collect
the parts in a list and `join` them.

### Values of several types

`Int | String` is a type, and a list can hold both. Before you use a method that only one of
them has, ask which one it is:

```ruby
def double(x)
  case x
  when Int then x * 2
  when String then "#{x}#{x}"
  end
end

[1, "a"].each { |x| puts double(x) }
```

JSON is the usual place for this. Say what you expect with `to_s`, `to_i` and the like, or
describe the data with a class and `JSON::Serializable`, which [the library
guide](LIBRARY.md) shows.

### `send`, `define_method` and `method_missing`

`send(:name)` with a fixed name becomes an ordinary call. If the name comes from outside,
write down the names it can be:

```ruby
class Robot
  def left = puts "turning left"
  def right = puts "turning right"

  def obey(word : String)
    case word
    when "left" then left
    when "right" then right
    else raise ArgumentError.new("no such command: #{word}")
    end
  end
end

Robot.new.obey("left")
```

`define_method` in a loop becomes a macro. The names have to be in the source:

```ruby
class Settings
  {% for name in %w[host port] %}
    def {{name.id}} = "the {{name.id}}"
  {% end %}
end

puts Settings.new.port
```

`method_missing` exists, and runs while compiling. [DESIGN.md](DESIGN.md) explains it.

### `eval`, `binding`, `ObjectSpace` and friends

These need the source or all objects while the program runs, and a compiled program has
neither. There is no general replacement. A hash from names to blocks covers a lot of what
`eval` is used for:

```ruby
commands = {
  "add" => ->(a : Int, b : Int) { a + b },
  "sub" => ->(a : Int, b : Int) { a - b },
}
puts commands["sub"].call(5, 3)
```

`GC.start`, `GC.disable`, `GC.stat` and `WeakRef` do exist; see [Memory](LIBRARY.md#memory).

### Global variables

Use a class variable, or pass the value along:

```ruby
module Log
  @@quiet = false
  def self.quiet=(value : Bool)
    @@quiet = value
  end
  def self.say(text) = (puts text unless @@quiet)
end

Log.say("one")
Log.quiet = true
Log.say("two")
```

### `catch` and `throw`

Put the loops in a method and `return` from it.

### Pattern matching with `case ... in`

Hesson has `case ... when` with types, ranges, regular expressions and several values, but no
`in`. Take the value apart first: `name, age = pair`.

### Code that nothing calls

Hesson checks a method for the types it is called with. A method that nothing calls is not
checked, unless its parameters have types. The converter names these methods at the end.

## Differences that compile

These give another result without an error, so they are worth knowing:

- Integers are 64-bit. A result that doesn't fit raises `OverflowError`.
- `[1, 2.5]` holds floats, so its first item prints as `1.0`.
- `list[9]` raises instead of giving nil.
- `"1" == 1` doesn't compile, but if one side can be of both types it is just false.

The README has [a longer list](../README.md#differences-from-ruby).

## Replacing one slow part

Any Hesson file can become an extension that Ruby loads with `require`. This is
`distance.hsn`:

```ruby
module Distance
  # How many letters have to change to turn one word into the other
  def self.between(a : String, b : String) : Int
    row = (0..b.size).to_a
    letters = b.chars
    a.chars.each_with_index do |x, i|
      above, row[0] = row[0], i + 1
      letters.each_with_index do |y, j|
        cost = x == y ? 0 : 1
        above, row[j + 1] = row[j + 1], [row[j] + 1, row[j + 1] + 1, above + cost].min
      end
    end
    row[b.size]
  end

  def self.closest(word : String, list : Array(String)) : String?
    list.min_by? { |other| between(word, other) }
  end
end
```

```bash
hsn build --ruby --release distance.hsn
```

```
Built distance.bundle
Ruby can call Distance.between, Distance.closest
```

Then, in Ruby:

```rb
require "./distance"

Distance.between("kitten", "sitting")         # => 3
Distance.closest("rubi", ["rust", "ruby"])    # => "ruby"
Distance.between("a", nil)                    # TypeError: `b` of Distance.between has to be a String, not nil
```

The same method in Ruby 2.6 takes 35 times as long for two texts of 208 letters, and 8 times as long
for these two words. A call from Ruby costs about a tenth of a microsecond, so give Hesson a
whole job and not a tiny step of one.

### What Ruby can use

Methods, classes and modules get the same names in Ruby. Methods outside a module end up in a
module with the name of the file. Every parameter needs a type, because Ruby's calls are not
there to infer them from. What can't be used is listed after the build, with the reason.

| Hesson | Ruby |
| --- | --- |
| `Int`, `Float`, `Bool`, `String`, `Symbol`, `T?` | the same. Text has to be UTF-8 |
| `Int \| String` | either of them |
| `Array`, `Hash`, `Range`, tuples | a copy, so a change on one side doesn't show on the other |
| your own classes | an object of a class with that name. It is the same object on both sides |
| a block | a block |
| an exception | an exception. Your own classes keep their name, class and message |

Things to know:

- `puts` in Hesson goes to Ruby's `$stdout`.
- An exception from a Ruby block passes through the Hesson code and back to Ruby. `ensure`
  runs, but Hesson can't rescue it.
- Hesson code holds Ruby's lock while it works, like any extension. It lets go when it waits,
  such as in `sleep` or when it reads from the network.
- Hesson code that runs in a Ruby thread has that thread's stack, which is smaller than the
  main one. Very deep recursion is safer in the main thread.

### As a gem

```bash
hsn gem
```

In a project, this packs the extension and whatever `README` and `LICENSE` there are into a
gem such as `distance-1.2.0-arm64-darwin.gem`. Name, version, `description`, `authors`,
`license` and `homepage` come from `[package]` in `Hesson.toml`. People who install it need
neither Hesson nor Rust.

A gem is for one kind of system. Build the one for Linux on Linux, for example in CI; it
then works on systems with the same or a newer glibc. Ruby on Windows isn't supported.
