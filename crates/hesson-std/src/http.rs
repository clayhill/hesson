//! The HTTP client, on top of `ureq`.
use crate::replay::{active, keep, known, Bytes};
use crate::thread::InUse;
use crate::{error, Array, Hash, Str};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use ureq::ResponseExt;

/// Keeps connections open between requests.
#[derive(Clone)]
pub struct Agent(ureq::Agent);

#[derive(Clone)]
pub struct Response(Rc<Data>);

struct Data {
    status: i64,
    url: Str,
    headers: Hash<Str, Str>,
    /// Read when the program asks for it
    body: RefCell<Body>,
    reading: InUse,
    limit: i64,
    timeout: f64,
}

enum Body {
    Waiting(ureq::Body),
    /// In `hsn repl` the body is read at once, to have it for the next line
    Whole(Vec<u8>),
    Read(Str),
    Gone,
}

impl Agent {
    pub fn new() -> Agent {
        // Fails if there is one already, which is just as well
        #[cfg(feature = "http")]
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        #[cfg(not(feature = "http"))]
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        // 404 and 500 are answers like any other
        Agent(ureq::Agent::config_builder().http_status_as_error(false).max_redirects_will_error(true).build().new_agent())
    }

    /// `limit` is the largest body to accept, in bytes, and `timeout` is in seconds.
    #[allow(clippy::too_many_arguments)]
    #[track_caller]
    pub fn send(&self, method: &str, url: &str, query: &Array<(Str, Str)>, headers: &Array<(Str, Str)>, body: Option<Str>, timeout: f64, redirects: i64, limit: i64) -> Response {
        let key = || {
            let list = |a: &Array<(Str, Str)>| a.iter().map(|(k, v)| format!("{k}={v} ")).collect::<String>();
            format!("{method} {url} {} {} {body:?}", list(query), list(headers))
        };
        let whole = |(status, url, headers, body): (i64, Str, Vec<(Str, Str)>, Bytes)| {
            let all = Hash::new();
            headers.into_iter().for_each(|(k, v)| all.set(k, v));
            Response(Rc::new(Data { status, url, headers: all, body: RefCell::new(Body::Whole(body.0)), reading: InUse::default(), limit, timeout }))
        };
        if let Some(((status, url), (headers, body))) = known(key) {
            return whole((status, url, headers, body));
        }
        let r = (|| {
            let mut b = ureq::http::Request::builder().method(method).uri(with_query(url, query));
            for (k, v) in headers.iter() {
                b = b.header(k.as_str(), v.as_str());
            }
            let r = b.body(body.map_or(String::new(), |b| b.to_string()))?;
            let c = self.0.configure_request(r).allow_non_standard_methods(true);
            let c = c.timeout_global(Some(Duration::from_secs_f64(timeout.clamp(0.001, 1e9)))).max_redirects(redirects.max(0) as u32);
            let r = if redirects <= 0 { c.max_redirects_will_error(false).build() } else { c.build() };
            let r = crate::waiting(|| self.0.run(r))?;
            let headers = Hash::new();
            for (k, v) in r.headers() {
                let (k, v) = (Str::from(k.as_str()), String::from_utf8_lossy(v.as_bytes()).into_owned());
                // A header may be sent more than once
                let v = headers.at(&k).map_or(v.clone(), |old: Str| format!("{}, {v}", old.as_str()));
                headers.set(k, Str::from(v));
            }
            let url = Str::from(r.get_uri().to_string());
            let status = r.status().as_u16() as i64;
            if active() {
                let mut body = r.into_body();
                let body = crate::waiting(|| body.with_config().limit(1 << 30).read_to_vec())?;
                let ((status, url), (headers, body)) = keep(((status, url), (headers.iter().collect::<Vec<_>>(), Bytes(body))));
                return Ok(whole((status, url, headers, body)));
            }
            let body = RefCell::new(Body::Waiting(r.into_body()));
            let reading = InUse::default();
            Ok::<_, ureq::Error>(Response(Rc::new(Data { status, url, headers, body, reading, limit, timeout })))
        })();
        match r {
            Ok(r) => r,
            Err(e) => fail(e, timeout, limit),
        }
    }
}

