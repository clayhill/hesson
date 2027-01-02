class Tree
  def initialize(@left : Tree?, @right : Tree?)
  end

  def count : Int32
    n = 1
    if (l = @left)
      n += l.count
    end
    if (r = @right)
      n += r.count
    end
    n
  end
end

def build(depth) : Tree
  return Tree.new(nil, nil) if depth == 0
  Tree.new(build(depth - 1), build(depth - 1))
end

depth = ARGV[0].to_i
long = build(depth)
total = 0
40.times { total += build(depth - 4).count }
puts total + long.count
