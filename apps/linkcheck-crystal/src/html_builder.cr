require "html"

# Writes HTML. Any tag in TAGS is a method: `page.p "text", class: "note"`
class HtmlBuilder
  TAGS = %w[html head title meta style body h1 h2 p ul li a b code small table thead tbody tr th td span]

  def initialize
    @source = String::Builder.new("<!doctype html>\n")
  end

  def source
    @source.to_s
  end

  macro method_missing(call)
    {% raise "HTML has no <#{call.name}> tag" unless TAGS.includes?(call.name.stringify) %}
    @source << "<{{call.name.id}}"
    {% for arg in call.named_args || [] of Nil %}
      attribute({{arg.name.stringify}}, {{arg.value}})
    {% end %}
    @source << '>'
    {% for text in call.args %}
      @source << HTML.escape({{text}}.to_s)
    {% end %}
    {% if call.block %}
      {{call.block.body}}
    {% end %}
    {% unless call.name == "meta" %}
      @source << "</{{call.name.id}}>"
    {% end %}
  end

  # Not in the macro itself: Crystal 1.22 cannot parse a quote character there
  def attribute(name, value)
    @source << ' ' << name << "=\"" << HTML.escape(value.to_s) << '"'
  end

  def raw(text)
    @source << text
  end
end
