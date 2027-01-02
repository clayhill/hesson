# Finding out what a program does

## Stack traces

An exception that nobody rescues ends the program, and shows the lines that led to it:

```ruby
class Stock
  def initialize
    @items = {"pen" => 2}
  end

  def take(name)
    @items[name] -= 1
  end
end

def order(stock, names)
  names.each_slice(1) do |group|
    stock.take(group.first)
  end
end

order(Stock.new, %w[pen ink])
```

```
Unhandled exception: key not found: "ink" (KeyError)
  at stock.hsn:7 in Stock#take
  at stock.hsn:13 in block in order
  at stock.hsn:12 in order
  at stock.hsn:17
```

A method that calls itself is on one line, with the number of times. When more than 41 lines
are left, the middle is skipped.

A program can also ask for the lines itself:

- `e.backtrace` is a list of strings as Ruby writes them, or nil for an exception that was
  never raised.
- `e.full_message` is the message, the class and the backtrace in one string.
- `caller` gives the lines that led to the current method.

Lines of the library are left out. The first line you see is the one in your own code that
called it.

### In a program you give away

`hsn build --release` keeps the line numbers, so a trace is as good as in a debug build. Two
things are different:

- On a Mac they are not in the program itself but next to it, in the build directory. On
  another Mac, or after `hsn` has built the program again, only the first line is shown.
- `--strip` leaves them out to make the program smaller. Then you also get only the first line.

Raising and rescuing an exception takes 30 to 100 µs, and about a third of that is for the
backtrace. It is fine for errors, but in a loop that runs a million times, use `to_i?`, `fetch`
with a default, or another method that does not raise.
