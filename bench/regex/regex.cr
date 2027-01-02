text = File.read(ARGV[0])
puts text.scan(/\b[a-z]+ing\b/).size
puts text.scan(/[\w.]+@[\w.]+\.\w+/).size
puts text.gsub(/(\w+)@(\w+)/, "\\2 at \\1").size
