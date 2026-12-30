require "csv"
require "./html_builder"
require "./store"

def plural(count, word)
  count == 1 ? "1 #{word}" : "#{count} #{word}s"
end

abstract class Report
  getter start : String
  getter crawl : Crawl
  getter changes : Changes
  getter? only_changes : Bool

  def initialize(@start, @crawl, @changes, @only_changes)
  end

  def self.for(format, start, crawl, changes, only_changes)
    case format
    when "json" then JsonReport.new(start, crawl, changes, only_changes)
    when "csv"  then CsvReport.new(start, crawl, changes, only_changes)
    when "html" then HtmlReport.new(start, crawl, changes, only_changes)
    else             TextReport.new(start, crawl, changes, only_changes)
    end
  end

  abstract def to_s(io : IO)

  # What the report lists
  def shown
    only_changes? ? changes.added : crawl.problems
  end

  def by_page
    shown.group_by(&.page)
  end

  def new?(problem)
    !changes.first? && changes.added.any? { |p| p.key == problem.key }
  end

  def summary
    parts = [plural(crawl.pages, "page"), plural(crawl.links, "link"), "#{crawl.broken.size} broken"]
    parts << "#{crawl.moved.size} moved" if crawl.moved.any?
    parts << "#{crawl.skipped} skipped" if crawl.skipped > 0
    parts.join(", ")
  end
end

class TextReport < Report
  def to_s(io : IO)
    by_page.each do |page, problems|
      io.puts page
      problems.each do |p|
        mark = p.broken? ? "x" : "-"
        place = p.line > 0 ? "line #{p.line}" : "start"
        io.puts "  #{mark} #{place.ljust(9)} #{p.target}"
        io.puts "    #{"".ljust(9)} #{p.reason}#{" (new)" if new?(p)}"
      end
      io.puts
    end
    unless changes.fixed.empty?
      io.puts "Fixed since the previous run:"
      changes.fixed.each { |p| io.puts "  + #{p.target} on #{p.page}" }
      io.puts
    end
    io << summary << " in " << crawl.seconds.round(1) << " s"
  end
end

class JsonReport < Report
  def to_s(io : IO)
    {
      start:    start,
      pages:    crawl.pages,
      links:    crawl.links,
      external: crawl.external,
      skipped:  crawl.skipped,
      seconds:  crawl.seconds.round(3),
      problems: shown,
      new:      changes.first? ? [] of Problem : changes.added,
      fixed:    changes.fixed,
    }.to_json(io)
  end
end

class CsvReport < Report
  def to_s(io : IO)
    io << CSV.build { |csv|
      csv.row "page", "line", "target", "kind", "reason", "new"
      shown.each { |p| csv.row p.page, p.line, p.target, p.kind.to_s, p.reason, new?(p) }
    }.chomp
  end
end

class HtmlReport < Report
  STYLE = "body{font:16px/1.5 system-ui;max-width:60rem;margin:3rem auto;padding:0 1rem}table{border-collapse:collapse;width:100%}td,th{text-align:left;padding:.4rem;border-bottom:1px solid #ddd;overflow-wrap:anywhere}.moved{color:#777}"

  def to_s(io : IO)
    page = HtmlBuilder.new
    page.html(lang: "en") do
      page.head do
        page.meta(charset: "utf-8")
        page.title "Links on #{start}"
        page.style { page.raw(STYLE) }
      end
      page.body do
        page.h1 "Links on #{start}"
        page.p summary
        by_page.each { |address, problems| section(page, address, problems) }
        fixed(page) unless changes.fixed.empty?
      end
    end
    io << page.source
  end

  private def section(page, address, problems)
    page.h2 { page.a address, href: address }
    page.table do
      page.tr do
        ["Line", "Link", "Problem"].each { |title| page.th title }
      end
      problems.each do |p|
        page.tr(class: p.kind) do
          page.td p.line
          page.td { page.a p.target, href: p.target }
          page.td do
            page.span p.reason
            page.b " new" if new?(p)
          end
        end
      end
    end
  end

  private def fixed(page)
    page.h2 "Fixed since the previous run"
    page.ul do
      changes.fixed.each { |p| page.li "#{p.target} on #{p.page}" }
    end
  end
end
