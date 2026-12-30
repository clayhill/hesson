# Handwritten bindings for SQLite. Every value travels as text; NULL becomes an
# empty string.
@[Link("sqlite3")]
lib LibSQLite3
  type DB = Void*
  type Statement = Void*

  ROW       = 100
  DONE      = 101
  TRANSIENT = Pointer(Void).new(UInt64::MAX)

  fun open = sqlite3_open(path : UInt8*, db : DB*) : Int32
  fun errmsg = sqlite3_errmsg(db : DB) : UInt8*
  fun close = sqlite3_close(db : DB) : Int32
  fun prepare = sqlite3_prepare_v2(db : DB, sql : UInt8*, size : Int32, statement : Statement*, tail : UInt8**) : Int32
  fun bind_text = sqlite3_bind_text(statement : Statement, index : Int32, text : UInt8*, size : Int32, destroy : Void*) : Int32
  fun step = sqlite3_step(statement : Statement) : Int32
  fun column_count = sqlite3_column_count(statement : Statement) : Int32
  fun column_text = sqlite3_column_text(statement : Statement, index : Int32) : UInt8*
  fun finalize = sqlite3_finalize(statement : Statement) : Int32
  fun last_insert_rowid = sqlite3_last_insert_rowid(db : DB) : Int64
end

class Database
  class Error < Exception
  end

  @db : LibSQLite3::DB

  def initialize(path : String)
    code = LibSQLite3.open(path, out @db)
    check(code)
  end

  def finalize
    LibSQLite3.close(@db)
  end

  def query(sql : String, values = [] of String) : Array(Array(String))
    check(LibSQLite3.prepare(@db, sql, sql.bytesize, out statement, nil))
    begin
      values.each_with_index(1) do |value, i|
        check(LibSQLite3.bind_text(statement, i, value, value.bytesize, LibSQLite3::TRANSIENT))
      end
      rows = [] of Array(String)
      while (code = LibSQLite3.step(statement)) == LibSQLite3::ROW
        rows << Array.new(LibSQLite3.column_count(statement)) do |i|
          text = LibSQLite3.column_text(statement, i)
          text.null? ? "" : String.new(text)
        end
      end
      check(code) unless code == LibSQLite3::DONE
      rows
    ensure
      LibSQLite3.finalize(statement)
    end
  end

  def execute(sql, values = [] of String)
    query(sql, values)
    nil
  end

  def last_id
    LibSQLite3.last_insert_rowid(@db)
  end

  # Undoes everything if the block raises
  def transaction(&)
    execute("BEGIN")
    begin
      yield
      execute("COMMIT")
    rescue e
      execute("ROLLBACK")
      raise e
    end
  end

  private def check(code)
    raise Error.new(String.new(LibSQLite3.errmsg(@db))) unless code == 0
  end
end
