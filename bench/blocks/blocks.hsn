numbers = (1..1000).to_a
total = 0
ARGV[0].to_i.times do |i|
  total += numbers.map { |n| n * 3 + i }.select { |n| n % 2 == 0 }.reject { |n| n % 5 == 0 }.sum
end
puts total
