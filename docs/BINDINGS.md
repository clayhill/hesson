# Using Rust crates

```toml
[dependencies]
rusqlite = { version = "0.44", features = ["bundled"] }
```

```ruby
require "rusqlite"

db = Rusqlite::Connection.open_in_memory
db.execute("create table people (name text, age integer)")
db.execute("insert into people values (?1, ?2)", ["Ada", 36])

query = db.prepare("select name, age from people where age > ?1")
query.query_map([30]) { |row| {row.get_string(0), row.get_int("age")} }.each do |name, age|
  puts "#{name} is #{age}"
end
```

`hsn add rusqlite --features bundled` writes that line for you, with the newest version.
`require "name"` looks for a dependency in `Hesson.toml`. Files start with `./` or `../`.
`hsn bind name` prints everything a crate offers, and starts with a list of what was left
out and why.

## How Rust looks in Hesson

A crate becomes a module, `serde_json` becomes `SerdeJson`. If the crate has a type with that
name, the type takes its place, so you write `Regex.new` and `Regex::Match`. If Hesson
already has a class with the name, `Crate` is added.

| Rust | Hesson |
| --- | --- |
| `String`, `&str`, `Cow<str>`, `char`, paths | `String` |
| all integers, `f32`/`f64` | `Int`, `Float`; a number that does not fit raises `OverflowError` |
| `Duration` | `Float`, in seconds |
| `Option<T>` | `T?`; at the end of the parameters you can leave it out |
| `Result<T, E>` | `T`, or an exception with the text of the error |
| `Result<T, ()>` | `T?`; `Result<(), ()>` is a `Bool` |
| `Vec`, slices, sets, iterators | `Array`; an iterator runs to its end at once |
| `HashMap`, `BTreeMap` | `Hash` |
| `&[u8]` as a parameter | `String` |
| closures | a block |
| structs and enums | a class; public fields have `field` and `field=` |

Names are the same as in Rust, except:

- A method that reads and returns a `bool` gets a question mark, without `is_`: `is_match`
  is `match?`.
- `len` is `size`, and `iter` is `to_a`.
- `get` can also be written as `[]` if it returns an `Option`.
- `Display`, `Debug`, `Clone`, `==`, `Default` and `FromStr` are `to_s`, `inspect`, `dup`,
  `==`, `new` and `parse`. If the type has its own `new`, `Default` is `default`.
- For an enum, `Problem::TooLong(12)` is `Problem.too_long(12)`. `problem.too_long?` asks for
  the variant, and `problem.as_too_long` gives the value or nil.
- If Rust chooses by the type you expect, as in `row.get::<_, i64>(0)`, there is a method for
  each type: `get_int`, `get_float`, `get_string` and `get_bool`. With a question mark,
  `get_int?`, the value may be nil.

Rust makes some rules visible that Ruby does not have:

- **A method that uses up its object.** After `request.header("A", "b")` the old `request`
  is gone, so go on with the result. Using it again raises "this RequestBuilder was used up
  by `header`".
- **A result that points into another object.** It keeps that object alive, and the object
  cannot change in the meantime: "this Shelf is still in use by an object that was made from
  it".
- **An object that is lent to a block**, such as a row from SQLite, only works inside the
  block, and so do the results that point into it.

- **Threads.** A call to a crate lets [other threads](LIBRARY.md#threads) go on, if Rust
  allows it for the types in question and the call takes no block. An object that is not
  `Send` in Rust only works in the thread that made it: "this Local can only be used by the
  thread that made it".

## Adding to a class

Open the class again to add methods:

```ruby
require "url"

class Url
  def web? = scheme == "http" || scheme == "https"
end
```

## Writing a binding by hand

`extern def` is a method written in Rust. `{x}` passes a value and `{&x}` a reference:

```ruby
extern def hypot(x : Float, y : Float) : Float = "{x}.hypot({y})"
```

The text can span several lines. For anything longer, put the Rust in a file. It becomes a
module with the name of the file:

```ruby
require "./shapes.rs"

extern def area(w : Float, h : Float) : Float = "shapes::area({w}, {h})"
```

A type that you bind yourself has to implement `Clone`:

```ruby
extern class Horn = "std::rc::Rc<shout::Horn>"
  extern def blow : String = "{&self}.blow()"
end
```

Objects from generated bindings are a `rt::Foreign<T>`. In a template, `{self}.get()` borrows
the Rust value and `{self}.get_mut()` borrows it to change it.

If your Rust code waits for something, `rt::thread::waiting(|| ...)` around that part lets
other threads go on. The closure has to be `Send`, so it can't touch Hesson objects. Hesson
doesn't check whether a type in `extern class` may be used by several threads. They never run
at the same moment, but a type that is tied to one thread, such as a window, has to stay
there.

## How it works

1. rustdoc writes the crate's API as JSON. Stable Rust can do this with `RUSTC_BOOTSTRAP=1`,
   which the Rust project does not support, so a new Rust version may need a new `hsn`.
2. `hesson-bind` proposes one or more Rust functions for each method. A generic parameter
   gives several proposals: text, numbers, and types from the crate that fit.
3. `cargo check` compiles all of them, and the ones with an error are removed. This repeats
   until there are no errors left.
4. The result is kept in `.hesson/bind`. It is made again when the dependencies, Rust or
   `hsn` change, or the source of a crate with a `path`.

A program only gets the Rust functions that it calls.

### What keeps borrowed values safe

Rust checks borrowing while compiling, by following lifetimes. Hesson objects live as long as
something refers to them, so the generated code keeps the owners with the value and tells Rust
that the value lives forever. That is `unsafe` code, and it depends on these rules:

- The value is dropped before its owners. The owners cannot move, and stay borrowed.
- The argument a result borrows from must have been kept this way. Otherwise rustc sees that
  a local value does not live long enough, and the method is left out.
- A method is left out if it could store one borrowed argument in another object, if it asks
  for `'static`, or if it has bounds on lifetimes. For values that only pretend to live
  forever, rustc cannot judge those.
- When a block ends, the object that was lent to it stops working. Values made from it are
  dropped first, newest first.

The code is in `crates/hesson-std/src/foreign.rs` and `crates/hesson-bind`. The test crate in
`tests/crate` has a case for each rule.

## What is left out

- `async` and `unsafe` functions, raw pointers and function pointers
- Methods that need a type you would have to write, because they take a trait of their own
- Fixed-size arrays, constant parameters, and `Read` or `Write` parameters that need a stream
- Macros, constants and type aliases
- Settings that borrow, such as `ParseOptions::base_url` in `url`
- The second of two types with the same name, such as `regex::bytes::Regex`
