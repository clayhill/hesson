there = Channel(Int32).new(1)
back = Channel(Int32).new(1)
n = ARGV[0].to_i
spawn do
  n.times { back.send(there.receive + 1) }
end
x = 0
n.times do
  there.send(x)
  x = back.receive
end
puts x
