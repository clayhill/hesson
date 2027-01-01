#!/usr/bin/env ruby

require 'set'
require "json"

=begin
Reads a log
and counts.
=end
class LogStats
  PATTERN = /^(\w+)\s+\[(\d+)\] (.*)$/o

  attr_reader :counts

  def initialize
    @counts = Hash.new(0)
    @seen = Set.new
    @out = ""
  end

  def add(line)
    if line =~ PATTERN
      @counts[$1] += 1
    end
    if line =~ /(\d+)ms/ && $1.to_i > 10
      @seen << "slow #{$1}"
    end
    case line
    when /^ERROR (.*)/
      @seen.add($1)
    when /skip/ then return
    end
  end

  def report
    @out << "Counts:" << "\n"
    @counts.sort_by { |k, v| -v }.each do |k, v|
      @out << format("%-8s %d\n", k, v)
    end
    s = String.new
    s << "seen "
    s.concat(@seen.size.to_s)
    s.upcase!
    @out << s
    @out
  end

  def fill(buf)
    buf << "x"
  end
  define_method(:total) { @counts.values.sum }
  define_method :twice do |n|
    n * 2
  end
end

if __FILE__ == $0
  stats = LogStats.new
  $stdout.sync = true
  text = <<EOS
INFO  [1] started
ERROR [2] took 30ms
EOS
  text.each_line { |l| stats.add(l.chomp) }
  puts stats.report
  puts stats.total, stats.twice(4)
  puts "a-b_c".gsub(/[-_](\w)/) { $1.upcase }
  puts({ "a": 1, "b c": 2 }.to_json)
  puts stats.send(:total)
  c = ?x
  $stderr.puts "done" if c == "y"
  puts 5.is_a?(Integer)
end
