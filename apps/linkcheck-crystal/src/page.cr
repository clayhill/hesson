require "uri"
require "./html"

enum Kind
  # Where a link comes from
  Link
  Stylesheet
  Resource
  Image
  Script
  Iframe
  Audio
  Video
  Embed
  Track
  Form
  Style
  # What is wrong with it
  Broken
  Moved
  Anchor
  Invalid

  def to_s : String
    super.downcase
  end

  def to_s(io : IO)
    io << to_s
  end
end

# A link as it is written on a page
record PageLink, target : String, kind : Kind, line : Int32

class URI
  def origin
    "#{scheme}://#{host}:#{port || (scheme == "https" ? 443 : 80)}"
  end

  def web?
    scheme.in?("http", "https")
  end

  def without_fragment
    dup.tap(&.fragment = nil)
  end
end

# The links and anchors on one page
class Page
  CSS_URL         = /url\(\s*(?:"([^"]*)"|'([^']*)'|([^"')\s]+))\s*\)/
  IGNORED_SCHEMES = ["mailto:", "tel:", "javascript:", "data:", "sms:", "blob:"]

  getter links = [] of PageLink
  getter anchors = Set(String).new

  def initialize(url : URI, html : String)
    @base = url
    HtmlScanner.tags(html).each { |tag| read(tag) }
  end

  # The full address of a link, or nil if there is nothing to check
  def resolve(link)
    target = link.target.strip
    return nil if IGNORED_SCHEMES.any? { |s| target.downcase.starts_with?(s) }
    url = Page.join(@base, target)
    url.web? ? url : nil
  end

  # `URI` keeps spaces and accents as they are, which servers do not accept
  def self.join(base, target)
    url = base.resolve(target)
    raise URI::Error.new("invalid host") if url.host.try(&.includes?(' '))
    url.path = "/" if url.path.empty?
    url.path = URI.encode_path(URI.decode(url.path)) unless url.path.ascii_only? && !url.path.includes?(' ')
    url
  end

  # Addresses in a style sheet
  def self.css_links(css)
    found = [] of PageLink
    css.each_line.with_index(1) do |text, line|
      text.scan(CSS_URL) do |groups|
        target = groups[1]? || groups[2]? || groups[3]?
        found << PageLink.new(target, :style, line) if target
      end
    end
    found
  end

  private def read(tag)
    if id = tag["id"]
      @anchors << id
    end

    case tag.name
    when "a", "area"
      add(tag, "href", :link)
      if name = tag["name"]
        @anchors << name
      end
    when "base"
      if href = tag["href"]
        @base = Page.join(@base, href)
      end
    when "link"
      add(tag, "href", stylesheet?(tag) ? Kind::Stylesheet : Kind::Resource) unless hint?(tag)
    when "img", "source"
      add(tag, "src", :image)
      add_srcset(tag)
    when "script", "iframe", "audio", "video", "embed", "track"
      add(tag, "src", Kind.parse(tag.name))
    when "form"
      add(tag, "action", :form) if (tag["method"] || "get").downcase == "get"
    end

    if style = tag["style"]
      Page.css_links(style).each { |l| @links << PageLink.new(l.target, l.kind, tag.line) }
    end
  end

  private def add(tag, attribute, kind : Kind)
    target = tag[attribute]
    @links << PageLink.new(target, kind, tag.line) if target
  end

  # `srcset="small.png 1x, large.png 2x"`
  private def add_srcset(tag)
    srcset = tag["srcset"]
    return unless srcset
    srcset.split(",").each do |part|
      target = part.split.first?
      @links << PageLink.new(target, :image, tag.line) if target
    end
  end

  private def rel(tag)
    (tag["rel"] || "").downcase.split
  end

  private def stylesheet?(tag)
    rel(tag).includes?("stylesheet")
  end

  # These name a server, not a page
  private def hint?(tag)
    rel(tag).any?(&.in?("preconnect", "dns-prefetch"))
  end
end
