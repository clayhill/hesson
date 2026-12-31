# Threads and async

Step 2 of the [roadmap](ROADMAP.md): decide how a Hesson program does several things at
once. Building it is step 11. Nothing described here works yet.

## The decision

1. **`Thread`, as in Ruby.** Threads share all objects. They are threads of the operating
   system, but one runs Hesson code at a time. A thread gives up its turn while it waits:
   for the network, a file, `sleep`, a `Queue` or another thread.
2. **`Parallel` for heavy computing.** It uses all processor cores. What goes in and what
   comes out is copied, so nothing is shared.
3. **No `async` and `await`.** Methods look the same whether they wait or not. A call to an
   async crate blocks its thread until the result is there, and other threads go on.
4. **Objects keep their ordinary reference counts.** Programs without threads pay nothing.

```ruby
threads = urls.map { |url| Thread.new { fetch(url) } }
pages = threads.map { |t| t.value }

totals = Parallel.map(files) { |file| count_words(file) }
```

## Why

**Sharing everything between running threads costs too much.** It needs atomic reference
counts and a lock on every object and list. I tried only the first half, atomic counts, on
an Apple M6:

| | Ordinary counts | Atomic counts |
| --- | --- | --- |
| Building and walking trees | 90 ms | 92 ms |
| Grouping and sorting strings | 33 ms | 38 ms |
| Sorting and filtering objects | 42 ms | 88 ms |
| Copying references in a loop | 503 ms | 605 ms |

Every program would pay that, with or without threads, and locks would come on top. Two
threads changing the same object would still give surprising results.

**Taking turns is enough for waiting.** A prototype in Rust made 20 requests of 50 ms each
to a local server. One by one took 1.07 s. With 20 threads that shared ordinary objects and
took turns it was 0.06 s.

**Lightweight tasks, like Crystal's fibers, do not fit Rust's crates.** Most crates that
Hesson can use easily wait by blocking the thread, `ureq` and `rusqlite` among them. A fiber
that calls one would stop all the others. With real threads those crates work as they are.
The price is memory: thousands of threads are fine, hundreds of thousands are not.

**`async` would split the language in two.** Methods that wait could only be called from
other such methods, and Ruby programmers do not know that rule.

## How it stays safe

A thread hands over its turn only at a call that can wait, never in the middle of ordinary
Hesson code. So `count += 1` and `list << item` need no lock, and `x = @total` followed by
`@total = x + 1` is safe as long as nothing in between waits.

While a crate runs without the turn, other threads may use the same objects. The runtime
runs such a call in a closure that Rust requires to be `Send`. If the call touches
something that is not safe to use from two threads, the generated code does not compile.
The prototype confirmed that Rust refuses a call that touches an `Rc`.

This gives rules for the crate bindings of step 3:

- A binding gives up the turn when every crate type it uses is `Sync`, or `Send` if the
  call changes it. Rustdoc's data says which types are.
- Text, lists and other Hesson values are converted before the turn is given up, and
  results are converted after it is back.
- A crate's object that is in use by one thread makes another thread wait, not fail.
- A type that is not `Send` stays on the thread that made it. Using it elsewhere raises
  an error.
- With only one thread, all this is a single check per call.

## Rules for programs

- `thread.value` waits and returns the result of the block. If the block raised, the
  exception is raised there.
- When the main program ends, the other threads stop, as in Ruby.
- `Queue` passes work between threads and `Mutex` protects several steps that wait in
  between.
- If every thread waits for another one, the program stops with an error that says so.
- A thread that computes for a long time without waiting keeps the others waiting.
  `Thread.pass` gives up the turn by hand. Ruby switches by itself every 0.1 s; Hesson
  does not, because then any line could be interrupted.
- What `Parallel` copies must be data. A block that uses a crate's object, or a stored
  block, is a compile error there.

## Still to find out in step 11

- Whether copying large data for `Parallel` takes so long that it needs an exception for
  text and other things that never change.
- How to run async crates that expect their own runtime, such as those built on `tokio`.
