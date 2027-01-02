class Shape
end

class Square < Shape
  def initialize(side)
    @side = side
  end
  def area = @side * @side
  def grow(n) = @side += n
end

class Rect < Shape
  def initialize(width, height)
    @width = width
    @height = height
  end
  def area = @width * @height
  def grow(n) = @width += n
end

class Triangle < Shape
  def initialize(base, height)
    @base = base
    @height = height
  end
  def area = @base * @height / 2
  def grow(n) = @height += n
end

shapes = Array.new(3000) do |i|
  case i * 7 % 3
  when 0 then Square.new(i % 10)
  when 1 then Rect.new(i % 10, i % 7)
  else        Triangle.new(i % 9, i % 11)
  end
end
total = 0
ARGV[0].to_i.times do |i|
  shapes.each do |s|
    s.grow(1) if i % 100 == 0
    total += s.area
  end
end
puts total
