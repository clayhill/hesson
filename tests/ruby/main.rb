# Uses the two extensions. Prints only what is wrong, because Ruby versions print values differently.
require "stringio"
require "timeout"
old, $stdout = $stdout, StringIO.new
require "./more"
LOADED, $stdout = $stdout.string, old
require "./fast"

$count = 0
def same(want, got)
  $count += 1
  puts "line #{caller(1, 1).first[/:(\d+)/, 1]}: expected #{want.inspect}, got #{got.inspect}" unless want == got
end

def raises(kind, message = "")
  yield
  same kind, nil
rescue Exception => e
  same [kind, true], [e.class, e.message.include?(message) || e.message]
end

def printed
  old, $stdout = $stdout, StringIO.new
  yield
  $stdout.string
ensure
  $stdout = old
end

# Arguments and results
same "loading\n", LOADED
same "Hello, Ann!", Fast.greet("Ann")
same "Hello, Bo?", Fast.greet("Bo", "?")
same "Hello, Cy.", Fast.greet(mark: ".", name: "Cy")
same({ "a" => 2, "bb" => 1 }, Fast.count("a bb a cccc"))
same({ "b" => 1 }, Fast.count("aaaa b", limit: 1))
same 0.0, Fast.sum
same 3.5, Fast.sum(1, 2.5)
same [1, 2, 0], More.opts(1)
same [1, 5, 0], More.opts(1, 5)
same [1, 2, 7], More.opts(1, 2, 3, 4)
same [1, "é", nil], [1, "é", nil].map { |x| Fast.either(x) }
same "é", Fast.either("é".encode("ISO-8859-1"))
same ["x", 1], Fast.swap([1, "x"])
same [1, 2, 3], Fast.span(1..3)
same [1, 2], Fast.span(1...3)
same 2**62, More.big
same({ a: [["x", 1.0], ["y", nil]] }, More.nested({ a: [["x", 1], ["y", nil]] }))
same({ "a" => 1 }, More.json('{"a": 1}'))
same 5000, More.deep(5000)
same [1, 2], [More.log("a"), More.log("b")]

# What does not fit
raises(ArgumentError, "wrong number of arguments for Fast.greet (given 0, expected 1..2)") { Fast.greet }
raises(ArgumentError, "(given 3, expected 1..2)") { Fast.greet("a", "b", "c") }
raises(ArgumentError, "`text` of Fast.count is not valid UTF-8") { Fast.count("\xff") }
raises(TypeError, "`name` of Fast.greet has to be a String, not 1 (Integer)") { Fast.greet(1) }
raises(TypeError, "`mark` of Fast.greet has to be a String, not Hash") { Fast.greet("a", mrk: 1) }
raises(TypeError, "has to be an Integer or a String or nil, not 1.5 (Float)") { Fast.either(1.5) }
raises(TypeError, "has to be an Array of 2, not an Array of 1") { Fast.swap([1]) }
raises(TypeError, '`xs` of Fast.pick has to contain an Integer, not "a" (String)') { Fast.pick([1, "a"]) { true } }
raises(RangeError, "does not fit in 64 bits") { Fast.fib(2**70) }
raises(NoMethodError) { Fast.untyped(1) }
raises(NoMethodError) { More.made }
raises(NoMethodError) { More.hidden(1) }

# Exceptions
raises(Fast::TooLong, "abcdefgh is too long") { Fast.check("abcdefgh") }
raises(ZeroDivisionError, "divided by 0") { Fast.check("abc") }
raises(RuntimeError, "boom") { More.boom }
raises(StandardError, "EOF") { More.json("{") }
same StandardError, Fast::TooLong.superclass
begin
  Fast.check("abc")
rescue => e
  same [true, true], [e.backtrace[0].include?("fast.hsn:20:in"), e.backtrace.find { |l| !l.include?("fast.hsn") }.include?("main.rb")]
end

