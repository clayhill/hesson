# Language reference

This describes the Hesson language, for looking things up. To learn it, start with the
[tutorial](TUTORIAL.md). The classes that come with it are in [LIBRARY.md](LIBRARY.md), and
[STABILITY.md](STABILITY.md) says which parts can still change.

Where this page says nothing, Hesson does what Ruby does. If it does not, that is a mistake in
Hesson or on this page. The test suite runs all samples: `# =>` shows what a line prints, and
`# error:` the message of the compiler.

- [Text of a program](#text-of-a-program)
- [Literals](#literals)
- [Variables and constants](#variables-and-constants)
- [Operators](#operators)
- [Conditions and loops](#conditions-and-loops)
- [Methods](#methods)
- [Blocks and procs](#blocks-and-procs)
- [Classes](#classes)
- [Modules](#modules)
- [Types](#types)
- [Nil and unions](#nil-and-unions)
- [Exceptions](#exceptions)
- [Macros](#macros)
- [Files and packages](#files-and-packages)
- [Rust](#rust)
- [Running a program](#running-a-program)

## Text of a program

A program is UTF-8 text in files that end in `.hsn`. A statement ends at the end of the line or
at a `;`. It continues on the next line after an operator, a comma or an opening bracket, and
if the next line starts with `.` or `&.`. A comment runs from `#` to the end of the line.

Names of variables and methods start with a small letter or `_`, and names of classes, modules and
constants with a capital. A method name can end in `?` or `!`, or in `=` for an assignment.

These words cannot be names of variables:

```text
abstract and begin break case class def do else elsif end ensure extern false for if in include
macro module next nil not or private require rescue return self super then true unless until
when while yield
```

`alias`, `retry`, `protected` and `loop` also have a meaning, where a method call can be.

## Literals

| Literal | Type |
| --- | --- |
| `42`, `1_000`, `0xff`, `0b11`, `0o17` | `Int`, 64 bits with a sign |
| `1.5`, `1e3` | `Float`, 64 bits |
| `true`, `false` | `Bool` |
| `nil` | `Nil` |
| `"a #{b}\n"`, `%(a)`, `%Q(a)` | `String` with interpolation and escapes |
| `'a'`, `%q(a)` | `String` without them |
| `<<~END` | `String` of several lines, without their shared indentation |
| `:name`, `:"two words"` | `Symbol` |
| `/a+/i`, `%r{a/b}` | `Regexp`, with the options `i`, `m` and `x` |
| `[1, 2]`, `%w[a b]`, `%i[a b]` | `Array` |
| `{"a" => 1}`, `{a: 1}` | `Hash` |
| `1..5`, `1...5`, `1..`, `..5` | `Range`, `...` without the end |
| `{1, "a"}` | a tuple: a fixed number of values that each have a type |
| `->(x : Int) { x + 1 }` | a proc |

```ruby
puts 0xff + 1_000 # => 1255
puts "1 + 1 = #{1 + 1}" # => 1 + 1 = 2
puts %q(1 + 1 = #{1 + 1}) # => 1 + 1 = #{1 + 1}
p %w[a b] # => ["a", "b"]
p({a: 1, "b" => 2}) # => {a: 1, "b" => 2}

text = <<~END
  one
    two
END
p text # => "one\n  two\n"
```

An empty list or hash gets its type from what is put in it later. If nothing is, or to be
explicit, write `[] of Int` or `{} of String => Int`.

A list has one type of item. `[1, 2.5]` holds floats. `[1, "a"]` is a tuple as long as
nothing changes it, and an `Array(Int | String)` otherwise.

Strings cannot be changed. `s += "x"` makes a new one.

## Variables and constants

| Name | What it is |
| --- | --- |
| `name` | A local variable, which starts to exist when it gets a value |
| `@name` | A variable of an object, or of a class inside a class method |
| `@@name` | A variable of a class and its subclasses |
| `NAME` | A constant, which gets a value once |

A variable has one type in its whole scope, which the compiler derives from everything that is
assigned to it. `name : Type = value` writes the type down.

```ruby
a, b = 1, 2
a, b = b, a
first, *others = [1, 2, 3]
p a, others # => 2, [2, 3]

total : Float = 0
total += 1
p total # => 1.0
```

`if`, `while` and `begin` have no scope of their own. Blocks see the variables around them and
can change them, and what they introduce stays inside. Methods, classes and modules see no local
variables from outside.

```ruby
sum = 0
[1, 2].each do |n|
  double = n * 2
  sum += double
end
puts sum # => 6
```

```ruby error
3.times { last = 1 }
puts last # error: undefined variable or method `last`
```

There are no global variables. [RUBY.md](RUBY.md#global-variables) shows what to use.

## Operators

From the strongest to the weakest:

| Operator | |
| --- | --- |
| `.` `&.` `[]` `::` | |
| `~` and the `+` of `+a` | |
| `**` | from right to left |
| the `-` of `-a` | `-2 ** 2` is `-4`, and `-2.abs` is `2` |
| `!` | |
| `*` `/` `%` | |
| `+` `-` | |
| `<<` `>>` | |
| `&` | |
| `\|` `^` | |
| `<` `<=` `>` `>=` | |
| `==` `!=` `<=>` `===` `=~` `!~` | |
| `&&` | |
| `\|\|` | |
| `..` `...` | |
| `a ? b : c` | from right to left |
| `=` `+=` `\|\|=` and the like | from right to left |
| `not` | |
| `and` `or` | equally strong |
| `if` `unless` `while` `until` `rescue` after a statement | |

Except for `&&`, `||`, `!`, `not`, `and`, `or`, `+a`, the ranges and the assignments, an operator
is a method call, and a class can define it. `a != b` is the opposite of `a == b`, and
`a !~ b` of `a =~ b`. `a += b` means `a = a + b`, and `a ||= b` assigns only if `a` is nil or false.

```ruby
class Vec
  getter x : Int, y : Int
  def initialize(@x : Int, @y : Int); end
  def +(other : Vec) = Vec.new(@x + other.x, @y + other.y)
  def -@ = Vec.new(-@x, -@y)
  def [](i) = i == 0 ? @x : @y
  def ==(other : Vec) = @x == other.x && @y == other.y
end

v = Vec.new(1, 2) + Vec.new(3, 4)
p v[0], (-v)[1], v == Vec.new(4, 6) # => 4, -6, true
```

`Int` raises an `OverflowError` if a result does not fit in 64 bits, and a
`ZeroDivisionError` when dividing by zero. `/` and `%` round down. An `Int` together with a
`Float` gives a `Float`.

```ruby
p 7 / 2, -7 / 2, -7 % 3, 7 / 2.0 # => 3, -4, 2, 3.5
```

Comparing with `==` two types that can never be equal is an error:

```ruby error
puts "1" == 1 # error: comparing String with Int is always false
```

## Conditions and loops

Everything except `nil` and `false` counts as true. `if`, `unless`, `case` and `begin` have
a value: that of the last statement that ran.

```ruby
n = 5
size = if n > 9
  "large"
elsif n > 3
  "medium"
else
  "small"
end
puts size # => medium
puts "odd" if n % 2 == 1 # => odd
puts n.even? ? "even" : "odd" # => odd
```

`case` compares with `===`. So a `when` can hold a class, a range, a regular expression, a proc or a
value, or several of them with commas. Without a value behind `case`, the first
condition that is true counts.

```ruby
def describe(x) = case x
  when nil then "nothing"
  when 0 then "zero"
  when 1..9, Float then "small"
  when /^a/ then "starts with an a"
  else "something else"
  end

puts describe(7) # => small
puts describe("apple") # => starts with an a
```

`while`, `until`, `for a in list` and `loop do` repeat. `begin ... end while condition` runs at
least once. `break` stops a loop and can give it a value, and `next` goes on with the next round.

```ruby
i = 0
i += 1 while i < 5
puts i # => 5

found = loop do
  i += 1
  next if i.odd?
  break i * 10
end
puts found # => 60
```

There is no `case ... in`, `redo`, `catch` or flip-flop.

## Methods

```ruby
def area(width, height = width)
  width * height
end

def half(n : Float) : Float = n / 2

puts area(3), area(3, 4), half(5) # => 9, 12, 2.5
```

A method returns its last value, or that of `return`. It ends in `end`, or has one expression
after `=`.

| Parameter | What it takes |
| --- | --- |
| `a` | One argument, by place or by name |
| `a : Int` | The same, if it is an `Int` |
| `a = 1` | The same, and it can be left out |
| `*rest` | The other arguments, as an `Array` |
| `a:`, `a: 1` after the others | An argument by name |
| `**options` | The other named arguments, as a `Hash` with symbols |
| `&block` | The block, or nil |
| `@a` | In `initialize`: one argument, and assigns it to `@a` |

Every parameter can be given by name, also one without a `:`. A call passes the items of a list
with `*list` and those of a hash with `**hash`. The hash needs a method with a `**` parameter.

```ruby
def tag(name, *classes, id: "none", **others)
  "#{name} #{classes} #{id} #{others}"
end

puts tag("p", "a", "b", id: "x", lang: "en") # => p ["a", "b"] x {lang: "en"}
```

Several methods can have the same name if the types or the number of their parameters differ. The
most specific one that fits is called: `Int` before `Int | String`, and that before a parameter
without a type. Of two with the same parameters, the last one counts, in the whole program.

```ruby
def show(x : Int) = "a number"
def show(x : Array(Int)) = "numbers"
def show(x) = "anything"

puts show(1), show([1]), show(1.5) # => a number, numbers, anything
```

A parameter without a type takes anything for which the body compiles. The compiler checks the
method again for each combination of types it is called with. So it does not check a method that
nothing calls, unless all its parameters have a type.

A recursive method sometimes needs a written result type. The compiler says when.

Parentheses around arguments are optional in a statement: `puts area 3, 4`.

## Blocks and procs

A block is code that goes with a call, in `{ }` or `do ... end`. Braces belong to the nearest
call and `do` to the first one in the statement. The method runs it with `yield`, and
`block_given?` tells whether there is one. Giving a block to a method that takes none is an error.

```ruby
def twice
  yield 1
  yield 2
end

twice { |n| puts n * 10 } # => 10, 20
```

- `it` or `_1` is the argument of a block without parameters.
- `|a, (b, c)|` takes a pair or list apart, and `|key, value|` does so for the items of a hash.
- `next` ends the block with a value, `break` ends the call that the block was given to, and
  `return` ends the method around it.
- `&:name` is a block that calls that method, and `&handler` passes a proc as the block.

```ruby
p [1, 2, 3].map { it * 2 } # => [2, 4, 6]
p %w[a b].map(&:upcase) # => ["A", "B"]
p [[1, [2, 3]]].map { |a, (b, c)| a + b + c } # => [6]
p [1, 2, 3].each { |n| break n * 100 if n == 2 } # => 200
```

A proc is a block as a value. `->(x : Int) { x + 1 }`, `proc { |x| ... }` and
`lambda { |x| ... }` make one, and so does a `&block` parameter that the method keeps. `call`,
`.()` and `[]` run it. Its type is written `Int -> Int`, `Int, String -> Bool` or `-> Nil`.

```ruby
class Button
  def initialize
    @handlers = [] of String -> Nil
  end

  def on_click(&handler : String -> Nil) = @handlers << handler
  def click = @handlers.each { |h| h.call("clicked") }
end

button = Button.new
button.on_click { |text| puts text }
button.click # => clicked
```

`instance_eval(&block)` and `instance_exec(value, &block)` run a block with another object as
`self`. Calls without a receiver then go to that object, and otherwise to a function. They never
go to the object that was `self` outside the block.

## Classes

```ruby
class Animal
  attr_reader :name

  def initialize(@name : String)
  end

  def speak = "..."
  def to_s = "#{@name} says #{speak}"
end

class Dog < Animal
  def initialize(name, @tricks = 0)
    super(name)
  end

  def speak = "woof"
end

puts Dog.new("Rex") # => Rex says woof
puts Dog.new("Rex").is_a?(Animal) # => true
```

An object is a reference: two variables can have the same object, and both see a change.
Numbers, booleans, symbols, strings, ranges and tuples cannot change.

- `super` calls the method of the superclass with the same arguments, and `super(a)` with others.
- `def self.make` is a method of the class. `class << self` can hold several.
- `private` and `protected` work on the methods after them, or on the one they are written before.
  A private method can only be called on `self`, and a protected one only by objects of the same class.
- `@count = 0` directly in the class is the value that new objects start with. `@count : Int`
  only gives the type.
- A variable that `initialize` does not set can be nil.
- `abstract class` cannot have objects, and `abstract def` has to be written in every subclass.
- A class can be opened again to add methods, also one that comes with Hesson.
- `self.class` gives a class with `name`, `superclass` and `==`. A class can be a value:
  `kinds = [Dog, Cat]`, followed by `kinds[0].new("Rex")`.

These macros write methods:

| | |
| --- | --- |
| `attr_reader :a`, `attr_writer :a`, `attr_accessor :a` | As in Ruby |
| `getter a : Int`, `property a : Int = 1` | The same, with a type and a first value |
| `weak_property parent : Node?` | A reference that does not keep the object alive |
| `record Point, x : Int, y : Int` | A class with these values, `==`, `hash` and `to_s` |
| `Point = Struct.new(:x, :y)` | As in Ruby, with the types of what is assigned |

```ruby
record Point, x : Int, y : Int

p Point.new(1, 2) == Point.new(1, 2) # => true

class Int
  def double = self * 2
end
puts 4.double # => 8
```

`==` compares whether it is the same object, unless the class defines it. To use objects as keys
of a hash, define `==` and `hash`.

A class can have types as parameters. They are derived from the arguments of `new` if possible.

```ruby
class Box(T)
  getter value : T
  def initialize(@value : T); end
  def map = Box.new(yield @value)
end

p Box.new(2).map { |n| "#{n}!" }.value # => "2!"
```

A call to a method that does not exist is an error, with a suggestion if there is a similar name:

```ruby error
class Cat
  def purr = "prr"
end
Cat.new.pur # error: undefined method `pur` for Cat
```

## Modules

A module groups classes, constants and methods, and `::` reaches into it. `include` adds its
methods to a class. Abstract methods in a module say what the class must have, and a module can be
used as the type of everything that includes it.

```ruby
module Shape
  abstract def area : Float
  def describe = "#{self.class.name} of #{area}"
end

class Square
  include Shape
  def initialize(@side : Float); end
  def area : Float = @side * @side
end

module Geometry
  UNIT = "cm"
  def self.largest(shapes : Array(Shape)) = shapes.max_by { |s| s.area }
end

puts Geometry.largest([Square.new(1), Square.new(2)]).describe # => Square of 4.0
puts Geometry::UNIT # => cm
```

`Comparable` gives a class with `<=>` the other comparisons, and `Enumerable` gives a class
with `each` about a hundred methods, such as `map` and `sort_by`.

## Types

| Type | Values |
| --- | --- |
| `Int`, `Float`, `Bool`, `String`, `Symbol`, `Nil` | |
| `Array(Int)`, `Hash(String, Int)`, `Set(Int)`, `Range` | Collections |
| `Dog`, `Shape`, `Box(Int)` | Objects of a class or its subclasses, or of a class with the module |
| `Int?` | An `Int` or nil |
| `Int \| String` | One of several |
| `{Int, String}` | A tuple |
| `Int -> String`, `Int, Int -> Bool`, `-> Nil` | A proc |
| `self` | The class around it |

The compiler derives the types of variables, parameters and results from the whole program. Types
you write are checks, and documentation. They are needed for an empty list or hash that
nothing is put in, and for some recursive methods.

Where values of two types meet, the result is:

- the shared superclass, if there is one;
- `Float` for `Int` and `Float`;
- `T?` for a `T` and nil;
- otherwise a union.

An `Int` is accepted where a `Float` is asked for. All other conversions are method calls, such as
`to_s`, `to_i` and `to_f`. `Integer(x)` and `Float(x)` raise an `ArgumentError` if a text is not a
number.

An `Array(Dog)` is not an `Array(Animal)`, because somebody could add a `Cat` to it. A literal such
as `[Dog.new("Rex")]` becomes what the place where it is used needs.

## Nil and unions

On an `Int?` or a union you can call only what every possible type has. A test narrows it:

```ruby
def describe(x : Int | String | Nil)
  return "nothing" if x.nil?
  if x.is_a?(Int)
    "the number after #{x} is #{x + 1}"
  else
    "#{x.size} letters"
  end
end

puts describe(1), describe("four"), describe(nil) # => the number after 1 is 2, 4 letters, nothing
```

```ruby error
def first_letter(word : String?) = word.upcase
puts first_letter("a") # error: so it can be nil here
```

These tests narrow: `if x`, `unless x`, `x.nil?`, `x == nil`, `x.is_a?(T)`, `x.respond_to?(:name)`,
`case x when T`, `&&`, `||`, `!`, `while x`, and a `return`, `next`, `break` or `raise` for the other
case. They work for local variables, and for `@name`, `a.b` and `a[i]` until something is
assigned to those. If a method that is called in between has changed them, the program raises
a `NilError`.

- `a&.b` is nil if `a` is.
- `a || b` is `b` if `a` is nil or false.
- `a.not_nil!` raises a `NilError` if `a` is nil.
- `a.as(T)` raises a `TypeError` if `a` is not a `T`.

`list[i]` and `hash[key]` raise an `IndexError` or `KeyError` if there is nothing. `list[i]?` and
`hash[key]?` give nil. So do the plain forms where the code around them deals with nil:
`hash[key] || 0`, `if hash[key]`, `hash[key].nil?` and `hash[key]&.size`.

```ruby
ages = {"Ann" => 30}
p ages["Bo"]?, ages["Bo"] || 0 # => nil, 0
begin
  ages["Bo"]
rescue e : KeyError
  puts e.class # => KeyError
end
```

## Exceptions

```ruby
class TooOld < StandardError
  getter age : Int
  def initialize(@age : Int) = super("#{@age} is too old")
end

def check(age)
  raise TooOld.new(age) if age > 99
  "fine"
rescue e : TooOld
  "#{e.message}, by #{e.age - 99}"
else
  "checked"
ensure
  puts "done"
end

puts check(101) # => done, 101 is too old, by 2
puts check(5) # => done, checked
```

- `raise "text"` raises a `RuntimeError`, `raise Kind, "text"` another one, and `raise` alone
  the current one again.
- `rescue A, B => e` and `rescue e : A | B` mean the same. Without a class, `rescue` takes a
  `StandardError`.
- `retry` in a `rescue` starts the `begin` or method again.
- `value rescue other` is the short form for one expression.
- `ensure` always runs, also after `return` and `break`.

An exception that nobody rescues ends the program with exit code 1 and prints the message with the
lines that led to it, as [DEBUGGING.md](DEBUGGING.md) shows.

| Exception | When |
| --- | --- |
| `ArgumentError` | A method cannot use this value |
| `IndexError`, and below it `KeyError` | There is no such item |
| `NilError` | `not_nil!`, or something became nil after a test |
| `TypeError` | `as` with another type |
| `ZeroDivisionError`, `OverflowError` | Calculating with `Int` |
| `IOError` | Files, processes and the network |
| `RuntimeError` | `raise "text"` |

They are all below `StandardError`, and that is below `Exception`.

## Macros

A macro runs in the compiler and gives the code that takes its place. In it, `{{ value }}` inserts
something, and `{% if %}`, `{% for %}` and `{% name = value %}` decide what is inserted.

```ruby
macro flags(*names)
  {% for name, i in names %}
    def {{name.id}}? = (@bits >> {{i}}) & 1 == 1
  {% end %}
end

class Permissions
  flags :read, :write
  def initialize(@bits : Int); end
end

p Permissions.new(2).read?, Permissions.new(2).write? # => false, true
```

The arguments are pieces of source code, not values. These methods work on them:

| On | Methods |
| --- | --- |
| Everything | `id` (without quotes or `:`), `stringify`, `is_a?`, `nil?` |
| Names and strings | `size`, `upcase`, `downcase`, `capitalize`, `camelcase`, `underscore`, `starts_with?`, `ends_with?`, `includes?`, `gsub` |
| Lists | `size`, `empty?`, `first`, `last`, `includes?`, `join`, `map`, `select`, `reject`, `any?`, `all?`, `[]` |
| Hashes and named arguments | `keys`, `values`, `empty?`, `[]` |
| Declarations such as `a : Int = 1` | `name`, `type`, `value` |
| Calls | `name`, `args`, `named_args` |
| Blocks | `body`, `args` |
| `@type`, the class around the macro | `name`, `superclass`, `abstract?`, `instance_vars`, `methods`, `has_method?`, `subclasses` |

`{% raise "text" %}` is a compile error at the call. `{% ... %}` also works outside a macro, in
a method or class.

Three macros are called by the compiler if they exist:

- `macro method_missing(call)` in a class, for a method that the class does not have.
- `macro inherited`, for each subclass, with `@type` as the subclass.
- `macro included`, for each class that includes the module.

```ruby
class Settings
  def initialize(@values : Hash(String, String)); end

  macro method_missing(call)
    {% if call.args.empty? %}
      @values[{{call.name.stringify}}]? || "not set"
    {% else %}
      {% raise "#{call.name} takes no arguments" %}
    {% end %}
  end
end

puts Settings.new({"color" => "blue"}).color # => blue
```

Variables that a macro introduces are visible where it is called.

## Files and packages

`require "./name"` adds the file `name.hsn` next to this one, `require "./lib/*"` all files in a
directory, and `require "name"` a library, a package or a Rust crate. A file is added once. All
files are one program, and share all their classes and functions.

`Hesson.toml` describes a project. [PACKAGES.md](PACKAGES.md) has its keys and the rules for
versions.

## Rust

`require "regex"` for a crate in `Hesson.toml` makes its public functions and types available. To
call something else, write the Rust yourself:

```ruby
extern def leading_zeros(n : Int) : Int = "{n}.leading_zeros() as i64"

puts leading_zeros(1) # => 63
```

`extern class Name = "crate::Type"` makes a Rust type usable. [BINDINGS.md](BINDINGS.md) has the
details. The compiler trusts these declarations; a wrong one can lead to an error message about
Rust code.

## Running a program

The statements outside classes and methods run from top to bottom, file after file in the order
of the `require` lines. A method can be called above the place where it is defined. A constant gets its value
before the first statement runs, if that value depends only on other constants.

`ARGV` has the arguments and `ENV` the environment. The program ends after the last statement, at
`exit` or at `abort`. It does not wait for threads that are still running.

An object is freed as soon as nothing refers to it, and objects that refer to each other in a
circle some time later. [LIBRARY.md](LIBRARY.md#memory) has the details.

Threads share all objects, and one of them runs at a time. Another thread can only take over where
the program waits, so `@count += 1` needs no `Mutex`. `Parallel` uses all processor
cores. See [CONCURRENCY.md](CONCURRENCY.md).
