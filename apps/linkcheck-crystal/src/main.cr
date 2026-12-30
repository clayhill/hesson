require "option_parser"
require "./crawler"
require "./report"
require "./settings"
require "./store"

BANNER = "Finds broken links on a website

Usage: linkcheck [options] <address>
       linkcheck history [address]
       linkcheck show <run>

Options:"

class App
  def initialize
    @settings = Settings.new
    @help = false
  end

  def run(args)
    words = args.dup
    parser = options
    parser.parse(words)
    if @help
      puts parser
      return 0
    end

    case words.first?
    when "history" then history(words[1]?)
    when "show"    then show(words[1]?)
    else
      @settings.start = words.first if words.any?
      raise OptionParser::Exception.new("which address? For example: linkcheck https://example.com") if @settings.start.empty?
      check
    end
  end

  private def options
    OptionParser.new do |parser|
      parser.banner = BANNER
      parser.on("-c FILE", "--config FILE", "Read settings from a JSON file") { |v| @settings.load(v) }
      parser.on("-d N", "--depth N", "Links to follow from the first page (10)") { |v| @settings.depth = v.to_i }
      parser.on("-m N", "--max-pages N", "Stop after this many pages (1000)") { |v| @settings.max_pages = v.to_i }
      parser.on("-i PATTERN", "--ignore PATTERN", "Skip addresses that match; can be repeated") { |v| @settings.add_ignore(v) }
      parser.on("-t SECONDS", "--timeout SECONDS", "How long to wait for an answer (10)") { |v| @settings.timeout = v.to_f }
      parser.on("-r N", "--retries N", "Extra tries after a failure (1)") { |v| @settings.retries = v.to_i }
      parser.on("-w SECONDS", "--delay SECONDS", "Wait between requests to one server (0)") { |v| @settings.delay = v.to_f }
      parser.on("-f NAME", "--format NAME", "text, json, csv or html") { |v| @settings.format = v }
      parser.on("-o FILE", "--output FILE", "Write the report to a file") { |v| @settings.output = v }
      parser.on("-b FILE", "--database FILE", "Where to remember runs (linkcheck.db)") { |v| @settings.database = v }
      parser.on("-n", "--only-changes", "Report only problems that are new") { @settings.only_changes = true }
      parser.on("--no-external", "Do not check other websites") { @settings.external = false }
      parser.on("--no-fragments", "Do not check #anchors") { @settings.fragments = false }
      parser.on("--no-robots", "Ignore robots.txt") { @settings.robots = false }
      parser.on("-v", "--verbose", "Show each page while checking") { @settings.verbose = true }
      parser.on("-h", "--help", "Show this help") { @help = true }
    end
  end

  private def check
    store = Store.new(@settings.database)
    crawl = Crawler.new(@settings).run do |page, count, waiting|
      STDERR.puts "#{count} done, #{waiting} waiting: #{page}" if @settings.verbose?
    end
    changes = store.save(@settings.start, crawl)
    report = Report.for(@settings.format, @settings.start, crawl, changes, @settings.only_changes?)
    if output = @settings.output
      File.write(output, "#{report}\n")
      puts "#{report.summary}; see #{output}"
    else
      puts report
    end
    failures = @settings.only_changes? ? changes.added.select(&.broken?) : crawl.broken
    failures.empty? ? 0 : 1
  end

  private def history(start)
    runs = Store.new(@settings.database).runs(start)
    if runs.empty?
      puts "No runs yet"
      return 0
    end
    if @settings.format == "json"
      puts runs.to_json
    else
      runs.each do |r|
        puts "#{r.id.to_s.rjust(4)}  #{ago(r.time).ljust(15)}  #{plural(r.pages, "page").rjust(10)}  #{r.broken.to_s.rjust(4)} broken  #{r.start}"
      end
    end
    0
  end

  private def show(id)
    raise OptionParser::Exception.new("which run? See linkcheck history") unless id
    store = Store.new(@settings.database)
    run = store.run(id.to_i)
    raise OptionParser::Exception.new("there is no run #{id}") unless run
    problems = store.problems(run.id)
    problems.group_by(&.page).each do |page, list|
      puts page
      list.each { |p| puts "  line #{p.line}: #{p.target}, #{p.reason}" }
    end
    puts "#{plural(run.pages, "page")}, #{plural(run.links, "link")}, #{run.broken} broken, #{ago(run.time)}"
    0
  end

  private def ago(time)
    seconds = Time.utc.to_unix - time
    {"day" => 86_400, "hour" => 3600, "minute" => 60}.each do |unit, size|
      return "#{plural(seconds // size, unit)} ago" if seconds >= size
    end
    "just now"
  end
end

begin
  exit App.new.run(ARGV)
rescue e
  STDERR.puts "linkcheck: #{e.message}"
  exit 2
end