#[track_caller]
fn fail(e: ureq::Error, timeout: f64, limit: i64) -> ! {
    let text = match e {
        ureq::Error::Timeout(_) => error("HTTP::TimeoutError", format!("no answer within {timeout} seconds")),
        // While reading the body, ureq wraps its own errors
        ureq::Error::Io(e) => match e.get_ref().and_then(|e| e.downcast_ref::<ureq::Error>()) {
            Some(ureq::Error::Timeout(_)) => error("HTTP::TimeoutError", format!("no complete answer within {timeout} seconds")),
            _ => match e.kind() {
                std::io::ErrorKind::ConnectionRefused => "connection refused".into(),
                _ if e.to_string().contains("lookup address") => "unknown server".into(),
                _ => e.to_string(),
            },
        },
        ureq::Error::HostNotFound => "unknown server".into(),
        ureq::Error::BodyExceedsLimit(_) => format!("the answer is larger than {limit} bytes"),
        ureq::Error::TooManyRedirects => "too many redirects".into(),
        e => e.to_string(),
    };
    error("HTTP::Error", text)
}

impl Default for Agent {
    fn default() -> Self {
        Agent::new()
    }
}

impl Response {
    pub fn status(&self) -> i64 {
        self.0.status
    }
    pub fn url(&self) -> Str {
        self.0.url.clone()
    }
    pub fn headers(&self) -> Hash<Str, Str> {
        self.0.headers.clone()
    }
    #[track_caller]
    pub fn body(&self) -> Str {
        // Another thread may be reading it right now
        let mut b = match crate::thread::retry(&self.0.reading, || self.0.body.try_borrow_mut().ok()) {
            Some(b) => b,
            None => unreachable!("no borrow outlives a call"),
        };
        if let Body::Waiting(w) = &mut *b {
            let limit = self.0.limit.max(0) as u64;
            match crate::waiting_with(&[&self.0.reading], || w.with_config().limit(limit).lossy_utf8(true).read_to_string()) {
                Ok(t) => *b = Body::Read(Str::from(t)),
                Err(e) => {
                    *b = Body::Gone;
                    drop(b);
                    fail(e, self.0.timeout, self.0.limit)
                }
            }
        }
        if let Body::Whole(v) = &*b {
            if v.len() as i64 > self.0.limit {
                fail(ureq::Error::BodyExceedsLimit(self.0.limit.max(0) as u64), self.0.timeout, self.0.limit);
            }
            return Str::from(String::from_utf8_lossy(v).into_owned());
        }
        match &*b {
            Body::Read(t) => t.clone(),
            _ => error("HTTP::Error", "the body of this response has already been saved or could not be read"),
        }
    }
    /// Writes the body to a file, whatever its size, and returns the number of bytes.
    #[track_caller]
    pub fn save(&self, path: &str) -> i64 {
        if let Some(n) = known(|| format!("save {path}")) {
            return n;
        }
        let taken = crate::thread::retry(&self.0.reading, || self.0.body.try_borrow_mut().ok().map(|mut b| std::mem::replace(&mut *b, Body::Gone))).unwrap_or(Body::Gone);
        let bad = |e: std::io::Error| -> ! { error("IOError", format!("cannot write {path}: {e}")) };
        keep(match taken {
            Body::Whole(v) => {
                if let Err(e) = std::fs::write(path, &v) {
                    bad(e)
                }
                let n = v.len() as i64;
                self.0.body.replace(Body::Whole(v));
                n
            }
            Body::Read(t) => {
                if let Err(e) = std::fs::write(path, t.as_bytes()) {
                    bad(e)
                }
                let n = t.len() as i64;
                self.0.body.replace(Body::Read(t));
                n
            }
            Body::Waiting(mut w) => {
                let mut f = match std::fs::File::create(path) {
                    Ok(f) => f,
                    Err(e) => bad(e),
                };
                match crate::waiting(|| std::io::copy(&mut w.as_reader(), &mut f)) {
                    Ok(n) => n as i64,
                    Err(e) => fail(e.into(), self.0.timeout, self.0.limit),
                }
            }
            Body::Gone => error("HTTP::Error", "the body of this response has already been saved or could not be read"),
        })
    }
}

/// `a=1&b=x+y`
pub fn form(pairs: &Array<(Str, Str)>) -> Str {
    let mut out = String::new();
    for (k, v) in pairs.iter() {
        if !out.is_empty() {
            out.push('&');
        }
        encode(&k, &mut out);
        out.push('=');
        encode(&v, &mut out);
    }
    Str::from(out)
}

fn encode(s: &str, out: &mut String) {
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
}

fn with_query(url: &str, query: &Array<(Str, Str)>) -> String {
    if query.size() == 0 {
        return url.to_string();
    }
    let (page, part) = url.split_once('#').map_or((url, None), |(a, b)| (a, Some(b)));
    let sep = if page.contains('?') { '&' } else { '?' };
    let part = part.map_or(String::new(), |p| format!("#{p}"));
    format!("{page}{sep}{}{part}", form(query).as_str())
}
