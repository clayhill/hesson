require "json"

class SettingsError < Exception
end

# What to check and how. Values come from the defaults, then the settings file,
# then the command line.
class Settings
  FORMATS = ["text", "json", "csv", "html"]

  property start = ""
  property database = "linkcheck.db"
  property output : String? = nil
  property? external = true
  property? fragments = true
  property? robots = true
  property? only_changes = false
  property? verbose = false
  getter depth = 10
  getter max_pages = 1000
  getter retries = 1
  getter timeout = 10.0
  getter delay = 0.0
  getter format = "text"
  getter ignore = [] of Regex

  # Whole numbers, with the lowest value that makes sense
  {% for name, low in {depth: 0, max_pages: 1, retries: 0} %}
    def {{name.id}}=(value : Int32)
      raise SettingsError.new("{{name.id}} must be at least {{low}}, not #{value}") if value < {{low}}
      @{{name.id}} = value
    end
  {% end %}

  def timeout=(seconds : Float64)
    raise SettingsError.new("timeout must be more than 0") if seconds <= 0
    @timeout = seconds
  end

  def delay=(seconds : Float64)
    raise SettingsError.new("delay cannot be negative") if seconds < 0
    @delay = seconds
  end

  def format=(name : String)
    raise SettingsError.new("unknown format #{name}; use #{FORMATS.join(", ")}") unless FORMATS.includes?(name)
    @format = name
  end

  def add_ignore(pattern)
    @ignore << Regex.new(pattern)
  rescue e : ArgumentError
    raise SettingsError.new("bad pattern #{pattern}: #{e.message}")
  end

  def ignore?(url)
    ignore.any?(&.matches?(url))
  end

  def load(path)
    JSON.parse(File.read(path)).as_h.each { |key, value| set(key, value) }
  rescue e : SettingsError
    raise SettingsError.new("#{path}: #{e.message}")
  end

  private def set(key, value)
    case key
    when "start"        then self.start = text(key, value)
    when "database"     then self.database = text(key, value)
    when "output"       then self.output = text(key, value)
    when "format"       then self.format = text(key, value)
    when "depth"        then self.depth = whole(key, value)
    when "max_pages"    then self.max_pages = whole(key, value)
    when "retries"      then self.retries = whole(key, value)
    when "timeout"      then self.timeout = number(key, value)
    when "delay"        then self.delay = number(key, value)
    when "external"     then self.external = flag(key, value)
    when "fragments"    then self.fragments = flag(key, value)
    when "robots"       then self.robots = flag(key, value)
    when "only_changes" then self.only_changes = flag(key, value)
    when "ignore"
      items = value.as_a? || wrong(key, "a list of patterns", value)
      items.each { |item| add_ignore(text(key, item)) }
    else
      raise SettingsError.new("unknown setting #{key}")
    end
  end

  private def text(key, value)
    value.as_s? || wrong(key, "text", value)
  end

  private def whole(key, value)
    value.as_i? || wrong(key, "a whole number", value)
  end

  private def number(key, value)
    value.as_f? || value.as_i?.try(&.to_f) || wrong(key, "a number", value)
  end

  private def flag(key, value)
    flag = value.as_bool?
    flag.nil? ? wrong(key, "true or false", value) : flag
  end

  private def wrong(key, wanted, value) : NoReturn
    raise SettingsError.new("#{key} must be #{wanted}, not #{value.to_json}")
  end
end
