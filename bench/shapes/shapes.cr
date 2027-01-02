abstract class Shape
  abstract def area
  abstract def grow(n)
end

class Square < Shape
  def initialize(@side : Int64)
  end
  def area
    @side * @side
  end
  def grow(n)
    @side += n
  end
end

class Rect < Shape
  def initialize(@width : Int64, @height : Int64)
  end
  def area
    @width * @height
  end
  def grow(n)
    @width += n
  end
end

class Triangle < Shape
  def initialize(@base : Int64, @height : Int64)
  end
  def area
    @base * @height // 2
  end
  def grow(n)
    @height += n
  end
end

shapes = Array(Shape).new(3000) do |i|
  case i * 7 % 3
  when 0 then Square.new(i.to_i64 % 10)
  when 1 then Rect.new(i.to_i64 % 10, i.to_i64 % 7)
  else        Triangle.new(i.to_i64 % 9, i.to_i64 % 11)
  end
end
total = 0_i64
ARGV[0].to_i.times do |i|
  shapes.each do |s|
    s.grow(1) if i % 100 == 0
    total += s.area
  end
end
puts total
