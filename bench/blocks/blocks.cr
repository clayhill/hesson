numbers = (1_i64..1000_i64).to_a
total = 0_i64
ARGV[0].to_i.times do |i|
  total += numbers.map { |n| n * 3 + i }.select { |n| n % 2 == 0 }.reject { |n| n % 5 == 0 }.sum
end
puts total
