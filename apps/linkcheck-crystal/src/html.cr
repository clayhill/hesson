require "html"

# Reads the tags of an HTML page. It is forgiving, as browsers are.
record Tag, name : String, attributes : Hash(String, String), line : Int32 do
  def [](attribute)
    attributes[attribute]?
  end
end

class HtmlScanner
  VERBATIM = ["script", "style", "textarea", "title"]

  def initialize(html : String)
    @chars = html.chars
    @pos = 0
    @line = 1
  end

  def self.tags(html)
    new(html).tags
  end

  def tags
    found = [] of Tag
    until done?
      if peek != '<'
        advance
      elsif at?("<!--")
        skip_past("-->")
      elsif peek(1).ascii_letter?
        tag = read_tag
        found << tag
        skip_to("</#{tag.name}") if VERBATIM.includes?(tag.name)
      else
        advance
      end
    end
    found
  end

  private def done?
    @pos >= @chars.size
  end

  private def peek(ahead = 0)
    @chars[@pos + ahead]? || '\0'
  end

  private def advance
    char = peek
    @line += 1 if char == '\n'
    @pos += 1
    char
  end

  private def at?(text)
    text.each_char_with_index { |c, i| return false if peek(i).downcase != c }
    true
  end

  private def skip_to(text)
    until done? || at?(text)
      advance
    end
  end

  private def skip_past(text)
    skip_to(text)
    text.size.times { advance }
  end

  private def read_tag
    line = @line
    advance
    name = read_name
    attributes = {} of String => String
    loop do
      skip_space
      break if done? || peek == '>'
      if peek == '/'
        advance
        next
      end
      key = read_name
      if key.empty?
        advance
        next
      end
      value = read_value
      # The first one counts when an attribute is repeated
      attributes[key] = value unless attributes.has_key?(key)
    end
    advance
    Tag.new(name, attributes, line)
  end

  private def read_name
    take_until { |c| c.ascii_whitespace? || c.in?('/', '>', '=') }.downcase
  end

  private def read_value
    skip_space
    return "" if peek != '='
    advance
    skip_space
    quote = peek
    if quote.in?('"', '\'')
      advance
      value = take_until { |c| c == quote }
      advance
    else
      value = take_until { |c| c.ascii_whitespace? || c == '>' }
    end
    HTML.unescape(value)
  end

  private def take_until(&)
    from = @pos
    until done? || yield(peek)
      advance
    end
    @chars[from...@pos].join
  end

  private def skip_space
    while peek.ascii_whitespace?
      advance
    end
  end
end
