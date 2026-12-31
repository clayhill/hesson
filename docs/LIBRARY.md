# JSON, regular expressions, HTTP and options

These come with `hsn`, so there is nothing to add to `Hesson.toml`, and they also work in a
single file. Regular expressions are always there. The others need a `require`. A program
that doesn't use them doesn't contain them either.

The first build with one of these takes a while, because Rust compiles the crates under it.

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

It uses the crate `ureq`. There is no server, and a request blocks the whole program until
threads arrive (step 11 of the [roadmap](ROADMAP.md)).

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

## Your own crates

If `Hesson.toml` lists a crate called `json`, `http` or `optparse`, `require` takes that one.
For anything else there are [crate bindings](BINDINGS.md).
