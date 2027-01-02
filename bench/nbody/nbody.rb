class Body
  attr_accessor :x, :y, :z, :vx, :vy, :vz
  attr_reader :mass

  def initialize(x, y, z, vx, vy, vz, mass)
    @x, @y, @z = x, y, z
    @vx, @vy, @vz = vx, vy, vz
    @mass = mass
  end
end

def advance(bodies, dt)
  n = bodies.size
  i = 0
  while i < n
    a = bodies[i]
    j = i + 1
    while j < n
      b = bodies[j]
      dx = a.x - b.x
      dy = a.y - b.y
      dz = a.z - b.z
      d = dx * dx + dy * dy + dz * dz
      mag = dt / (d * Math.sqrt(d))
      a.vx -= dx * b.mass * mag
      a.vy -= dy * b.mass * mag
      a.vz -= dz * b.mass * mag
      b.vx += dx * a.mass * mag
      b.vy += dy * a.mass * mag
      b.vz += dz * a.mass * mag
      j += 1
    end
    i += 1
  end
  bodies.each do |b|
    b.x += dt * b.vx
    b.y += dt * b.vy
    b.z += dt * b.vz
  end
end

def energy(bodies)
  e = 0.0
  bodies.each_with_index do |a, i|
    e += 0.5 * a.mass * (a.vx * a.vx + a.vy * a.vy + a.vz * a.vz)
    bodies.drop(i + 1).each do |b|
      dx = a.x - b.x
      dy = a.y - b.y
      dz = a.z - b.z
      e -= a.mass * b.mass / Math.sqrt(dx * dx + dy * dy + dz * dz)
    end
  end
  e
end

bodies = [
  Body.new(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 39.5),
  Body.new(4.84, -1.16, -0.1, 0.606, 2.81, -0.02, 0.0377),
  Body.new(8.34, 4.12, -0.4, -1.01, 1.82, 0.008, 0.0113),
  Body.new(12.89, -15.11, -0.22, 1.08, 0.868, -0.01, 0.0017),
  Body.new(15.37, -25.9, 0.179, 0.979, 0.594, -0.034, 0.002)
]
ARGV[0].to_i.times { advance(bodies, 0.01) }
puts energy(bodies).round(6)
