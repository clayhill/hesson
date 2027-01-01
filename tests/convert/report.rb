require 'json'
require 'date'
require 'optparse'

options = { top: 3, verbose: false }
OptionParser.new do |o|
  o.banner = "Usage: report.rb [options]"
  o.on("-n", "--top N", Integer, "how many") { |n| options[:top] = n }
  o.on("-v", "--verbose") { options[:verbose] = true }
end.parse!

module Report
  Row = Struct.new(:name, :date, :total)
  class << self
    def load(text)
      JSON.parse(text).map do |h|
        Row.new(h["name"], Date.parse(h["date"]), h["items"].sum { |i| i["price"] * i["n"] })
      end
    end
  end
  def self.render(rows, limit:)
    rows.sort_by { |r| -r.total }.take(limit).each do |r|
      puts "%-6s %s %6d" % [r.name, r.date.strftime("%d/%m"), r.total]
    end
  end
end

src = <<-JSON
  [{"name": "ann", "date": "2024-02-29", "items": [{"price": 3, "n": 2}, {"price": 10, "n": 1}]},
   {"name": "bob", "date": "2024-03-01", "items": []}]
JSON
Report.render(Report.load(src), limit: options[:top])
puts "done" if options[:verbose]
