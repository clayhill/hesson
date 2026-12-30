# The rules of a robots.txt file for one program
record RobotRule, pattern : String, allow : Bool do
  # `*` stands for any text, and `$` at the end for the end of the path
  def matches?(path)
    anchored = pattern.ends_with?("$")
    parts = pattern.rchop("$").split("*")
    return false unless path.starts_with?(parts.first)

    rest = path.lchop(parts.first)
    parts.skip(1).each do |part|
      at = rest.index(part)
      return false unless at
      rest = rest[(at + part.size)..]
    end
    !anchored || rest.empty? || pattern.ends_with?("*$")
  end
end

class Robots
  getter rules : Array(RobotRule)
  getter sitemaps = [] of String
  getter delay = 0.0

  def initialize(agent, text = "")
    groups = parse(text)
    name = agent.downcase
    mine = groups.keys.select { |key| key != "*" && name.includes?(key) }.max_by?(&.size)
    @rules = groups[mine || "*"]? || [] of RobotRule
  end

  # The longest matching rule counts; when two are as long, `Allow` wins
  def allowed?(path)
    best = rules.select(&.matches?(path)).max_by? { |r| {r.pattern.size, r.allow ? 1 : 0} }
    best ? best.allow : true
  end

  private def parse(text)
    groups = Hash(String, Array(RobotRule)).new { |hash, key| hash[key] = [] of RobotRule }
    agents = [] of String
    in_rules = false
    text.each_line do |line|
      key, _, value = line.split("#", 2).first.partition(":")
      key = key.strip.downcase
      value = value.strip
      case key
      when "user-agent"
        agents = [] of String if in_rules
        in_rules = false
        agents << value.downcase
      when "allow", "disallow"
        in_rules = true
        next if value.empty?
        rule = RobotRule.new(value, key == "allow")
        agents.each { |a| groups[a] << rule }
      when "crawl-delay"
        in_rules = true
        @delay = value.to_f? || 0.0 if agents.includes?("*")
      when "sitemap"
        @sitemaps << value
      end
    end
    groups
  end
end
