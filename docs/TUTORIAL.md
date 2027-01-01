# Tutorial

In about half an hour you write a program that reads a list of expenses and says where the
money went. On the way you meet most of what makes Hesson different from Ruby and Python. You
should have programmed before, in any language.

[Install Hesson](../README.md#install) first. Put each example in a file called `main.hsn`
and run it with:

```bash
hsn run main.hsn
```

The first run takes some seconds, because Rust compiles the program. To try something small
without making a file, start `hsn repl`. `hsn play` does the same in your browser.

## Values and methods

```ruby
def share(amount, people)
  amount / people
end

name = "Ann"
puts "#{name} pays #{share(90, 4)}"
puts "#{name} pays #{share(90.0, 4)}"
```

```text
Ann pays 22
Ann pays 22.5
```

There are no types in this program, and still the compiler knows them. It looks at each call:
the first one gives `share` two integers, so the result is an integer. The second gives it a
float. For Hesson those are two versions of the same method.

A mistake shows up before the program runs:

```ruby
def share(amount, people)
  amount / people
end

puts "Hello"
puts share("90", 4)
```

```text
error: undefined method `/` for String
 --> main.hsn:2:10
  |
2 |   amount / people
  |          ^
note: `amount` is a String in this call
 --> main.hsn:6:12
  |
6 | puts share("90", 4)
  |            ^^^^
```

`Hello` is not printed. Ruby and Python would have printed it, and then stopped.

You can write the types down if you want: `def share(amount : Float, people : Int)`. People do
that for methods that others use, because the error then points at the call and not inside
the method.

## Lists and blocks

Our expenses come as text, one per line. A list has methods that take a block, the part
between `{` and `}` or `do` and `end`:

```ruby
text = "12.50 lunch
3.20 coffee
48.00 train
2.80 coffee"

amounts = text.lines.map { |line| line.to_f }
puts amounts.sum
puts amounts.select { |a| a > 10 }.size

text.lines.each_with_index do |line, i|
  puts "#{i + 1}: #{line}"
end
```

```text
66.5
2
1: 12.50 lunch
2: 3.20 coffee
3: 48.00 train
4: 2.80 coffee
```

`hsn doc Array` lists what a list can do, and `hsn doc Array#select` explains one method.

## Classes

A line is an amount and a word, so let's give it a class. `@amount` in the parameters of
`initialize` stores the value in the object, and `attr_reader` makes it readable from outside:

```ruby
class Expense
  attr_reader :amount, :label

  def initialize(@amount, @label)
  end

  def large? = amount > 10

  def to_s = "#{label} for #{amount}"
end

lunch = Expense.new(12.5, "lunch")
puts lunch
puts "That is a lot" if lunch.large?
```

```text
lunch for 12.5
That is a lot
```

## When something is missing

Say we want the first expense for coffee. There may be none, and `find` then gives `nil`.
Forgetting that is one of the most common mistakes in other languages. Here it doesn't
compile:

```ruby
words = ["lunch", "coffee", "train"]
found = words.find { |w| w.start_with?("b") }
puts found.upcase
```

```text
error: undefined method `upcase` for Nil
 --> main.hsn:3:12
  |
3 | puts found.upcase
  |            ^^^^^^ the receiver is String?, so it can be nil here
note: `find` returns nil when nothing matches
 --> main.hsn:2:9
  |
2 | found = words.find { |w| w.start_with?("b") }
  |         ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
  help: check it with `if` first, or use `&.upcase`
```

`String?` means a string or nil. Once you have checked, the compiler knows it is there:

```ruby
words = ["lunch", "coffee", "train"]
found = words.find { |w| w.start_with?("b") }

if found
  puts found.upcase
else
  puts "nothing with a b"
end

puts words.find { |w| w.start_with?("c") } || "nothing with a c"
```

```text
nothing with a b
coffee
```

Things that are usually there work the other way around. `list[9]` and `hash["x"]` stop
the program if there is nothing. With a question mark, as in `list[9]?`, you get nil.

## When something goes wrong

Some lines may not be an expense. `Float("abc")` raises an exception, where `"abc".to_f` would
quietly give 0. We catch it, and say which line was wrong:

```ruby
class BadLine < StandardError
end

class Expense
  attr_reader :amount, :label

  def initialize(@amount, @label)
  end

  def self.parse(line)
    amount, label = line.split(" ", 2)
    Expense.new(Float(amount), label)
  rescue ArgumentError
    raise BadLine.new("this is not an expense: #{line}")
  end
end

["12.50 lunch", "lots of cake"].each do |line|
  puts Expense.parse(line).amount
rescue e : BadLine
  puts e.message
end
```

```text
12.5
this is not an expense: lots of cake
```

## Counting per label

A hash maps one thing to another. `Hash.new(0.0)` starts every new key at zero:

```ruby
expenses = [["lunch", 12.5], ["coffee", 3.2], ["train", 48.0], ["coffee", 2.8]]

totals = Hash(String, Float).new(0.0)
expenses.each do |label, amount|
  totals[label.to_s] += amount.to_s.to_f
end

totals.sort_by { |label, total| -total }.each do |label, total|
  puts "#{label.ljust(8)} #{"%7.2f" % total}"
end
```

```text
train      48.00
lunch      12.50
coffee      6.00
```

`Hash(String, Float)` is a type with two parts: what the keys are, and what the values are.
You only write such a type when there is nothing in the hash yet to tell the compiler.

The `to_s` calls are there because each small list holds both a text and a number. The items
of a list have one type, which is `Float | String` here, and that has no `+`. With a class for
the pair there is no such problem, as the next version shows.

## The whole program

Now make it a project, with a place for tests:

```bash
hsn new spend
cd spend
```

Remove `src/greeter.hsn` and `spec/greeter_spec.hsn`, which are only examples. This is
`src/report.hsn`:

```ruby file=src/report.hsn
class BadLine < StandardError
end

# One line of the file
class Expense
  attr_reader :amount, :label

  def initialize(@amount : Float, @label : String)
  end

  # Reads a line such as `12.50 lunch`
  def self.parse(line : String) : Expense
    amount, label = line.split(" ", 2)
    Expense.new(Float(amount), label)
  rescue ArgumentError
    raise BadLine.new("this is not an expense: #{line}")
  end
end

class Report
  attr_reader :expenses

  def initialize(text : String)
    @expenses = text.lines.reject(&:empty?).map { |line| Expense.parse(line) }
  end

  def total = expenses.sum(&:amount)

  # The labels with what was spent on them, the largest first
  def totals
    groups = expenses.group_by(&:label)
    sums = groups.map { |label, list| {label, list.sum(&:amount)} }
    sums.sort_by { |_, sum| -sum }
  end

  def to_s
    lines = totals.map { |label, sum| "#{label.ljust(10)} #{"%8.2f" % sum}" }
    lines << "#{"total".ljust(10)} #{"%8.2f" % total}"
    lines.join("\n")
  end
end
```

And this is `src/main.hsn`. `ARGV` has the words that come after the name of the program:

```ruby file=src/main.hsn
require "./report"

if ARGV.empty?
  warn "usage: spend <file>"
  exit 1
end

begin
  puts Report.new(File.read(ARGV[0]))
rescue e : BadLine | IOError
  warn e.message
  exit 1
end
```

Put some expenses in `march.txt`:

```text file=march.txt
12.50 lunch
3.20 coffee
48.00 train
2.80 coffee
```

And run it:

```bash
hsn run march.txt
```

```text
train         48.00
lunch         12.50
coffee         6.00
total         66.50
```

## Tests

Files that end in `_spec.hsn` are tests. This is `spec/report_spec.hsn`:

```ruby file=spec/report_spec.hsn
require "../src/report"

describe "Report" do
  it "adds up what has the same label" do
    report = Report.new("2 tea\n3 bread\n4 tea\n")
    expect(report.totals).to eq([{"tea", 6.0}, {"bread", 3.0}])
  end

  it "says which line is wrong" do
    expect { Report.new("2 tea\ntea 2") }.to raise_error(BadLine)
  end
end
```

`hsn test` runs them.

## Giving it to someone

```bash
hsn build --release -o spend
```

This makes one file, `spend`. It starts in a few milliseconds, and whoever gets it needs neither
Hesson nor Rust. With `--target windows` or `--target linux` you
[build it for another system](SHIPPING.md).

`hsn doc` turns the comments above your classes and methods into a page, `doc/index.html`.

## Where to go from here

- The [README](../README.md#a-tour) has a tour of the language, with what is missing from it.
- [The library](LIBRARY.md) covers files, JSON, HTTP, dates, threads and the rest.
- [Using Rust crates](BINDINGS.md) shows how to add a library from crates.io.
- [Packages](PACKAGES.md) is about sharing Hesson code between projects.
- [Coming from Ruby](RUBY.md) is for you if you have Ruby code already.
- The [examples](../examples) are complete programs, from a word counter to a small web
  framework.
