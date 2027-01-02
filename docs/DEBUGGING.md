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

## The debugger

`hsn debug` runs a program step by step:

```
$ hsn debug stock.hsn
At stock.hsn:17
  16 |
> 17 | order(Stock.new, %w[pen ink])
(debug) b Stock#take
It will stop at stock.hsn:7
(debug) c
Breakpoint at stock.hsn:7 in Stock#take
  6 |   def take(name)
> 7 |     @items[name] -= 1
  8 |   end
(debug) v
name = "pen"
@items = {"pen" => 2}
```

| Command | What it does |
| --- | --- |
| `s` | go to the next statement, also in a method that is called |
| `n` | go to the next statement in this method, or in a block that belongs to it |
| `fin` | go on until this method returns |
| `c` | go on until a breakpoint |
| `b 12`, `b shop.hsn:12`, `b Shop#add` | set a breakpoint; `b` lists them and `d 1` removes the first |
| `v` | show all variables, and `p name` or just `name` shows one |
| `w` | show the calls that led here |
| `l` | show more of the code |
| `q` | stop the program |

Enter does the last command again. What comes after the file name goes to the program, as with
`hsn run`.

You can also write `debugger` in the program. It stops at the statement after it, and does
nothing when the program does not run in the debugger.

Neovim and Helix can set breakpoints and step through the program in their own windows;
[EDITORS.md](EDITORS.md#debugging) has the settings.

What it cannot do:

- Work out an expression such as `items.size * 2`, or stop only when a condition is true.
  `debugger if items.size > 3` in the program does the latter.
- Show the variables of a method further up in the calls.
- Stop where an exception is raised. Put a breakpoint on the line that the stack trace gives.
- Stop in a method that nothing calls, because Hesson leaves it out.
- Debug a Ruby extension, or an optimised program.

## Where the time goes

`hsn profile` runs the optimised program and then shows which methods and lines took the time:

```
$ hsn profile life.hsn
0.57 s of processor time, in 453 samples

   self   total  method
  75.3%   79.5%  Grid#around
  20.3%   20.3%  words
   4.2%    4.2%  Grid#alive?
   0.2%  100.0%  main program
   0.0%   79.5%  Grid#step

   time  line
  62.8%  life.hsn:12           n += 1 if (dx != 0 || dy != 0) && alive?(x + dx, y + dy)
  20.3%  life.hsn:28           n.times { |i| count["w#{i * 7919 % 5000}"] += 1 }
   9.7%  life.hsn:11           [-1, 0, 1].each do |dx|

   time  in the library, called from those lines
  32.1%  freeing objects
   8.8%  string::from
```

"Self" is the time in the method itself, together with what it uses from the library. "Total"
also has the other methods of your program that it calls. In this example `around` makes three
small lists for every cell, and a third of the time goes to freeing them again. Writing the
loops with `upto` avoids that.

The list goes to standard error, so `hsn profile life.hsn > cells.txt` keeps the output of the
program separate. With `-o life.html`, before the name of the program, you get a flame graph to
open in a browser. `-o` with any other name writes one line per list of calls, in the format
that most tools for flame graphs read.

Ctrl-C ends the program and shows the profile up to there, which is useful for one that never
ends by itself.

Only time on the processor counts, so waiting for the network or a `sleep` does not show. The
optimiser merges small methods into others and moves code around, so a line can get some time
that belongs to its neighbour. Less than a few percent says little.

`hsn profile` works on macOS and Linux. It does not show how much memory each method uses.
