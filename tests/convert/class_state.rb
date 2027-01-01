module App
  @started = false
  class << self
    attr_accessor :name, :level
    def boot
      @started = true
      @log ||= []
      @log << "up #{@name}"
    end
    def log; @log; end
  end
  def self.started? ; @started; end
  def self.last= x
    @last = x
  end
end
App.name = "demo"
App.level = 3
App.boot
App.last = 5
p App.started?, App.log, App.level
x, = [4, 5]
p x, %w/a b/, %|q|
%w[a b].each_with_index { |s, i| print s, i, "\n" }
