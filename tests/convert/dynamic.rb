require_relative "lib/helper"
require 'yaml'
$debug = true
def run(cmd)
  eval(cmd)
end
def handle(name)
  x = send("do_#{name}")
  x + 1
end
list = []
list.each { |x| puts x.foo }
puts run("1")
puts handle("a")
buf = ""
def fill(b)
  b << "x"
end
fill(buf)
v = YAML.load("a: 1")
puts v["a"]
puts [1, 2].cycle
puts "ok"
