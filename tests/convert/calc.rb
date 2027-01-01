class Parser
  TOKEN = /\s*(?:(\d+\.?\d*)|(.))/
  def initialize(str)
    @tokens = str.scan(TOKEN).map { |num, op| num ? num.to_f : op }
  end
  def parse
    v = expr
    raise "unexpected #{@tokens.first}" unless @tokens.empty?
    v
  end
  def expr
    v = term
    while %w[+ -].include?(@tokens.first)
      op = @tokens.shift
      r = term
      v = op == '+' ? v + r : v - r
    end
    v
  end
  def term
    v = factor
    while ['*', '/'].include? @tokens.first
      case @tokens.shift
      when '*' then v *= factor
      when '/' then v /= factor
      end
    end
    v
  end
  def factor
    t = @tokens.shift
    case t
    when Numeric then t
    when '(' then v = expr; @tokens.shift; v
    when '-' then -factor
    else raise "bad token #{t.inspect}"
    end
  end
end
["1 + 2 * 3", "(1 + 2) * 3", "-4 / 2", "2 *", "1 2"].each do |s|
  begin
    puts "#{s} = #{Parser.new(s).parse}"
  rescue RuntimeError => e
    puts "#{s}: #{e.message}"
  end
end
