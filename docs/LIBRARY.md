# The library

All of this comes with `hsn`, so there is nothing to add to `Hesson.toml`, and it also works
in a single file. Texts, lists, numbers, regular expressions, files, programs, times and
[threads](#threads) are always there, and [memory](#memory) takes care of itself. This guide
shows the main parts. For a list of every class and method, run `hsn doc --library`, or ask for one with `hsn doc Array` or `hsn doc String#center`.

Some libraries need a `require`:

| | |
|---|---|
| `json`, `csv` | [JSON](#json) and [CSV](#csv) |
| `http` | [HTTP requests](#http) |
| `date` | [Days without a time](#dates-and-times) |
| `optparse`, `logger` | [Command-line options](#command-line-options) and [log messages](#logging) |
| `fileutils`, `open3` | More for [files](#files-and-directories) and [other programs](#other-programs) |

A program that doesn't use a library doesn't contain it either. The first build with regular
expressions, JSON or HTTP takes a while, because Rust compiles the crates under them.

## Regular expressions

```ruby
if m = "released 2026-12-30".match(/(?<year>\d{4})-(?<month>\d\d)/)
  puts m[0], m["year"], m[:month]
end
puts "2 apples, 3 pears".scan(/\d+/).sum { |n| n.to_i }
puts "john smith".gsub(/\b\w/) { |c| c.upcase }

case "42"
when /^\d+$/ then puts "a number"
when /^\w+$/ then puts "a word"
end
```

This prints `2026-12`, `2026`, `12`, `5`, `John Smith` and `a number`.

- `String` has `match`, `match?`, `=~`, `!~`, `scan`, `sub`, `gsub`, `split`, `index`,
  `start_with?`, `partition` and `text[/pattern/]`. `matches` gives every `MatchData`.
- `/.../` and `%r{...}` accept `i`, `m` and `x`, and `#{...}` in between. `Regexp.new`,
  `Regexp.escape` and `Regexp.union` make one from text.
- A mistake in a literal is a compile error.
- `m[1]` raises if the group did not take part in the match, and `m[1]?` gives nil.
- There is no `$1` or `$~`. Keep the match in a variable.
- Look-around (`(?=...)`) and backreferences (`\1` inside a pattern) don't exist. In return,
  no pattern can take exponential time.

It uses the crate `regex`. Patterns mean what they mean in Ruby: `^` and `$` match at every
line, and `\d`, `\w` and `\s` are ASCII only.

## JSON

```ruby
require "json"

data = JSON.parse(%q({"name": "Ada", "tags": ["math"], "born": {"year": 1815}}))
puts data["name"]
puts data["born"]["year"].as_i + 36
puts data["tags"].map { |t| t.as_s.upcase }.join(", ")
puts data.dig("died", "year").inspect

puts({name: "Bo", scores: [1, 2.5], email: nil}.to_json)
```

`JSON.parse` returns a `JSON::Value`. `as_s`, `as_i`, `as_f`, `as_bool`, `as_a` and `as_h`
give the value in it and raise if it is something else; `as_s?` and the others give nil. You
can compare a value directly: `data["name"] == "Ada"`.

Most values have `to_json`. `JSON.pretty_generate` adds line breaks. Numbers in one list have
one type in Hesson, which is why the `1` above became `1.0`.

To read JSON into your own classes, write the types down:

```ruby
require "json"

class Author
  include JSON::Serializable
  getter name : String
end

class Book
  include JSON::Serializable
  getter title : String
  getter pages : Int?
  getter tags : Array(String) = [] of String
  getter author : Author
end

book = Book.from_json(%q({"title": "Emma", "author": {"name": "Jane Austen"}}))
puts "#{book.title} by #{book.author.name}"
puts book.to_json
```

A missing key gives nil for a `T?`, or the default if there is one. Otherwise you get a
`JSON::ParserError` that names the key. A class with an `initialize` of its own works too; the types may be
there instead. `json.as(Array(Book))` does the same for a value you have already parsed.

## HTTP

```ruby
require "http"

answer = HTTP.get("https://example.org/search", params: {q: "a b", page: 2}, headers: {"Accept" => "text/html"})
puts answer.status, answer["content-type"], answer.body if answer.ok?

HTTP.post("https://example.org/books", json: {title: "Emma"})
HTTP.post("https://example.org/login", form: {name: "ann"})

github = HTTP::Client.new("https://api.github.com", headers: {"User-Agent" => "demo"}, timeout: 5.0)
puts github.get("/zen").body
```

- There are `get`, `head`, `post`, `put`, `patch` and `delete`. All take `params:`,
  `headers:`, `json:`, `form:`, `body:` and `timeout:`.
- An answer such as 404 raises nothing; look at `ok?` or `status`. Without an answer you
  get an `HTTP::Error`, or an `HTTP::TimeoutError`, which is one too.
- `json` parses the body and `save(path)` writes it to a file.
- It follows up to 10 redirects and waits 30 seconds at most. An `HTTP::Client` can change
  that with `redirects:`, `timeout:` and `max_body:`, and keeps its connections open.

It uses the crate `ureq`. There is no server. To make several requests at once, use
[threads](#threads).

## Command-line options

```ruby
require "optparse"

times = 1
loud = false

parser = OptionParser.new do |opts|
  opts.banner = "Usage: greet [options] name"
  opts.on("-t", "--times N", Integer, "how often") { |n| times = n }
  opts.on("-l", "--[no-]loud", "in capitals") { |on| loud = on }
end

begin
  names = parser.parse!
rescue e : OptionParser::ParseError
  abort "greet: #{e.message}"
end

text = "Hello, #{names.join(" and ")}!"
times.times { puts loud ? text.upcase : text }
```

```
$ greet -lt2 Ann Bob
HELLO, ANN AND BOB!
HELLO, ANN AND BOB!
$ greet --tims
greet: invalid option: --tims (did you mean --times?)
```

It follows Ruby's `OptionParser`. The type after the option (`Integer`, `Float` or `Array`)
decides what the block gets, and a list of texts limits the choice. `[FILE]` makes the value
optional, and then the block gets nil without one. `-h` and `--help` print the options and end
the program.

## Files and directories

```ruby
require "fileutils"

FileUtils.mkdir_p "out/reports"
File.write "out/notes.txt", "one\ntwo\n"
File.open("out/notes.txt", "a") { |f| f.puts "three" }
File.foreach("out/notes.txt") { |line| puts line.capitalize }

puts Dir.glob("out/**/*.txt").inspect
puts File.join("out", "a.tar.gz"), File.basename("out/notes.txt", ".*"), File.extname("notes.txt")
puts File.size("out/notes.txt")
FileUtils.rm_rf "out"
```

- `File` has `read`, `write`, `lines`, `foreach`, `open`, `exist?`, `file?`, `directory?`,
  `size`, `mtime`, `rename`, `delete`, `join`, `basename`, `dirname`, `extname` and
  `expand_path`.
- A file opens with `"r"`, `"w"` or `"a"`. With a block it closes by itself. Files that are
  still open at the end of the program are written too.
- `each_line`, `foreach` and `lines` leave the line breaks out, and `gets` keeps them, as in
  Ruby.
- `Dir` has `glob`, `[]`, `children`, `exist?`, `mkdir`, `pwd`, `chdir`, `tmpdir` and
  `mktmpdir`. What `glob` finds is sorted.
- `FileUtils` has `mkdir_p`, `cp`, `cp_r`, `mv`, `rm`, `rm_f`, `rm_r`, `rm_rf` and `touch`. All of
  them take a list as well.
- `STDIN`, `STDOUT` and `STDERR` are files.
- A mistake raises an `IOError` with the path in it. Ruby has a class for each kind, such as
  `Errno::ENOENT`.
- Files have to be UTF-8 text.

## Other programs

```ruby
require "open3"

branch = `echo main`.chomp
puts branch
puts system("test", "-d", "/")

out, errors, status = Open3.capture3("sort", stdin_data: "b\na\n")
puts out, status.success?

puts ENV["HOME"] == Dir.home, ENV["NO_SUCH_THING"]?.inspect, ENV.fetch("COLOR", "red")
```

- One text goes to the shell. With arguments, as in `system("rm", name)`, no shell is
  involved, so a name with spaces or a `;` in it does no harm.
- `system` gives true or false, or nil if there is no such program.
- `Open3` has `capture2`, `capture2e` and `capture3`. They and `system` take `chdir:` and `env:`.
- There is no `$?`. Use `Open3` if you need the exit status.
- `ENV["X"]` raises if there is no such variable, like a hash in Hesson, and `ENV["X"]?` gives nil.

## Dates and times

```ruby
require "date"

meeting = Time.parse("2026-12-31 14:30 UTC")
puts meeting.strftime("%A %-d %B, %H:%M")
puts meeting + 90 * 60
puts meeting.localtime("+05:30").iso8601

birthday = Date.new(1990, 2, 28)
puts birthday.strftime("%a %d %b %Y"), birthday >> 1, Date.new(1990, 3, 1) - birthday
puts Date.parse("Dec 31, 2026").cweek, Date.strptime("03/04/2026", "%d/%m/%Y")
puts Date.new(2026, 1, 31).upto(Date.new(2026, 2, 2)).map(&:to_s).inspect
```

- `Time` is always there. It counts in nanoseconds and has a clock: that of the computer, UTC,
  or one with a fixed offset.
- `strftime` has the letters that Ruby has. One that does not exist raises an error.
- `Time.parse` and `Date.parse` read the usual ways to write a time. They refuse `03/04/2026`, since
  that is April in one country and March in another. `strptime` reads it, and anything else.
- A time does not change: `utc` and `localtime` return a new one.
- `Date - Date` is a whole number of days. `date >> 1` is a month later, `date.step(last, months: 1)`
  goes through the months, and `date.upto(last)` through the days.
- To measure how long something takes, use `Process.clock_gettime(Process::CLOCK_MONOTONIC)`.
- Time zones by name are missing. Set `ENV["TZ"]` to change the local one, on macOS and Linux.

## CSV

```ruby
require "csv"

text = "name,city\nAnn,\"New York, NY\"\nBo,Gent\n"
CSV.parse(text, headers: true).each { |row| puts "#{row["name"]} lives in #{row["city"]}" }
puts CSV.parse(text)[1].inspect

report = CSV.generate do |csv|
  csv << ["name", "points"]
  csv << ["Ann", 12]
end
puts report
```

- `CSV.read` and `CSV.foreach` take a path. `foreach` reads row by row, for files that are too large
  to read at once. `CSV.open(path)` writes.
- With `headers: true`, `row["name"]` raises if there is no such column.
- All fields are texts, so convert them with `to_i` or `to_f`. An empty field is `""`, where Ruby
  gives nil.
- `col_sep: ";"` changes the separator.

## Logging

```ruby
require "logger"

log = Logger.new(STDOUT, level: :info)
log.info "ready"
log.debug { "this text is not even made" }
log.formatter = ->(severity : String, time : Time, name : String?, text : String) { "#{severity} #{text}\n" }
log.warn "nearly full"
```

`Logger.new("app.log")` adds to a file. The lines look like those of Ruby. A log file is never
split or removed; use `logrotate` or something like it.

## Threads

A `Thread` runs its block next to the rest of the program. `value` waits for the result:

```ruby
def fetch(name)
  sleep 0.1
  "page #{name}"
end

threads = %w[a b c].map { |name| Thread.new { fetch(name) } }
p threads.map { |t| t.value }
```

This takes 0.1 seconds, and not 0.3. Threads share all objects but take turns: another one
goes on when this one waits for the network, a program, a whole file, a crate, `sleep` or
another thread. Nothing else interrupts it, so `count += 1` is safe. A long calculation keeps
the others waiting, unless it calls `Thread.pass` now and then.

- An exception in the block is raised by `value` and `join`. If nobody is waiting for the
  thread at that moment, it is also printed; `thread.report_on_exception = false` stops that.
- `join(0.5)` gives nil if the thread takes longer than that.
- The program ends when the main thread does, also if others are still busy.

A `Queue` passes work on. This does ten jobs with three threads:

```ruby
jobs = Queue(Int).new
done = [] of Int
workers = 3.times.map { Thread.new { jobs.each { |n| done << n * n } } }

10.times { |n| jobs << n }
jobs.close
workers.each { |w| w.join }
p done.sort
```

`pop` waits for an item, and raises a `ClosedQueueError` when the queue is closed and empty.
`pop?` gives nil then, and `pop?(0.5)` also when nothing comes in time. `Queue(Int).new(100)`
makes `<<` wait while there are 100 items in it.

You need a `Mutex` only for several steps that wait in between:

```ruby
lock = Mutex.new
lock.synchronize do
  text = File.read("count.txt")
  File.write("count.txt", (text.to_i + 1).to_s)
end
```

There is a `ConditionVariable` too. If all threads wait for each other, the main thread gets
a `ThreadError`.

### Parallel

`Thread` helps with waiting. For calculating, `Parallel` uses all cores of the processor:

```ruby
def prime?(n) = n > 1 && (2..Math.sqrt(n).to_i).none? { |d| n % d == 0 }

p Parallel.map(1..20_000) { |n| prime?(n) }.count(true)
```

The results are in the order of the items. `Parallel.each` gives nothing back, and
`workers: 4` sets how many run at once. If an item fails, you get the exception of the first
one.

The block works on copies, also of the variables, constants and objects it uses. Changing an
outside variable in it is a compile error, because the change would be lost. If it calls a
method that changes a constant or a class variable, only the copy changes. Files, threads,
stored blocks and objects from crates cannot be copied, so the block can't use them.

[CONCURRENCY.md](CONCURRENCY.md) explains the choices behind this and what copying costs.

## Memory

An object is freed as soon as nothing uses it any more. Objects that refer to each other, such
as a parent and its children, are found by a search that runs when there are many new ones.
You don't have to do anything for either.

`GC.start` searches now, and returns how many objects it freed. `GC.disable` and `GC.enable`
turn the automatic search off and on, for a part of the program that cannot wait. `GC.stat` has
numbers:

```ruby
p GC.stat   # {count: 0, objects: 0, freed: 0}
```

`objects` only counts those that could be part of a circle.

A `WeakRef` refers to an object without keeping it. That is useful for a cache, or to see
whether something is still in use:

```ruby
list = [1, 2]
ref = WeakRef.new(list)
p ref.value    # [1, 2]
list = [3]
p ref.value    # nil
```

`value` is nil once the object is gone. `weak_property` makes an instance variable like that,
with a reader and a writer:

```ruby
class Page
  weak_property site : Site
end

class Site
  attr_reader :pages
  def initialize
    @pages = [] of Page
  end
  def <<(page : Page)
    page.site = self
    @pages << page
  end
end

site = Site.new
site << Page.new
p site.pages[0].site.nil?   # false
```

Objects from a crate cannot be in a `WeakRef`, and a circle that goes through one is not found.

## Your own crates

If `Hesson.toml` lists a crate with the name of a library, such as `csv`, `require` takes that one.
For anything else there are [crate bindings](BINDINGS.md).
