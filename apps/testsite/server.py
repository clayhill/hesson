"""A website with one of every problem, to test the link checkers against.

python3 server.py [port] [pages]
With `pages`, it serves that many extra pages of 50 links each, for timing.
"""
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8099
PAGES = int(sys.argv[2]) if len(sys.argv) > 2 else 0
OTHER = PORT + 1  # the same server on another port counts as an external site

INDEX = f"""<!doctype html>
<!-- <a href="/in-a-comment">not a link</a> -->
<html><head><title>Home</title>
<link rel="stylesheet" href="/style.css">
<link rel="preconnect" href="http://localhost:1">
<script>document.write('<a href="/in-a-script">not a link</a>')</script>
</head><body id="top">
<a href="/about.html">About</a>
<a href="about.html#team">Team</a>
<a href="about.html#nobody">Nobody</a>
<a href="/caf%C3%A9.html#men%C3%BC">Caf&eacute;</a>
<a href='/missing.html'>Missing</a>
<A HREF=/broken.html>Broken</A>
<a href="/old.html">Moved for good</a>
<a href="/temporary.html">Moved for now</a>
<a href="/circle-a.html">In a circle</a>
<a href="/no-head.html">Refuses HEAD</a>
<a href="/private/plans.html">Kept out by robots.txt</a>
<a href="/search?q=a&amp;page=2">Query</a>
<a href="mailto:someone@example.com">Mail</a>
<a href="#top">Up</a> <a href="#here">Here</a>
<a href="http://localhost:{OTHER}/about.html">External</a>
<a href="http://localhost:{OTHER}/gone.html">External, gone</a>
<a href="http://localhost:1/">Nobody listens</a>
<a href="http://bad host/">Bad address</a>
<img src="/logo.png" srcset="/logo.png 1x, /logo-big.png 2x">
<div style="background: url('/missing-background.png')"></div>
</body></html>"""

PAGE = "<!doctype html><title>{0}</title><h1 id='{1}'>{0}</h1><p><a href='/'>Home</a> <a href='/deep/1.html'>Deep</a>"
FILES = {
    "/": ("text/html; charset=utf-8", INDEX),
    "/about.html": ("text/html", PAGE.format("About", "team")),
    "/café.html": ("text/html; charset=utf-8", PAGE.format("Café", "menü")),
    "/new.html": ("text/html", PAGE.format("New", "x")),
    "/no-head.html": ("text/html", PAGE.format("No HEAD", "x")),
    "/search": ("text/html", PAGE.format("Search", "x")),
    "/unlinked.html": ("text/html", PAGE.format("Only in the sitemap", "x") + "<a href='/gone-too.html'>x</a>"),
    "/private/plans.html": ("text/html", "<a href='/secret.html'>x</a>"),
    "/style.css": ("text/css", "body { background: url(paper.png) }\n@font-face { src: url(\"/fonts/none.woff\") }"),
    "/paper.png": ("image/png", "png"),
    "/logo.png": ("image/png", "png"),
    "/robots.txt": ("text/plain", f"User-agent: *\nDisallow: /private/\nSitemap: http://localhost:{PORT}/sitemap.xml\n"),
    "/sitemap.xml": ("application/xml", f"<urlset><url><loc>http://localhost:{PORT}/unlinked.html</loc></url></urlset>"),
}
REDIRECTS = {
    "/old.html": (301, "/new.html"),
    "/temporary.html": (302, "/new.html"),
    "/circle-a.html": (302, "/circle-b.html"),
    "/circle-b.html": (302, "/circle-a.html"),
}
for i in range(1, 15):
    FILES[f"/deep/{i}.html"] = ("text/html", PAGE.format(f"Deep {i}", "x") + f"<a href='{i + 1}.html'>Next</a>")
if PAGES:
    FILES["/robots.txt"] = ("text/plain", "")
    FILES["/"] = ("text/html", "<a href='/p/0.html'>Start</a>")
    text = "<p>" + "Some words to read past &amp; a <b>bold</b> one. " * 100 + "</p>"
    for i in range(PAGES):
        links = "".join(f"<li><a class=\"item\" href=\"/p/{(i * 7 + k) % PAGES}.html#s{k}\">Page &quot;{k}&quot;</a></li>\n" for k in range(50))
        heads = "".join(f"<h2 id=\"s{k}\">Section</h2>" for k in range(50))
        FILES[f"/p/{i}.html"] = ("text/html", f"<!doctype html><title>{i}</title>{heads}{text}<ul>{links}</ul>")
FILES = {k: (t, b.encode()) for k, (t, b) in FILES.items()}


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def reply(self, status, type_="text/plain", body=b"", **headers):
        self.send_response(status)
        self.send_header("Content-Type", type_)
        self.send_header("Content-Length", str(len(body)))
        for k, v in headers.items():
            self.send_header(k, v)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def do_GET(self):
        from urllib.parse import unquote
        path = unquote(self.path.split("?")[0])
        if path in REDIRECTS:
            status, to = REDIRECTS[path]
            self.reply(status, Location=to)
        elif path == "/broken.html":
            self.reply(500)
        elif path == "/no-head.html" and self.command == "HEAD":
            self.reply(405)
        elif path in FILES:
            self.reply(200, *FILES[path])
        else:
            self.reply(404)

    do_HEAD = do_GET

    def log_message(self, *args):
        pass


threading.Thread(target=ThreadingHTTPServer(("127.0.0.1", OTHER), Handler).serve_forever, daemon=True).start()
print(f"http://localhost:{PORT}/", flush=True)
ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
