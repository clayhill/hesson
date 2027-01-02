counts = Hash(String, Int32).new(0)
File.each_line(ARGV[0]) do |line|
  line.downcase.split.each { |w| counts[w] += 1 }
end
counts.to_a.sort_by { |w, n| {-n, w} }.first(5).each { |w, n| puts "#{w} #{n}" }
