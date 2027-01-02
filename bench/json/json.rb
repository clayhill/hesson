require "json"

users = JSON.parse(File.read(ARGV[0]))
active = users.select { |u| u["active"] }
puts active.sum { |u| u["scores"].sum }
puts active.to_json.size
