require "json"

class User
  include JSON::Serializable
  getter id : Int64
  getter name : String
  getter email : String
  getter active : Bool
  getter scores : Array(Int64)
end

users = Array(User).from_json(File.read(ARGV[0]))
active = users.select { |u| u.active }
puts active.sum { |u| u.scores.sum }
puts active.to_json.size
