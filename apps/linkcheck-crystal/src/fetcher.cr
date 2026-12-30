require "http/client"
require "./page"
require "./settings"

# What came back for an address, after following redirects
record Answer, url : URI, status : Int32, type = "", body = "", error : String? = nil, hops = [] of Int32 do
  REASONS = {
    400 => "bad request (400)",
    401 => "needs a login (401)",
    403 => "forbidden (403)",
    404 => "not found (404)",
    405 => "method not allowed (405)",
    410 => "gone (410)",
    429 => "too many requests (429)",
    500 => "server error (500)",
    502 => "bad gateway (502)",
    503 => "unavailable (503)",
    504 => "gateway timeout (504)",
  }

  def ok?
    error.nil? && status.in?(200..299)
  end

  def html?
    type.includes?("text/html") || type.includes?("application/xhtml")
  end

  def css?
    type.includes?("text/css")
  end

  # Every step says that the page moved for good
  def moved?
    !hops.empty? && hops.all?(&.in?(301, 308))
  end

  def reason
    error || REASONS[status]? || "status #{status}"
  end
end

# One answer from a server
record Reply, status : Int32, type : String, body : String, error : String?, redirect : String?

class Fetcher
  AGENT     = "linkcheck"
  MAX_HOPS  =         10
  MAX_BODY  = 10_000_000
  REDIRECTS = [301, 302, 303, 307, 308]

  getter requests = 0

  def initialize(@settings : Settings)
    @clients = {} of String => HTTP::Client
    @last_visit = {} of String => Time::Instant
  end

  # The whole page
  def get(url)
    fetch(url, true)
  end

  # Only whether it is there. Some servers refuse HEAD, so they get a second chance.
  def probe(url)
    answer = fetch(url, false)
    answer.ok? || answer.status.in?(404, 410) ? answer : fetch(url, true)
  end

  private def fetch(url, whole)
    hops = [] of Int32
    seen = Set{url.to_s}
    loop do
      answer = attempt(url, whole)
      target = answer.redirect
      return Answer.new(url, answer.status, answer.type, answer.body, answer.error, hops) unless target

      hops << answer.status
      url = Page.join(url, target)
      return failed(url, "redirects in a circle", hops) unless seen.add?(url.to_s)
      return failed(url, "more than #{MAX_HOPS} redirects", hops) if hops.size > MAX_HOPS
      return failed(url, "redirects to #{url}", hops) unless url.web?
    end
  end

  private def failed(url, error, hops)
    Answer.new(url, 0, error: error, hops: hops)
  end

  private def attempt(url, whole)
    tries = 0
    loop do
      tries += 1
      begin
        wait_for(url)
        @requests += 1
        reply = request(url, whole)
        return reply if reply.status < 500 || tries > @settings.retries
      rescue e : IO::Error | OpenSSL::Error | ArgumentError
        return Reply.new(0, "", "", explain(e), nil) if tries > @settings.retries
      end
    end
  end

  private def request(url, whole)
    client(url).exec(whole ? "GET" : "HEAD", url.request_target, HTTP::Headers{"User-Agent" => "#{AGENT}/0.1"}) do |response|
      status = response.status_code
      type = (response.headers["Content-Type"]? || "").downcase
      readable = type.starts_with?("text/") || type.includes?("xml")
      body = whole && status < 300 && readable ? read(response.body_io) : ""
      target = REDIRECTS.includes?(status) ? response.headers["Location"]? : nil
      Reply.new(status, type, body, nil, target)
    end
  end

  private def read(io)
    text = IO::Sized.new(io, MAX_BODY).gets_to_end
    raise IO::Error.new("the page is too large") if io.read_byte
    text.scrub
  end

  # One connection per server stays open
  private def client(url)
    @clients[url.origin] ||= HTTP::Client.new(url).tap do |client|
      client.connect_timeout = @settings.timeout.seconds
      client.read_timeout = @settings.timeout.seconds
    end
  end

  # Leaves time between two requests to the same server
  private def wait_for(url)
    return if @settings.delay == 0
    if last = @last_visit[url.origin]?
      left = @settings.delay.seconds - last.elapsed
      sleep(left) if left > Time::Span.zero
    end
    @last_visit[url.origin] = Time.instant
  end

  private def explain(error)
    case error
    when IO::TimeoutError        then "no answer within #{@settings.timeout} seconds"
    when Socket::Addrinfo::Error then "unknown server"
    when Socket::ConnectError    then "connection refused"
    when OpenSSL::Error          then "bad certificate"
    else                              error.message || "failed"
    end
  end
end
