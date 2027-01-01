require 'time'
class InsufficientFunds < StandardError
  attr_reader :needed
  def initialize(needed)
    @needed = needed
    super("need #{'%.2f' % needed} more")
  end
end

Transaction = Struct.new(:kind, :amount, :note) do
  def to_s
    sign = kind == :deposit ? "+" : "-"
    "#{sign}#{format('%8.2f', amount)}  #{note}"
  end
end

class Account
  include Comparable
  attr_reader :owner, :balance, :history
  @@count = 0

  def self.count
    @@count
  end

  def initialize(owner, balance = 0.0)
    @owner, @balance = owner, balance
    @history = []
    @@count += 1
  end

  def deposit(amount, note: "deposit")
    raise ArgumentError, "amount must be positive" unless amount > 0
    @balance += amount
    @history << Transaction.new(:deposit, amount, note)
    self
  end

  def withdraw(amount, note: "withdrawal")
    raise InsufficientFunds.new(amount - @balance) if amount > @balance
    @balance -= amount
    @history << Transaction.new(:withdraw, amount, note)
    self
  end

  def <=>(other)
    balance <=> other.balance
  end

  def each_line
    return enum_for(:each_line) unless block_given?
    @history.each_with_index { |t, i| yield "#{i + 1}. #{t}" }
  end
end

a = Account.new("Ann", 100.0)
b = Account.new("Bob")
a.deposit(50.0).withdraw(30.0, note: "rent")
b.deposit(20.0, note: "gift")
begin
  b.withdraw(100.0)
rescue InsufficientFunds => e
  puts "Bob: #{e.message} (#{e.needed})"
rescue ArgumentError
  puts "never"
end
begin
  a.deposit(-1.0)
rescue => e
  puts "#{e.class}: #{e.message}"
end
a.each_line { |l| puts l }
puts [a, b].max.owner, Account.count, a > b
puts a.history.map(&:amount).inject(:+)
puts a.history.group_by(&:kind).map { |k, v| "#{k}=#{v.size}" }.sort.join(", ")
