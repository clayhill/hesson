there = Queue.new
back = Queue.new
n = ARGV[0].to_i
worker = Thread.new do
  n.times { back << there.pop + 1 }
end
x = 0
n.times do
  there << x
  x = back.pop
end
worker.join
puts x
