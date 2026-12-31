"""Writes a program of about as many lines as asked, to measure how `hsn` copes with size.

    python3 tests/scale/generate.py 10000 /tmp/large
    hsn run /tmp/large/main.hsn

It consists of files of some 150 lines that call each other.
"""
import os
import sys


def module(i):
    p, q = max(i - 1, 0), i // 2
    return f'''class Item{i}
  attr_reader :name, :price, :tags
  attr_accessor :stock, :note

  def initialize(@name, @price, @tags = [] of String)
    @stock = 0
    @note = nil
  end

  def add(n)
    raise ArgumentError.new("cannot add #{{n}}") if n < 0
    @stock += n
    self
  end

  def value = @price * @stock

  def label
    text = "#{{@name}} (#{{@stock}})"
    text += ": #{{@note}}" if @note
    text
  end

  def cheap?(limit = 10) = @price < limit

  def <=>(other) = @price <=> other.price
end

class Store{i}
  include Enumerable

  attr_reader :items, :log

  def initialize(@city)
    @items = []
    @log = {{}}
  end

  def each
    @items.each {{ |i| yield i }}
  end

  def <<(item)
    @items << item
    @log[item.name] = item.stock
    self
  end

  def total = @items.sum {{ |i| i.value }}

  def find_item(name) = @items.find {{ |i| i.name == name }}

  def by_tag
    groups = {{}}
    @items.each do |i|
      i.tags.each {{ |t| (groups[t] ||= []) << i.name }}
    end
    groups
  end

  def report
    lines = @items.sort_by {{ |i| i.name }}.map do |i|
      "#{{i.label.ljust(20)}} #{{i.value}}"
    end
    lines << "Total in #{{@city}}: #{{total}}"
    lines.join("\\n")
  end

  def restock(min)
    count = 0
    @items.each do |i|
      while i.stock < min
        i.add(1)
        count += 1
      end
    end
    count
  end
end

module Tools{i}
  def self.parse(line)
    name, price, *tags = line.split(",")
    Item{i}.new(name, price.to_i, tags)
  rescue e : ArgumentError
    puts "skipped #{{line}}: #{{e.message}}"
    nil
  end

  def self.grade(n)
    case n
    when 0 then "none"
    when 1..9 then "few"
    else "many"
    end
  end

  def self.load(text)
    store = Store{i}.new("City {i}")
    text.lines.each do |l|
      item = parse(l)
      store << item.add(l.size) if item
    end
    store
  end
end

class Shape{i}
  attr_reader :name
  def initialize(@name)
  end
  def area = 0.0
  def describe = "#{{@name}} of #{{area.round(1)}}"
end

class Circle{i} < Shape{i}
  def initialize(@r)
    super("circle")
  end
  def area = 3.14 * @r * @r
end

class Square{i} < Shape{i}
  def initialize(@side)
    super("square")
  end
  def area = @side * @side
end

def lookup{i}(key)
  options = {{name: "opt{i}", size: {i}, wide: true}}
  options[:extra] = nil if key == :extra
  options.key?(key) ? options[key] : nil
end

def mixed{i}(flag)
  row = [1, 2]
  row << "three" if flag
  row.map {{ |x| x.is_a?(Int) ? x : x.size }}.sum
end

def run{i}(depth)
  shapes = [Circle{i}.new(1.5), Square{i}.new(2.0)]
  puts shapes.map(&:describe).join(", ") if depth > 5
  note = lookup{i}(:name)
  puts note if depth > 7
  store = Tools{i}.load("tea,{i % 7 + 1},hot,drink\\ncake,5,sweet\\nmilk,2")
  store.restock(3)
  first = store.find_item("tea")
  first.note = Tools{i}.grade(first.stock) if first
  sum = mixed{i}(depth > 0) + store.total + store.by_tag.size + store.select {{ |i| i.cheap?(4) }}.size
  sum += store.report.size
  sum += run{p}(depth - 1) + Tools{q}.grade(depth).size if depth > 0 && {i} > 0
  sum
end
'''

lines, folder = int(sys.argv[1]), sys.argv[2]
count = max(1, round(lines / len(module(1).splitlines())))
os.makedirs(folder)
for i in range(count):
    with open(f"{folder}/m{i}.hsn", "w") as f:
        f.write(module(i))
with open(f"{folder}/main.hsn", "w") as f:
    f.writelines(f'require "./m{i}"\n' for i in range(count))
    f.write("sum = 0\n")
    f.writelines(f"sum += run{i}(1)\n" for i in range(count))
    f.write("puts sum\n")
print(f"{count} files, {count * len(module(1).splitlines())} lines")
