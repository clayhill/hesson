class LRUCache
  Node = Struct.new(:key, :value, :prev, :next)
  def initialize(size)
    @size = size
    @map = {}
    @head = Node.new(nil, nil)
    @tail = Node.new(nil, nil)
    @head.next = @tail
    @tail.prev = @head
  end
  def [](key)
    node = @map[key] or return nil
    unlink(node)
    push(node)
    node.value
  end
  def []=(key, value)
    if (node = @map[key])
      node.value = value
      unlink node
      push node
    else
      evict if @map.size >= @size
      node = Node.new(key, value)
      @map[key] = node
      push node
    end
  end
  def keys
    out = []
    n = @head.next
    until n.equal?(@tail)
      out << n.key
      n = n.next
    end
    out
  end
  private
  def evict
    last = @tail.prev
    unlink last
    @map.delete(last.key)
  end
  def unlink(n)
    n.prev.next = n.next
    n.next.prev = n.prev
  end
  def push(n)
    n.next = @head.next
    n.prev = @head
    @head.next.prev = n
    @head.next = n
  end
end
c = LRUCache.new(2)
c["a"] = 1
c["b"] = 2
c["a"]
c["c"] = 3
p c.keys, c["b"], c["a"]
