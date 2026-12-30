require "./fetcher"
require "./page"
require "./robots"
require "./settings"

# Something wrong with a link, and where the link is
class Problem
  include JSON::Serializable
  include Comparable(Problem)

  getter page : String
  getter line : Int32
  getter target : String
  getter kind : Kind
  getter reason : String

  def initialize(@page, @line, @target, @kind, @reason)
  end

  def broken?
    !kind.moved?
  end

  # The same problem in an earlier run; the line may have changed
  def key
    "#{page} #{target} #{kind}"
  end

  def <=>(other : Problem)
    {page, line, target} <=> {other.page, other.line, other.target}
  end
end

record Crawl, pages : Int32, links : Int32, external : Int32, skipped : Int32, problems : Array(Problem), seconds : Float64 do
  def broken
    problems.select(&.broken?)
  end

  def moved
    problems.reject(&.broken?)
  end
end

# Goes through a site from its first page and checks every link it finds
class Crawler
  LOCATION = /<loc>\s*([^<]+?)\s*<\/loc>/

  @start : URI
  @robots : Robots?

  def initialize(@settings : Settings)
    @fetcher = Fetcher.new(settings)
    @start = Page.join(URI.parse(settings.start), "")
    @queue = Deque({URI, Int32}).new
    @queued = Set(String).new
    @answers = {} of String => Answer
    @pages = {} of String => Page
    @problems = [] of Problem
    @links = 0
    @external = Set(String).new
    @skipped = Set(String).new
    @checks = [] of {String, PageLink, URI, String}
  end

  # Calls the block for each page
  def run(&progress : String, Int32, Int32 ->)
    started = Time.instant
    add(@start, 0)
    add_sitemaps
    while (job = @queue.shift?) && @pages.size < @settings.max_pages
      url, depth = job
      visit(url, depth, progress)
    end
    check_fragments
    Crawl.new(@pages.size, @links, @external.size, @skipped.size, @problems.sort, started.elapsed.total_seconds)
  end

  private def visit(url, depth, progress)
    answer = answer_for(url)
    if !answer.ok?
      @problems << Problem.new(url.to_s, 0, url.to_s, :broken, answer.reason) if depth == 0
      return
    end
    # A redirect may lead to a page that was read already
    address = answer.url.without_fragment.to_s
    return if @pages.has_key?(address)

    if answer.html?
      page = Page.new(answer.url, answer.body)
      @pages[address] = page
      progress.call(address, @pages.size, @queue.size)
      page.links.each { |link| follow(page, address, link, depth) }
    elsif answer.css?
      sheet = Page.new(answer.url, "")
      Page.css_links(answer.body).each { |link| follow(sheet, address, link, depth) }
    end
  end

  private def follow(page, address, link, depth)
    @links += 1
    begin
      url = page.resolve(link)
    rescue e : URI::Error
      @problems << Problem.new(address, link.line, link.target, :invalid, e.message || "invalid address")
      return
    end
    return unless url
    return @skipped << url.to_s if @settings.ignore?(url.to_s)

    target = url.without_fragment
    inside = target.origin == @start.origin
    if !inside
      return @skipped << target.to_s unless @settings.external?
      @external << target.to_s
    elsif !allowed?(target)
      return @skipped << target.to_s
    end

    readable = link.kind.link? || link.kind.iframe? || link.kind.stylesheet?
    answer = answer_for(target, inside && readable)
    if !answer.ok?
      report(address, link, url, :broken, answer.reason)
      return
    end
    report(address, link, url, :moved, "moved to #{answer.url}") if answer.moved?
    return unless inside && readable

    @checks << {address, link, url, answer.url.without_fragment.to_s} if @settings.fragments? && url.fragment
    add(answer.url.without_fragment, depth + 1) if answer.url.origin == @start.origin
  end

  private def report(address, link, url, kind : Kind, reason)
    @problems << Problem.new(address, link.line, url.to_s, kind, reason)
  end

  private def add(url, depth)
    return if depth > @settings.depth
    @queue << {url, depth} if @queued.add?(url.to_s)
  end

  private def answer_for(url, whole = true)
    @answers[url.to_s] ||= whole ? @fetcher.get(url) : @fetcher.probe(url)
  end

  # The anchor can be on a page that is read later, so this comes last
  private def check_fragments
    @checks.each do |address, link, url, target|
      page = @pages[target]?
      name = url.fragment
      next if page.nil? || name.nil? || name.empty? || name == "top" || name.starts_with?(":~:")
      next if page.anchors.includes?(name) || page.anchors.includes?(URI.decode(name))
      report(address, link, url, :anchor, "no element with id #{name}")
    end
  end

  private def allowed?(url)
    return true unless @settings.robots?
    robots.allowed?(url.request_target)
  end

  private def robots
    @robots ||= begin
      answer = @fetcher.get(@start.resolve("/robots.txt"))
      Robots.new(Fetcher::AGENT, answer.ok? ? answer.body : "")
    end
  end

  # Pages in the sitemap count as one step away from the start
  private def add_sitemaps
    return unless @settings.robots?
    sitemaps = robots.sitemaps.dup
    seen = sitemaps.to_set
    while address = sitemaps.shift?
      answer = @fetcher.get(Page.join(@start, address))
      next unless answer.ok?
      answer.body.scan(LOCATION) do |groups|
        url = Page.join(@start, HTML.unescape(groups[1]))
        next if url.origin != @start.origin
        if url.path.ends_with?(".xml")
          sitemaps << url.to_s if seen.add?(url.to_s)
        elsif allowed?(url)
          add(url.without_fragment, 1)
        end
      end
    end
  end
end
