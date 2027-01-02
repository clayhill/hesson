counts = Hash.new(0)
File.foreach(ARGV[0]) do |line|
  line.downcase.split.each { |w| counts[w] += 1 }
end
counts.sort_by { |w, n| [-n, w] }.first(5).each { |w, n| puts "#{w} #{n}" }
