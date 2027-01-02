class Person
  getter name, age

  def initialize(@name : String, @age : Int64)
  end
end

seed = 42_i64
people = Array(Person).new(ARGV[0].to_i) do
  seed = (seed * 1103515245 + 12345) % 2147483648
  Person.new("p#{seed % 1000003}", seed // 65536 % 90)
end
byage = people.sort_by { |p| p.age }
byname = people.sort { |a, b| a.name <=> b.name }
puts byage.first.age, byage.last.age, byname.first.name, byname.last.name