# Blocks
seen = []
Fast.each_word("x y") { |w, i| seen << [w, i] }
same [["x", 0], ["y", 1]], seen
same seen, Fast.each_word("x y").to_a
same [2, 3], Fast.pick([1, 2, 3]) { |x| x > 1 }
same [1], Fast.pick([1]) { :something }
same "x", Fast.each_word("x y") { |w, _| break w }
same 9, catch(:found) { Fast.each_word("x y") { throw :found, 9 } }
raises(LocalJumpError, "Fast.pick needs a block") { Fast.pick([1]) }
raises(KeyError, "from ruby") { Fast.pick([1]) { raise KeyError, "from ruby" } }
same "cleaned\n", printed { raises(IOError, "x") { More.cleanup { raise IOError, "x" } } }
same "cleaned\n", printed { same 5, More.cleanup { break 5 } }
raises(ThreadError, "a block of Ruby cannot run in a thread of Hesson") { More.later { } }
same "said :hi\n", printed { Fast.say(:hi) }

# Objects
c = Fast::Circle.new(2)
s = Fast::Shape.new("s", "n")
same [12.0, "circle", nil, "n"], [c.area, c.name, c.note, s.note]
same [Fast::Circle, Fast::Shape, Comparable], Fast::Circle.ancestors.first(3)
same [true, "s"], [c > s, [c, s].min.name]
same [true, Fast::Circle], [c.bigger(s).equal?(c), s.bigger(c).class]
s.note = "new"
same "new", s.note
raises(TypeError, "`value` of Fast::Shape#note= has to be a String or nil") { s.note = 5 }
raises(TypeError, "`other` of Fast::Shape#bigger has to be a Fast::Shape, not 3") { c.bigger(3) }
raises(ArgumentError, "Fast::Shape.new (given 0, expected 1..2)") { Fast::Shape.new }
a = Fast::Point.new(3)
same [true, false, true, 5], [a + a == Fast::Point.new(6), a == 3, a != 3, a[2]]
same [true, 5, [0, 1, 2, 3, 4]], [a.move(2).equal?(a), a.x, a.each.to_a]
raises(NoMethodError) { a.secret }
class Seven < Fast::Point
  def initialize
    super(7)
  end
end
class Broken < Fast::Point
  def initialize
  end
end
same 7, Seven.new.x
raises(TypeError, "never initialized") { Broken.new.x }
raises(TypeError, "never initialized") { Fast::Point.allocate.x }
pets = More.animals
same [Dog, Animal], pets.map(&:class)
same %w[dog cat], More.names(pets)
raises(TypeError, "has to contain an Animal, not 1") { More.names([Dog.new, 1]) }
raises(TypeError, "has to be an Integer or a Dog, not Animal") { More.either(Animal.new("x")) }
raises(TypeError, "has to be a String, not Dog") { Fast.greet(Dog.new) }
same [[1, 2, 3], [0, 1], 2], [Counter.new(3).map { |x| x + 1 }, Counter.new(3).first(2), Counter.new(2).size]

# Threads of both languages
same [1, 4, 9, 16, 25], More.squares(5)
same [2, 4, 6, 8], More.split(4)
same 4950, More.queue(100)
start = Time.now
5.times.map { Thread.new { Fast.wait(0.2) } }.each(&:value)
same true, Time.now - start < 0.8
n = 0
other = Thread.new { loop { n += 1; sleep 0.002 } }
Fast.wait(0.2)
other.kill
same true, n > 5
start = Time.now
raises(Timeout::Error) { Timeout.timeout(0.05) { Fast.wait(20) } }
t = Thread.new { Fast.wait(20) }
sleep 0.05
t.kill.join
same true, Time.now - start < 5
8.times.map { Thread.new { 100.times { More.queue(3); Fast.fib(5); More.log("z"); Fast.pick([1, 2]) { |x| x > 1 } } } }.each(&:join)
same 803, More.log("end")

# The garbage collector
GC.stress = true
10.times { Fast::Point.new(1); Fast.count("a b c"); Fast.pick([1, 2]) { true } }
GC.stress = false
20_000.times { Fast::Point.new(1) + a }
GC.start
same 5, a.x

if Process.respond_to?(:fork)
  Process.wait(fork { exit!(Fast.greet("child") == "Hello, child!" ? 0 : 1) })
  same 0, $?.exitstatus
end
puts "#{$count} checks"
More.quit
