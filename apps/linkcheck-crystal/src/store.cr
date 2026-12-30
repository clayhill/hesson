require "./crawler"
require "./sqlite"

class Run
  include JSON::Serializable

  getter id : Int64
  getter start : String
  getter time : Int64
  getter pages : Int32
  getter links : Int32
  getter broken : Int32

  def initialize(@id, @start, @time, @pages, @links, @broken)
  end
end

# How the problems differ from the previous run of the same site
class Changes
  getter added : Array(Problem)
  getter fixed : Array(Problem)
  getter remaining : Array(Problem)
  getter previous : Run?

  def initialize(before : Array(Problem), now : Array(Problem), @previous)
    old = before.to_h { |p| {p.key, p} }
    new = now.to_h { |p| {p.key, p} }
    @added = now.reject { |p| old.has_key?(p.key) }
    @remaining = now.select { |p| old.has_key?(p.key) }
    @fixed = before.reject { |p| new.has_key?(p.key) }
  end

  def first?
    previous.nil?
  end
end

# Remembers earlier runs in a SQLite database
class Store
  KEEP = 50

  SCHEMA = [
    "CREATE TABLE IF NOT EXISTS runs (id INTEGER PRIMARY KEY, start TEXT NOT NULL, time INTEGER NOT NULL, pages INTEGER NOT NULL, links INTEGER NOT NULL, broken INTEGER NOT NULL)",
    "CREATE TABLE IF NOT EXISTS problems (run INTEGER NOT NULL REFERENCES runs(id), page TEXT NOT NULL, line INTEGER NOT NULL, target TEXT NOT NULL, kind TEXT NOT NULL, reason TEXT NOT NULL)",
    "CREATE INDEX IF NOT EXISTS problems_run ON problems (run)",
  ]

  def initialize(path)
    @db = Database.new(path)
    SCHEMA.each { |sql| @db.execute(sql) }
  end

  # Saves a crawl and compares it with the previous one
  def save(start, crawl)
    previous = runs(start).first?
    before = previous ? problems(previous.id) : [] of Problem
    @db.transaction do
      @db.execute("INSERT INTO runs (start, time, pages, links, broken) VALUES (?, ?, ?, ?, ?)", row(start, Time.utc.to_unix, crawl.pages, crawl.links, crawl.broken.size))
      id = @db.last_id
      crawl.problems.each do |p|
        @db.execute("INSERT INTO problems VALUES (?, ?, ?, ?, ?, ?)", row(id, p.page, p.line, p.target, p.kind, p.reason))
      end
    end
    forget_old_runs(start)
    Changes.new(before, crawl.problems, previous)
  end

  # Newest first
  def runs(start = nil)
    where = start ? "WHERE start = ?" : ""
    rows = @db.query("SELECT id, start, time, pages, links, broken FROM runs #{where} ORDER BY id DESC", start ? [start] : [] of String)
    rows.map { |r| Run.new(r[0].to_i64, r[1], r[2].to_i64, r[3].to_i, r[4].to_i, r[5].to_i) }
  end

  def run(id)
    runs.find { |r| r.id == id }
  end

  def problems(run)
    rows = @db.query("SELECT page, line, target, kind, reason FROM problems WHERE run = ? ORDER BY page, line, target", row(run))
    rows.map { |r| Problem.new(r[0], r[1].to_i, r[2], Kind.parse(r[3]), r[4]) }
  end

  private def row(*values)
    values.map(&.to_s).to_a
  end

  private def forget_old_runs(start)
    runs(start).skip(KEEP).each do |run|
      @db.execute("DELETE FROM problems WHERE run = ?", row(run.id))
      @db.execute("DELETE FROM runs WHERE id = ?", row(run.id))
    end
  end
end
