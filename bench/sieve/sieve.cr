n = ARGV[0].to_i
prime = Array.new(n + 1, true)
i = 2
while i * i <= n
  if prime[i]
    j = i * i
    while j <= n
      prime[j] = false
      j += i
    end
  end
  i += 1
end
puts (2..n).count { |k| prime[k] }
