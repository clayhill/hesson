#!/usr/bin/env ruby
# Counts words, the way everybody's first Ruby script does
STOP = %w(the a of and).freeze
text = DATA.read
counts = Hash.new { |h, k| h[k] = 0 }
text.downcase.scan(/[a-z']+/) do |w|
  next if STOP.include?(w)
  counts[w] += 1
end
top = counts.sort_by { |w, n| [-n, w] }.first(5)
width = top.map { |w, _| w.length }.max
top.each do |word, n|
  puts "#{word.ljust(width)} #{'#' * n} #{n}"
end
buf = ''
top.each_with_index do |(w, n), i|
  buf << "#{i}:" << w.capitalize << (i == top.size - 1 ? '' : ',')
end
puts buf
puts counts.values.reduce(0) { |a, e| a + e }
printf("%d unique, %.1f%% used once\n", counts.size, 100.0 * counts.count { |_, n| n == 1 } / counts.size)
__END__
The quick brown fox jumps over the lazy dog. The dog
sleeps, and the fox jumps again. A fox of foxes.
