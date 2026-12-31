//! The one HTTP client behind [`Download`](super::Download) and
//! [`Request`](super::Request): the `ureq` agent, built once with the
//! [`crate::tls`] provider, and the redirect loop both of them go through.
//!
//! **Redirects are followed here, not by `ureq`.** The agent's own limit is
//! zero, so every 3xx comes back to [`send`], which decides. The only
//! credentials `ureq` strips when it follows a redirect are `Authorization`
//! and `Cookie` (`ureq-proto` 0.7, `src/client/redirect.rs`), so a key sent
//! as `X-API-Key` would follow a redirect to any host. Here:
//!
//! - at most [`MAX_REDIRECTS`] hops;
//! - `301`/`302` keep a `GET` or `HEAD` and turn any other method into a
//!   bodiless `GET`; `303` is a bodiless `GET` (a `HEAD` stays `HEAD`);
//!   `307`/`308` keep the method and the body. Browsers and curl turn only
//!   a `POST` into a `GET` on `301`/`302`; this does it for every method
//!   but `GET` and `HEAD` (Rustible's choice, not theirs: browsers keep a
//!   `PUT`, `PATCH` or `DELETE`), so a mutating request is resent only when a
//!   `307`/`308` says the method is to be kept;
//! - when the scheme, host or port changes, every credential is dropped: the
//!   headers given as a [`Secret`], the `.bearer`/`.basic_auth` credentials,
//!   and `Authorization`, `Proxy-Authorization` and `Cookie` however they
//!   were given;
//! - when the host changes, a `Host` header is dropped, so the new server is
//!   asked for its own site; another scheme or port keeps it, unless it was
//!   given as a [`Secret`]. `ureq-proto` 0.7.3 compares the host alone too;
//! - an `https://` to `http://` redirect is refused while any credential is
//!   attached, and so is a `307`/`308` that would resend a secret body to
//!   another origin.

use std::borrow::Borrow;
use std::io::Read;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rustible_sdk::mask;
use rustible_sdk::prelude::*;
use ureq::http::{self, HeaderName, HeaderValue, Method};

use super::transport::CheckedConnector;
use super::validate_url;

/// The most redirects a request follows before it fails.
pub const MAX_REDIRECTS: usize = 10;

/// The agent every request goes through, built once: an `Agent` carries its
/// connection pool and its lazily built rustls configuration, so building
/// one per request would re-parse the bundled root store each time. Its
/// connections are ureq's own, wrapped in
/// [`Checked`](super::transport::Checked).
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        agent_with(
            ureq::tls::TlsConfig::builder()
                .unversioned_rustls_crypto_provider(crate::tls::provider())
                .build(),
            ureq::Proxy::try_from_env(),
        )
    })
}

/// [`agent`] with its TLS settings and its proxy given, which a test uses to
/// reach a server whose certificate nothing trusts, or to go through a proxy
/// without setting one for the whole process.
///
/// The proxy's credentials are registered with the run's masker, as a URL's
/// are: `ureq` forwards an `http://` request to the proxy, so the answer an
/// error quotes can be the proxy's own, which can name what it was sent.
fn agent_with(tls: ureq::tls::TlsConfig, proxy: Option<ureq::Proxy>) -> ureq::Agent {
    use ureq::unversioned::resolver::DefaultResolver;
    use ureq::unversioned::transport::{Connector, DefaultConnector};

    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .proxy(proxy)
        .http_status_as_error(false)
        // `send` follows redirects itself; see the module docs.
        .max_redirects(0)
        .allow_non_standard_methods(true)
        .user_agent(concat!("rustible/", env!("CARGO_PKG_VERSION")))
        .build();
    if let Some(proxy) = config.proxy() {
        register_userinfo(&proxy.uri().to_string());
    }
    ureq::Agent::with_parts(
        config,
        DefaultConnector::new().chain(CheckedConnector),
        DefaultResolver::default(),
    )
}

/// A request header's value: plain, or a [`Secret`] that never appears in
/// `Debug`, a diff or a message and is dropped on a redirect to another
/// origin.
#[derive(Clone)]
pub(crate) enum Field {
    Plain(String),
    Secret(Secret),
}

impl std::fmt::Debug for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Field::Plain(v) => write!(f, "{v:?}"),
            Field::Secret(s) => f.write_str(&secret_note(s)),
        }
    }
}

/// How a secret reads wherever it is mentioned: its size and nothing else.
pub(crate) fn secret_note(s: &Secret) -> String {
    format!("<secret, {} bytes>", s.len())
}

/// One request header.
#[derive(Clone, Debug)]
pub(crate) struct HeaderSpec {
    pub(crate) name: String,
    pub(crate) value: Field,
}

impl HeaderSpec {
    /// A header whose value is secret. The value registered itself when it
    /// became a `Secret`; for one with a scheme in front (`Token x`,
    /// `Bearer x`), the credential after it is registered too, since a
    /// server that rejects it may name it back alone.
    pub(crate) fn secret(name: String, value: &Secret) -> HeaderSpec {
        if let Ok(text) = value.as_str()
            && let Some((_, credential)) = text.split_once(' ')
        {
            mask::register(credential);
        }
        HeaderSpec {
            name,
            value: Field::Secret(value.clone()),
        }
    }

    /// The header as `ureq` sends it, or why it cannot be sent. An op calls
    /// this from `check` too, so a malformed header is refused before the
    /// wire; a message never quotes a secret value.
    ///
    /// The value goes out as its UTF-8 bytes, except that `ureq` refuses a
    /// non-ASCII `Authorization` or `Host` when it sends the request.
    /// `HeaderValue::from_bytes` refuses only control characters; `from_str`
    /// refuses non-ASCII text too, since `http` 1.6.
    pub(crate) fn to_wire(&self) -> std::result::Result<(HeaderName, HeaderValue), String> {
        let name = HeaderName::from_bytes(self.name.as_bytes())
            .map_err(|_| format!("`{}` is not a valid header name", self.name))?;
        let value = match &self.value {
            Field::Plain(v) => HeaderValue::from_bytes(v.as_bytes()).map_err(|_| {
                format!(
                    "the value of header `{}` is not a valid header value (a line break, or a control character)",
                    self.name
                )
            })?,
            Field::Secret(s) => {
                let text = secret_text(&self.name, s).map_err(|e| e.to_string())?;
                let mut v = HeaderValue::from_bytes(text.as_bytes()).map_err(|_| {
                    format!(
                        "the secret for header `{}` is not a valid header value (a line break, or a control character)",
                        self.name
                    )
                })?;
                v.set_sensitive(true);
                v
            }
        };
        Ok((name, value))
    }

    /// Dropped when a redirect leaves the origin: anything given as a
    /// secret, and the headers that carry credentials whatever their type.
    fn is_credential(&self) -> bool {
        matches!(self.value, Field::Secret(_))
            || ["authorization", "proxy-authorization", "cookie"]
                .iter()
                .any(|n| self.name.eq_ignore_ascii_case(n))
    }
}

/// The text of a secret header value, a trailing newline stripped (a token
/// read from a file usually ends with one).
pub(crate) fn secret_text<'a>(name: &str, s: &'a Secret) -> Result<&'a str> {
    s.as_str()
        .map_err(|_| Error::msg(format!("the secret for header `{name}` is not UTF-8")))
}

/// How long a request may take.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Timeout {
    /// The whole exchange, redirects and body included.
    Total(Duration),
    /// Connecting and receiving the response head, per hop, and each wait
    /// for more of the body: the body as a whole has no deadline (a large
    /// download is slow, not stuck), but a server silent that long while
    /// sending it fails the request.
    Head(Duration),
}

/// A request as the client sends it.
pub(crate) struct Outgoing<'a> {
    pub(crate) method: Method,
    pub(crate) url: String,
    pub(crate) headers: Vec<HeaderSpec>,
    /// The body and whether it is secret.
    pub(crate) body: Option<(&'a [u8], bool)>,
    pub(crate) follow: bool,
    pub(crate) timeout: Timeout,
}

/// Why reading a body failed: over the size limit, which the op's own
/// message can tell the user how to raise, or anything else.
#[derive(Debug)]
pub(crate) enum ReadError {
    TooLarge(String),
    Other(String),
}

impl ReadError {
    /// The error, with `hint` added to a size-limit message: the op that
    /// owns the limit knows how it is raised, the client does not.
    pub(crate) fn hinted(self, hint: &str) -> Error {
        match self {
            ReadError::TooLarge(m) => Error::msg(format!("{m}; {hint}")),
            ReadError::Other(m) => Error::msg(m),
        }
    }
}

impl From<ReadError> for Error {
    fn from(e: ReadError) -> Error {
        match e {
            ReadError::TooLarge(m) | ReadError::Other(m) => Error::msg(m),
        }
    }
}

/// A response whose head has arrived and whose body is still unread, so a
/// caller can judge the status before reading what may be a large body.
pub(crate) struct Incoming {
    pub(crate) status: u16,
    /// Names lowercased, in the order received, repeats kept.
    pub(crate) headers: Vec<(String, String)>,
    /// The URL that answered, after any redirect, masked.
    pub(crate) url: String,
    /// `<METHOD> <masked url>` of the request as it was made, for messages.
    pub(crate) what: String,
    head: bool,
    deadline: Option<(Instant, Duration)>,
    /// The longest wait for more of the body ([`Timeout::Head`]), which
    /// ureq keeps; here to say how long it was.
    idle: Option<Duration>,
    resp: http::Response<ureq::Body>,
}

impl Incoming {
    /// The reason phrase for the status, or nothing for a code without one.
    pub(crate) fn reason(&self) -> &'static str {
        http::StatusCode::from_u16(self.status)
            .ok()
            .and_then(|s| s.canonical_reason())
            .unwrap_or("")
    }

    /// The whole body, in memory, at most `max_bytes` when there is a limit:
    /// [`Incoming::body`] read to its end.
    pub(crate) fn read(self, max_bytes: Option<u64>) -> std::result::Result<Vec<u8>, ReadError> {
        let mut body = self.body(max_bytes)?;
        let mut out = Vec::new();
        let mut buf = vec![0; BODY_BUF];
        loop {
            match body.read(&mut buf)? {
                0 => return Ok(out),
                n => out.extend_from_slice(&buf[..n]),
            }
        }
    }

    /// The body as it arrives, for a caller that streams it rather than
    /// holding it; empty for an answer that has none (to a `HEAD`, or a
    /// `1xx`, `204` or `304`). With a limit, a `Content-Length` above it
    /// fails here, before the body is read, and a body without one, or one
    /// that lies, fails as soon as a read passes it. Without one, a body is
    /// as large as the server sends.
    pub(crate) fn body(self, max_bytes: Option<u64>) -> std::result::Result<Body, ReadError> {
        let what = self.what;
        // An answer that has no body may still carry a `Content-Length`:
        // a `HEAD`'s, a `304`'s and a `204`'s is the size of a body they do
        // not send (RFC 9110 section 8.6).
        let bodiless = self.head || matches!(self.status, 100..=199 | 204 | 304);
        if !bodiless
            && let Some(max_bytes) = max_bytes
            && let Some(len) = self
                .resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
            && len > max_bytes
        {
            return Err(ReadError::TooLarge(format!(
                "{what}: the server declares a {len} byte body (Content-Length), over the {max_bytes} byte limit"
            )));
        }
        Ok(Body {
            reader: (!bodiless).then(|| self.resp.into_body().into_reader()),
            what,
            max_bytes,
            read: 0,
            deadline: self.deadline,
            idle: self.idle,
        })
    }

    /// Up to `n` bytes of the body as one line of text, for a message about
    /// a response that is already a failure: control characters escaped,
    /// whitespace runs collapsed to one space. A secret a server echoes back
    /// is masked before the cut and the rewrite, so one across the cut, or
    /// one holding whitespace or control characters, is masked whole; the
    /// body is read only as far past `n` as the masker needs for that. A
    /// read error ends it early rather than replacing the failure being
    /// reported.
    pub(crate) fn snippet(mut self, n: usize) -> String {
        if self.head {
            return String::new();
        }
        let reader = self.resp.body_mut().as_reader();
        let (start, cut) = mask::apply_prefix(n, |want| {
            let mut out = Vec::new();
            let _ = reader.take(want as u64).read_to_end(&mut out);
            String::from_utf8_lossy(&out).into_owned()
        });
        let (line, squashed) = squash(&start, n);
        if cut || squashed { line + "..." } else { line }
    }
}

/// How much of a body [`Incoming::read`] asks for at a time.
const BODY_BUF: usize = 64 << 10;

/// A response body being read: [`Incoming::body`]. Each read is counted
/// against the limit, if there is one, waits no longer than
/// [`Timeout::Head`] says, and fails as [`Incoming::read`] does, a timeout
/// named for its deadline or its wait.
pub(crate) struct Body {
    /// `None` for an answer that has no body: to a `HEAD`, or a `1xx`, `204`
    /// or `304`.
    reader: Option<ureq::BodyReader<'static>>,
    what: String,
    max_bytes: Option<u64>,
    read: u64,
    deadline: Option<(Instant, Duration)>,
    idle: Option<Duration>,
}

impl Body {
    /// Up to `buf.len()` more bytes of the body, `0` at its end.
    pub(crate) fn read(&mut self, buf: &mut [u8]) -> std::result::Result<usize, ReadError> {
        let Some(reader) = &mut self.reader else {
            return Ok(0);
        };
        let what = &self.what;
        let n = loop {
            match reader.read(buf) {
                Ok(n) => break n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    // Back to the `ureq::Error` it wraps, so a timeout is
                    // recognised and the text is what reading whole gave.
                    let e = ureq::Error::from(e);
                    let e = timed_out(&e, self.deadline)
                        .or_else(|| went_silent(&e, self.idle))
                        .unwrap_or_else(|| e.to_string());
                    return Err(ReadError::Other(format!("{what}: reading the body: {e}")));
                }
            }
        };
        self.read += n as u64;
        if let Some(max_bytes) = self.max_bytes
            && self.read > max_bytes
        {
            return Err(ReadError::TooLarge(format!(
                "{what}: the body is larger than the {max_bytes} byte limit"
            )));
        }
        Ok(n)
    }
}

/// Send `req`, following redirects as the module docs describe. Contacts
/// the network: never call it from an op's `check` (vision 12).
pub(crate) fn send(req: Outgoing<'_>) -> Result<Incoming> {
    send_with(agent(), req)
}

/// [`send`] on a given agent.
fn send_with(agent: &ureq::Agent, req: Outgoing<'_>) -> Result<Incoming> {
    let Outgoing {
        mut method,
        mut url,
        mut headers,
        mut body,
        follow,
        timeout,
    } = req;
    let first = format!("{method} {}", mask_url(&url));
    let (deadline, idle) = match timeout {
        Timeout::Total(d) => (Some((Instant::now() + d, d)), None),
        Timeout::Head(d) => (None, Some(d)),
    };
    let mut hops = 0;
    loop {
        let what = format!("{method} {}", mask_url(&url));
        let resp = hop(
            agent,
            &method,
            &url,
            &headers,
            body.map(|(b, _)| b),
            timeout,
            deadline,
        )
        .map_err(|e| Error::msg(format!("{what}: {e}")))?;
        let status = resp.status().as_u16();
        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if follow && let Some(location) = location {
            let secret_body = body.is_some_and(|(_, secret)| secret);
            let next = follow_redirect(&method, &url, &headers, secret_body, status, &location)
                .map_err(|e| Error::msg(format!("{what}: {e}")))?;
            if let Some(next) = next {
                // The server can name credentials of its own.
                register_userinfo(&next.url);
                if hops == MAX_REDIRECTS {
                    bail!(
                        "{first}: stopped after {MAX_REDIRECTS} redirects; the last pointed at {}",
                        mask_url(&next.url)
                    );
                }
                hops += 1;
                if !next.keep_body {
                    body = None;
                }
                (method, url, headers) = (next.method, next.url, next.headers);
                continue;
            }
        }
        let headers = resp
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_ascii_lowercase(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        return Ok(Incoming {
            status,
            headers,
            url: mask_url(&url),
            what: first,
            head: method == Method::HEAD,
            deadline,
            idle,
            resp,
        });
    }
}

/// The request a redirect leads to.
#[derive(Debug)]
pub(crate) struct Next {
    pub(crate) method: Method,
    pub(crate) url: String,
    pub(crate) headers: Vec<HeaderSpec>,
    /// Whether the body goes with it (`307`, `308`, or a `GET`/`HEAD`
    /// that had none).
    pub(crate) keep_body: bool,
}

/// Decide a redirect: `None` when `status` is not one to follow, the next
/// request when it is, and why not when it is refused. Pure: everything the
/// module docs promise about redirects is decided here, and the loop in
/// [`send`] only carries it out.
pub(crate) fn follow_redirect(
    method: &Method,
    url: &str,
    headers: &[HeaderSpec],
    secret_body: bool,
    status: u16,
    location: &str,
) -> std::result::Result<Option<Next>, String> {
    let Some((next_method, keep_body)) = redirect_method(status, method) else {
        return Ok(None);
    };
    let next = resolve_location(url, location)
        .map_err(|e| format!("redirect to `{}`: {e}", mask_url(location)))?;
    validate_url(&next).map_err(|e| format!("redirect refused: {e}"))?;
    let secret_body = keep_body && secret_body;
    let attached =
        headers.iter().any(HeaderSpec::is_credential) || secret_body || userinfo(url).is_some();
    let err = |e: Error| e.to_string();
    if let Some(why) = refuse_redirect(url, &next, attached, secret_body).map_err(err)? {
        return Err(why);
    }
    let mut headers = headers.to_vec();
    let (from, to) = (
        Origin::of(url).map_err(err)?,
        Origin::of(&next).map_err(err)?,
    );
    if from != to {
        headers.retain(|h| !h.is_credential());
    }
    if from.host != to.host {
        headers.retain(|h| !h.name.eq_ignore_ascii_case("host"));
    }
    if !keep_body {
        headers.retain(|h| !h.name.eq_ignore_ascii_case("content-type"));
    }
    Ok(Some(Next {
        method: next_method,
        url: next,
        headers,
        keep_body,
    }))
}

/// One exchange, no redirect followed.
fn hop(
    agent: &ureq::Agent,
    method: &Method,
    url: &str,
    headers: &[HeaderSpec],
    body: Option<&[u8]>,
    timeout: Timeout,
    deadline: Option<(Instant, Duration)>,
) -> std::result::Result<http::Response<ureq::Body>, String> {
    let mut builder = http::Request::builder().method(method.clone()).uri(url);
    for h in headers {
        let (name, value) = h.to_wire()?;
        builder = builder.header(name, value);
    }
    let remaining = match deadline {
        Some((at, total)) => {
            let left = at.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("timed out after {total:?}"));
            }
            Some(left)
        }
        None => None,
    };
    let result = match body {
        Some(bytes) => run(agent, builder.body(bytes), timeout, remaining)?,
        None => run(agent, builder.body(()), timeout, remaining)?,
    };
    result.map_err(|e| {
        timed_out(&e, deadline)
            .or_else(|| untrusted_certificate(&e))
            .unwrap_or_else(|| e.to_string())
    })
}

/// A certificate that failed verification, with what to do about it.
fn untrusted_certificate(e: &ureq::Error) -> Option<String> {
    let tls = match e {
        ureq::Error::Rustls(t) => t,
        ureq::Error::Io(io) => io.get_ref()?.downcast_ref::<rustls::Error>()?,
        _ => return None,
    };
    match tls {
        rustls::Error::InvalidCertificate(why) => Some(format!(
            "the server's TLS certificate failed verification ({why:?}): it is not trusted \
             by Mozilla's roots (self-signed, or from a private CA?), has expired, or names \
             another host. Verification is never skipped; for an admin API on the target \
             itself, use http://127.0.0.1"
        )),
        _ => None,
    }
}

/// Run one built request on `agent` with its timeouts.
fn run<B: ureq::AsSendBody>(
    agent: &ureq::Agent,
    req: std::result::Result<http::Request<B>, http::Error>,
    timeout: Timeout,
    remaining: Option<Duration>,
) -> std::result::Result<std::result::Result<http::Response<ureq::Body>, ureq::Error>, String> {
    let req = req.map_err(|e| e.to_string())?;
    let config = agent.configure_request(req).timeout_global(remaining);
    let config = match timeout {
        // ureq's body timeout is for the whole body. `timeout_per_read` is
        // for each read of the socket, under the TLS, so a body that keeps
        // arriving is never cut; it cannot come before the other two, which
        // are as long and started earlier.
        Timeout::Head(d) => config
            .timeout_connect(Some(d))
            .timeout_recv_response(Some(d))
            .timeout_per_read(Some(d)),
        Timeout::Total(_) => config,
    };
    Ok(agent.run(config.build()))
}

/// A global-deadline error says what the deadline was, rather than ureq's
/// name for the phase it happened to fall in.
fn timed_out(e: &ureq::Error, deadline: Option<(Instant, Duration)>) -> Option<String> {
    match (e, deadline) {
        (ureq::Error::Timeout(_), Some((_, total))) => Some(format!(
            "timed out after {total:?} (the whole request, body included; raise it with .timeout())"
        )),
        _ => None,
    }
}

/// A wait for the body that [`Timeout::Head`] cut says how long the server
/// was silent, rather than ureq's `per read`.
fn went_silent(e: &ureq::Error, idle: Option<Duration>) -> Option<String> {
    match (e, idle) {
        (ureq::Error::Timeout(ureq::Timeout::PerRead), Some(d)) => Some(format!(
            "timed out: no data from the server for {d:?} (the timeout bounds each wait for the body; raise it with .timeout())"
        )),
        _ => None,
    }
}

/// `text` as one line: control characters escaped (`\u{1b}`), every run of
/// whitespace a single space. Only the first `max` bytes of that, then
/// `...` when it was cut, so the result is at most `max + 3` bytes. The cut
/// falls before a character, an escape or a `<secret>` that would not fit
/// whole, and `text` is read only as far as the cut.
///
/// How a message quotes something a server sent, so that a body of any
/// size makes a short message. Text that may hold a secret goes through
/// [`rustible_sdk::mask::apply_prefix`] first.
pub fn one_line(text: &str, max: usize) -> String {
    match squash(text, max) {
        (line, true) => line + "...",
        (line, false) => line,
    }
}

/// [`one_line`] without the `...`: the line, and whether it was cut.
fn squash(text: &str, max: usize) -> (String, bool) {
    let mut out = String::new();
    let mut space = false;
    let mut escape = String::new();
    let mut utf8 = [0; 4];
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if c.is_whitespace() {
            space = !out.is_empty();
            rest = &rest[c.len_utf8()..];
            continue;
        }
        if space {
            if out.len() + 1 > max {
                return (out, true);
            }
            out.push(' ');
            space = false;
        }
        // What goes out for the text at the front, and how much text that is.
        let (piece, read) = if rest.starts_with(mask::PLACEHOLDER) {
            (mask::PLACEHOLDER, mask::PLACEHOLDER.len())
        } else if c.is_control() {
            escape.clear();
            escape.extend(c.escape_default());
            (escape.as_str(), c.len_utf8())
        } else {
            (&*c.encode_utf8(&mut utf8), c.len_utf8())
        };
        if out.len() + piece.len() > max {
            return (out, true);
        }
        out.push_str(piece);
        rest = &rest[read..];
    }
    (out, false)
}

// ---- pure ----

/// Register the secret in a URL's userinfo with the run's masker: the
/// password of a `user:pass@`, or a lone user part (often the token itself),
/// and the base64 of the whole pair, which is what `ureq` sends
/// (`Authorization: Basic`). Each as written and percent-decoded: the server
/// reads the password decoded, and which pair `ureq` encodes depends on its
/// version (`ureq-proto` 0.6.2 the one as written, 0.7.3 the decoded one).
/// The user name beside a password is not a secret, and is not registered.
pub(crate) fn register_userinfo(url: &str) {
    let Some(info) = userinfo(url) else {
        return;
    };
    let secret = info.split_once(':').map_or(info, |(_, password)| password);
    mask::register(secret);
    // Each made a `Secret`, which registers it, and wipes it when dropped.
    let mut decoded = Vec::with_capacity(secret.len());
    decoded.extend(percent_decode(secret));
    let _ = Secret::new(decoded);
    // A lone user is sent with an empty password: `user:`. The pair is
    // encoded as it is read, never held in clear: a `Secret` of it would
    // mask `root:` in every output, for a `root:@` in the URL.
    let colon = if info.contains(':') { "" } else { ":" };
    let _ = Secret::new(base64(info.bytes().chain(colon.bytes())));
    let _ = Secret::new(base64(percent_decode(info).chain(colon.bytes())));
}

/// `%XX` decoded, everything else as it is. Never more bytes than `s` has.
fn percent_decode(s: &str) -> impl Iterator<Item = u8> + Clone + '_ {
    let hex = |c: u8| char::from(c).to_digit(16);
    let mut rest = s.as_bytes();
    std::iter::from_fn(move || {
        if let [b'%', hi, lo, after @ ..] = rest
            && let (Some(hi), Some(lo)) = (hex(*hi), hex(*lo))
        {
            rest = after;
            return Some((hi * 16 + lo) as u8);
        }
        let (first, after) = rest.split_first()?;
        rest = after;
        Some(*first)
    })
}

/// The URL's `user:pass` (or `user`), if it has one.
pub(crate) fn userinfo(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (info, _) = rest[..end].rsplit_once('@')?;
    Some(info)
}

/// `url` with any userinfo masked, as Ansible's `uri` masks it:
/// `https://user:********@host/`, or `https://********@host/` when there is
/// no password (a lone user part is often the token itself). Every message
/// and diff that names a URL goes through this.
pub fn mask_url(url: &str) -> String {
    let Some(info) = userinfo(url) else {
        return url.to_string();
    };
    // The userinfo starts right after `://`.
    let at = url.find("://").expect("userinfo found one") + 3;
    let masked = match info.split_once(':') {
        Some((user, _)) => format!("{user}:********"),
        None => "********".to_string(),
    };
    format!("{}{masked}{}", &url[..at], &url[at + info.len()..])
}

/// Scheme, host and port: what a redirect must keep for credentials to
/// follow it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Origin {
    scheme: String,
    host: String,
    port: u16,
}

impl Origin {
    pub(crate) fn of(url: &str) -> Result<Origin> {
        let uri: http::Uri = url
            .parse()
            .map_err(|e| Error::msg(format!("`{}` is not a valid URL: {e}", mask_url(url))))?;
        let scheme = uri.scheme_str().unwrap_or_default().to_ascii_lowercase();
        let host = uri
            .host()
            .ok_or_else(|| Error::msg(format!("`{}` names no host", mask_url(url))))?
            .to_ascii_lowercase();
        let port = uri
            .port_u16()
            .unwrap_or(if scheme == "https" { 443 } else { 80 });
        Ok(Origin { scheme, host, port })
    }
}

/// Why a redirect from `from` to `to` is refused, if it is: a downgrade
/// from `https://` to `http://` while a credential is attached, or a secret
/// body that a `307`/`308` would resend to another origin.
pub(crate) fn refuse_redirect(
    from: &str,
    to: &str,
    attached: bool,
    secret_body: bool,
) -> Result<Option<String>> {
    let (a, b) = (Origin::of(from)?, Origin::of(to)?);
    if attached && a.scheme == "https" && b.scheme == "http" {
        return Ok(Some(format!(
            "refusing the redirect from {} to {}: it leaves https for plain http while a secret \
             or a credential is attached; ask for the https URL, or send no secret",
            mask_url(from),
            mask_url(to)
        )));
    }
    if secret_body && a != b {
        return Ok(Some(format!(
            "refusing the redirect from {} to {}: it would send the secret body to another \
             origin; request the final URL directly",
            mask_url(from),
            mask_url(to)
        )));
    }
    Ok(None)
}

/// The method a redirect with this status continues with, and whether the
/// body goes with it; `None` for a status that is not a redirect to follow.
pub(crate) fn redirect_method(status: u16, method: &Method) -> Option<(Method, bool)> {
    let read = *method == Method::GET || *method == Method::HEAD;
    match status {
        301 | 302 if read => Some((method.clone(), true)),
        301 | 302 => Some((Method::GET, false)),
        303 if *method == Method::HEAD => Some((Method::HEAD, false)),
        303 => Some((Method::GET, false)),
        307 | 308 => Some((method.clone(), true)),
        _ => None,
    }
}

/// Resolve a `Location` against the URL that sent it (RFC 3986 section 5),
/// dropping any fragment.
pub(crate) fn resolve_location(base: &str, location: &str) -> std::result::Result<String, String> {
    let location = location.trim();
    let location = location.split('#').next().unwrap_or_default();
    let (scheme, rest) = base
        .split_once("://")
        .ok_or_else(|| format!("`{}` has no scheme", mask_url(base)))?;
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let tail = &rest[auth_end..];
    let tail = tail.split('#').next().unwrap_or_default();
    let (path, _query) = tail.split_once('?').unwrap_or((tail, ""));

    let has_scheme = location.split_once(':').is_some_and(|(s, _)| {
        !s.is_empty()
            && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    });
    if has_scheme {
        return Ok(location.to_string());
    }
    if let Some(net) = location.strip_prefix("//") {
        return Ok(format!("{scheme}://{net}"));
    }
    if location.is_empty() {
        return Ok(format!("{scheme}://{authority}{}", tail));
    }
    if location.starts_with('?') {
        return Ok(format!("{scheme}://{authority}{path}{location}"));
    }
    let (loc_path, loc_query) = match location.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (location, None),
    };
    let merged = if loc_path.starts_with('/') {
        loc_path.to_string()
    } else {
        let dir = match path.rfind('/') {
            Some(i) => &path[..=i],
            None => "/",
        };
        format!("{dir}{loc_path}")
    };
    let mut out = format!("{scheme}://{authority}{}", remove_dot_segments(&merged));
    if let Some(q) = loc_query {
        out.push('?');
        out.push_str(q);
    }
    Ok(out)
}

/// RFC 3986 section 5.2.4, on a path that starts with `/`.
fn remove_dot_segments(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    for (i, seg) in segments.iter().enumerate() {
        let last = i + 1 == segments.len();
        match *seg {
            "." => {
                if last {
                    out.push("");
                }
            }
            ".." => {
                out.pop();
                if last {
                    out.push("");
                }
            }
            s => out.push(s),
        }
    }
    format!("/{}", out.join("/"))
}

/// Standard base64 with padding, for `Authorization: Basic`. The buffer is
/// allocated once, at its full size, so none is freed with a secret in it.
pub(crate) fn base64(bytes: impl IntoIterator<Item: Borrow<u8>, IntoIter: Clone>) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = bytes.into_iter().map(|b| *b.borrow());
    let mut out = String::with_capacity(bytes.clone().count().div_ceil(3) * 4);
    while let Some(first) = bytes.next() {
        let chunk = [Some(first), bytes.next(), bytes.next()];
        let n = chunk
            .iter()
            .fold(0, |n, b| n << 8 | u32::from(b.unwrap_or(0)));
        let filled = chunk.iter().flatten().count();
        for i in 0..4 {
            if i <= filled {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;

    use super::super::test_server::{serve, serve_tls_record};
    use super::*;

    /// A `GET` of `url` as [`Download`](super::super::Download) sends it,
    /// the certificate not verified: the status is a 200, and this is its
    /// body or the error.
    fn get(url: &str, timeout: Duration) -> std::result::Result<Vec<u8>, String> {
        let agent = agent_with(
            ureq::tls::TlsConfig::builder()
                .unversioned_rustls_crypto_provider(crate::tls::provider())
                .disable_verification(true)
                .build(),
            None,
        );
        let resp = send_with(
            &agent,
            Outgoing {
                method: Method::GET,
                url: url.to_string(),
                headers: vec![],
                body: None,
                follow: true,
                timeout: Timeout::Head(timeout),
            },
        )
        .map_err(|e| e.to_string())?;
        assert_eq!(resp.status, 200);
        resp.read(None).map_err(|e| Error::from(e).to_string())
    }

    const SIZED: &str = "HTTP/1.1 200 OK\r\nContent-Length: 16000\r\n\r\n";
    const UNSIZED: &str = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";

    /// #112 over TLS: the timeout bounds each wait for bytes from the
    /// socket, not the arrival of a whole TLS record, of which rustls
    /// returns nothing until all of it is there. Here a record takes four
    /// times the timeout to arrive, a piece every 60 ms, and is read whole.
    #[test]
    fn a_tls_record_that_keeps_arriving_is_not_cut() {
        let body = vec![b'x'; 16_000];
        let url = serve_tls_record(SIZED, body.clone(), |socket, record, _| {
            for piece in record.chunks(record.len().div_ceil(20)) {
                std::thread::sleep(Duration::from_millis(60));
                socket.write_all(piece).unwrap();
            }
        });
        let started = Instant::now();
        assert_eq!(get(&url, Duration::from_millis(300)).unwrap(), body);
        assert!(started.elapsed() > Duration::from_millis(900));
    }

    /// #112 over TLS: a server that goes silent in the middle of a record
    /// fails the read, and the error says for how long it was silent.
    #[test]
    fn a_tls_record_that_stalls_fails() {
        let url = serve_tls_record(SIZED, vec![b'x'; 16_000], |socket, record, _| {
            socket.write_all(&record[..record.len() / 2]).unwrap();
            // Silent, and open, until the client gives up.
            let _ = socket.set_read_timeout(Some(Duration::from_secs(10)));
            let _ = socket.read(&mut [0; 1]);
        });
        let started = Instant::now();
        assert_eq!(
            get(&url, Duration::from_millis(300)).unwrap_err(),
            format!(
                "GET {url}: reading the body: timed out: no data from the server for 300ms \
                 (the timeout bounds each wait for the body; raise it with .timeout())"
            )
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// #112 over TLS: a body that only the end of the connection ends is
    /// whole at a `close_notify`, and cut short without one, which rustls
    /// alone can tell: the socket closes cleanly both times.
    #[test]
    fn an_unsized_tls_body_is_whole_only_at_a_close_notify() {
        let body = vec![b'x'; 1000];
        let url = serve_tls_record(UNSIZED, body.clone(), |socket, record, close_notify| {
            socket.write_all(record).unwrap();
            socket.write_all(close_notify).unwrap();
        });
        assert_eq!(get(&url, Duration::from_secs(10)).unwrap(), body);

        let url = serve_tls_record(UNSIZED, body, |socket, record, _| {
            socket.write_all(record).unwrap();
        });
        let e = get(&url, Duration::from_secs(10)).unwrap_err();
        assert!(
            e.starts_with(&format!(
                "GET {url}: reading the body: io: the connection ended without a TLS \
                 close_notify before the response was complete ("
            )),
            "{e}"
        );
    }

    /// A server that takes the connection and says nothing fails in the
    /// phase it stalled, the TLS handshake or the response head, and not as
    /// a wait for the body, though all three have the same timeout.
    #[test]
    fn a_stall_before_the_body_names_its_phase() {
        // Never accepted: the kernel completes the connection by itself.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = silent.local_addr().unwrap();
        for (scheme, phase) in [("https", "connect"), ("http", "receive response")] {
            let url = format!("{scheme}://{at}/");
            let started = Instant::now();
            assert_eq!(
                get(&url, Duration::from_millis(300)).unwrap_err(),
                format!("GET {url}: timeout: {phase}")
            );
            assert!(started.elapsed() < Duration::from_secs(5), "{scheme}");
        }
    }

    /// A proxy that answers with the request it was sent, its own
    /// credentials included, does not put them into the error that quotes
    /// it: the header is masked as `ureq` sent it, however they are spelled.
    #[test]
    fn a_proxys_credentials_are_masked_as_they_are_sent() {
        let masked = |text: &str| mask::apply_prefix(1000, |_| text).0;
        for (scheme, userinfo) in [
            ("http://", "ann:n0t-the-proxys"),
            ("http://", "ann:n0t%40the%3Aproxys%25"),
            ("http://", "n0t-the-proxys-t0ken"),
            // `ureq` takes a proxy without a scheme for an `http://` one.
            ("", "ann:n0t-the-proxys-either"),
        ] {
            let echo = vec![("X-Echo", String::new())];
            let server = serve(vec![("http://web.example/", 407, echo, vec![])]);
            let at = server.url("").replace("http://", "");
            let proxy = ureq::Proxy::new(&format!("{scheme}{userinfo}@{at}")).unwrap();
            let agent = agent_with(ureq::tls::TlsConfig::default(), Some(proxy));
            let answer = send_with(
                &agent,
                Outgoing {
                    method: Method::GET,
                    url: "http://web.example/".to_string(),
                    headers: vec![],
                    body: None,
                    follow: true,
                    timeout: Timeout::Total(Duration::from_secs(10)),
                },
            );
            let seen = server.seen();
            let sent = seen[0].header("proxy-authorization").expect("credentials");
            assert_eq!(masked(sent), "Basic <secret>", "{userinfo}: {sent}");
            // Before 3.6.1, `ureq` asks the proxy for a tunnel (`CONNECT`)
            // and says only the status it answered with.
            let quoted = match answer {
                Ok(resp) => resp.snippet(1000),
                Err(e) => e.to_string(),
            };
            let pair = sent.strip_prefix("Basic ").unwrap();
            assert!(!quoted.contains(pair), "{userinfo}: {quoted}");
        }
    }

    // ---- pure ----

    #[test]
    fn userinfo_is_masked_everywhere_it_can_be() {
        assert_eq!(mask_url("http://h/x"), "http://h/x");
        assert_eq!(
            mask_url("https://bob:hunter2@h:8384/rest?x=1"),
            "https://bob:********@h:8384/rest?x=1"
        );
        assert_eq!(mask_url("https://tok3n@h/"), "https://********@h/");
        // An `@` after the authority is not userinfo.
        assert_eq!(mask_url("http://h/a@b"), "http://h/a@b");
        assert_eq!(mask_url("http://h?q=a@b"), "http://h?q=a@b");
        // The last `@` in the authority ends the userinfo.
        assert_eq!(mask_url("http://a@b:c@h/"), "http://a@b:********@h/");
        // The user part may also appear in the scheme or the host.
        assert_eq!(mask_url("http://h@h/"), "http://********@h/");
    }

    /// The pair is registered encoded, as written and decoded, and never in
    /// clear: with an empty password, or a lone user, it is a user name and
    /// a colon, which ordinary output is full of.
    #[test]
    fn a_urls_basic_pair_is_registered_encoded_only() {
        let masked = |text: &str| mask::apply_prefix(1000, |_| text).0;
        for (userinfo, pairs) in [
            ("root:", ["root:", "root:"]),
            ("bob", ["bob:", "bob:"]),
            (
                "al%69ce:n0t%2Dreal",
                ["al%69ce:n0t%2Dreal", "alice:n0t-real"],
            ),
            // Only what is an escape is decoded, and not to text at that.
            ("eve:%zz%4%FF", ["eve:%zz%4%FF", "eve:%zz%4\u{FF}"]),
        ] {
            register_userinfo(&format!("http://{userinfo}@h/"));
            for pair in pairs {
                let latin1: Vec<u8> = pair.chars().map(|c| c as u8).collect();
                assert_eq!(masked(&base64(&latin1)), "<secret>", "{pair}");
            }
        }
        for text in ["root: denied", "bob: denied", "alice: denied"] {
            assert_eq!(masked(text), text);
        }
        assert_eq!(masked("alice:n0t-real"), "alice:<secret>");
    }

    #[test]
    fn origin_is_scheme_host_and_port() {
        let o = |u| Origin::of(u).unwrap();
        assert_eq!(o("http://H/x"), o("http://h:80/y"));
        assert_eq!(o("https://h/x"), o("https://u:p@h:443/"));
        assert_ne!(o("http://h/"), o("https://h/"));
        assert_ne!(o("http://h:8080/"), o("http://h/"));
        assert_ne!(o("http://a/"), o("http://b/"));
    }

    #[test]
    fn redirect_methods_follow_browsers_and_curl() {
        let g = Method::GET;
        let h = Method::HEAD;
        let p = Method::POST;
        let patch = Method::PATCH;
        assert_eq!(redirect_method(301, &g), Some((g.clone(), true)));
        assert_eq!(redirect_method(302, &h), Some((h.clone(), true)));
        assert_eq!(redirect_method(301, &p), Some((g.clone(), false)));
        assert_eq!(redirect_method(302, &patch), Some((g.clone(), false)));
        assert_eq!(redirect_method(303, &p), Some((g.clone(), false)));
        assert_eq!(redirect_method(303, &g), Some((g.clone(), false)));
        assert_eq!(redirect_method(303, &h), Some((h.clone(), false)));
        assert_eq!(redirect_method(307, &p), Some((p.clone(), true)));
        assert_eq!(redirect_method(308, &patch), Some((patch.clone(), true)));
        for not in [200, 204, 300, 304, 305, 404] {
            assert_eq!(redirect_method(not, &g), None, "{not}");
        }
    }

    #[test]
    fn a_downgrade_is_refused_only_with_a_credential_attached() {
        let why = refuse_redirect("https://h/a", "http://h/b", true, false)
            .unwrap()
            .unwrap();
        assert!(why.contains("https://h/a to http://h/b"), "{why}");
        assert!(why.contains("plain http"), "{why}");
        // Masked in the message.
        let why = refuse_redirect("https://u:pw@h/a", "http://h/b", true, false)
            .unwrap()
            .unwrap();
        assert!(why.contains("https://u:********@h/a"), "{why}");
        assert!(!why.contains("pw"), "{why}");
        assert_eq!(
            refuse_redirect("https://h/a", "http://h/b", false, false).unwrap(),
            None
        );
        assert_eq!(
            refuse_redirect("http://h/a", "https://h/b", true, false).unwrap(),
            None,
            "an upgrade is fine"
        );
        assert_eq!(
            refuse_redirect("https://h/a", "https://other/b", true, false).unwrap(),
            None,
            "another origin drops the credentials instead"
        );
        // A secret body is never resent to another origin.
        assert!(
            refuse_redirect("http://h/a", "http://other/b", true, true)
                .unwrap()
                .unwrap()
                .contains("secret body")
        );
        assert_eq!(
            refuse_redirect("http://h/a", "http://h/b", true, true).unwrap(),
            None
        );
    }

    fn headers() -> Vec<HeaderSpec> {
        vec![
            HeaderSpec {
                name: "X-API-Key".into(),
                value: Field::Secret(Secret::new("k3y")),
            },
            HeaderSpec {
                name: "Authorization".into(),
                value: Field::Secret(Secret::new("Bearer t")),
            },
            HeaderSpec {
                name: "Cookie".into(),
                value: Field::Plain("s=1".into()),
            },
            HeaderSpec {
                name: "proxy-authorization".into(),
                value: Field::Plain("Basic cHJveHk6cHc=".into()),
            },
            HeaderSpec {
                name: "Accept".into(),
                value: Field::Plain("application/json".into()),
            },
            HeaderSpec {
                name: "Content-Type".into(),
                value: Field::Plain("application/json".into()),
            },
        ]
    }

    fn names(next: &Next) -> Vec<&str> {
        next.headers.iter().map(|h| h.name.as_str()).collect()
    }

    /// The redirect decision on its own, every rule of it, with no socket:
    /// what the loopback tests in `request.rs` see end to end, and the
    /// `https://` cases they cannot reach without a TLS server.
    #[test]
    fn a_redirect_to_another_origin_drops_every_credential() {
        let get = Method::GET;
        let next = follow_redirect(&get, "http://a/x", &headers(), false, 302, "http://b/y")
            .unwrap()
            .unwrap();
        assert_eq!(next.url, "http://b/y");
        assert_eq!(names(&next), ["Accept", "Content-Type"]);
        // Another port is another origin.
        let next = follow_redirect(&get, "http://a/x", &headers(), false, 302, "http://a:81/y")
            .unwrap()
            .unwrap();
        assert_eq!(names(&next), ["Accept", "Content-Type"]);
        // So is another scheme, upgrading.
        let next = follow_redirect(&get, "http://a/x", &headers(), false, 301, "https://a/x")
            .unwrap()
            .unwrap();
        assert_eq!(names(&next), ["Accept", "Content-Type"]);
        // The same origin keeps them all.
        let next = follow_redirect(&get, "http://a/x", &headers(), false, 307, "/y")
            .unwrap()
            .unwrap();
        assert_eq!(next.url, "http://a/y");
        assert_eq!(next.headers.len(), 6);
    }

    /// A `Host` header names a site of the host it was set for: another
    /// host is not asked for it, and the same one still is, on another
    /// scheme or port too.
    #[test]
    fn a_redirect_to_another_host_drops_the_host_header() {
        let plain = |name: &str, value: &str| HeaderSpec {
            name: name.into(),
            value: Field::Plain(value.into()),
        };
        let given = [plain("hOsT", "site.example"), plain("Accept", "*/*")];
        let go = |from: &str, headers: &[HeaderSpec], status: u16, location: &str| {
            follow_redirect(&Method::GET, from, headers, false, status, location)
                .unwrap()
                .unwrap()
        };
        for (location, kept) in [
            ("http://b/y", false),
            ("//b/y", false),
            ("https://b/y", false),
            ("http://sub.a/y", false),
            ("/y", true),
            ("http://A/y", true),
            ("https://a/y", true),
            ("http://a:81/y", true),
        ] {
            for status in [302, 307] {
                let next = go("http://a/x", &given, status, location);
                let want: &[&str] = if kept {
                    &["hOsT", "Accept"]
                } else {
                    &["Accept"]
                };
                assert_eq!(names(&next), want, "{status} {location}");
            }
        }
        // Dropped, it stays dropped, back on the first host too.
        let there = go("http://a/x", &given, 302, "http://b/y");
        let back = go(&there.url, &there.headers, 302, "http://a/z");
        assert_eq!(names(&back), ["Accept"]);
    }

    #[test]
    fn a_downgrade_with_a_credential_attached_is_refused() {
        let get = Method::GET;
        let err =
            follow_redirect(&get, "https://u:pw@a/x", &[], false, 302, "http://a/y").unwrap_err();
        assert!(
            err.contains("https://u:********@a/x to http://a/y"),
            "{err}"
        );
        let err =
            follow_redirect(&get, "https://a/x", &headers(), false, 302, "http://b/y").unwrap_err();
        assert!(err.contains("leaves https for plain http"), "{err}");
        // Nothing secret attached: followed.
        let plain = &headers()[4..];
        assert!(
            follow_redirect(&get, "https://a/x", plain, false, 302, "http://a/y")
                .unwrap()
                .is_some()
        );
        // A secret body that a 307 would resend counts; one a 303 drops
        // does not.
        let post = Method::POST;
        assert!(follow_redirect(&post, "https://a/x", plain, true, 307, "http://a/y").is_err());
        let next = follow_redirect(&post, "https://a/x", plain, true, 303, "http://a/y")
            .unwrap()
            .unwrap();
        assert_eq!((&next.method, next.keep_body), (&Method::GET, false));
        assert_eq!(names(&next), ["Accept"], "no body, so no Content-Type");
    }

    #[test]
    fn a_redirect_that_is_not_one_or_leaves_http_is_not_followed() {
        let get = Method::GET;
        assert!(
            follow_redirect(&get, "http://a/", &headers(), false, 200, "/x")
                .unwrap()
                .is_none()
        );
        assert!(
            follow_redirect(&get, "http://a/", &headers(), false, 304, "/x")
                .unwrap()
                .is_none()
        );
        let err = follow_redirect(
            &get,
            "http://a/",
            &headers(),
            false,
            302,
            "file:///etc/passwd",
        )
        .unwrap_err();
        assert!(err.contains("redirect refused"), "{err}");
    }

    #[test]
    fn locations_resolve_against_the_url_that_sent_them() {
        let r = |b, l| resolve_location(b, l).unwrap();
        assert_eq!(r("http://h/a/b?q", "https://x/y"), "https://x/y");
        assert_eq!(r("https://h/a/b", "//x:81/y"), "https://x:81/y");
        assert_eq!(r("http://h:8/a/b?q", "/c"), "http://h:8/c");
        assert_eq!(r("http://h/a/b?q", "c?d=1"), "http://h/a/c?d=1");
        assert_eq!(r("http://h/a/b", "../c"), "http://h/c");
        assert_eq!(r("http://h/a/b/", "./c"), "http://h/a/b/c");
        assert_eq!(r("http://h", "c"), "http://h/c");
        assert_eq!(r("http://h/a?x", "?y"), "http://h/a?y");
        assert_eq!(r("http://h/a#f", "/b#g"), "http://h/b");
        assert_eq!(r("http://u:p@h/a", "/b"), "http://u:p@h/b");
        assert_eq!(r("http://h/a", "ftp://x/"), "ftp://x/");
    }

    #[test]
    fn credential_headers_are_known_by_type_and_by_name() {
        let h = |n: &str, v: Field| HeaderSpec {
            name: n.into(),
            value: v,
        };
        assert!(h("X-API-Key", Field::Secret(Secret::new("k"))).is_credential());
        assert!(h("authorization", Field::Plain("Bearer x".into())).is_credential());
        assert!(h("Cookie", Field::Plain("a=b".into())).is_credential());
        assert!(!h("Accept", Field::Plain("*/*".into())).is_credential());
    }

    /// Text outside ASCII is a header value like any other, sent as its
    /// UTF-8 bytes; a line break or a control character is still refused,
    /// next to such text too.
    #[test]
    fn a_header_value_is_its_utf_8_bytes_and_holds_no_control_character() {
        let wire = |value: Field| {
            let name = "X-Name".into();
            HeaderSpec { name, value }.to_wire().map(|(_, v)| v)
        };
        // Each is registered with the process's masker: none may be text that
        // another test shows.
        for text in ["clé-n0t-réal", "☕ n0t-réal", "n0t\tréal"] {
            let plain = wire(Field::Plain(text.into())).unwrap();
            assert_eq!(plain.as_bytes(), text.as_bytes());
            let secret = wire(Field::Secret(Secret::new(text))).unwrap();
            assert_eq!(secret.as_bytes(), text.as_bytes());
            assert!(secret.is_sensitive());
        }
        for text in ["a\nb", "clé\r\nX-Other: 1", "a\0b", "é\x1b", "\x7f"] {
            assert_eq!(
                wire(Field::Plain(text.into())).unwrap_err(),
                "the value of header `X-Name` is not a valid header value \
                 (a line break, or a control character)",
                "{text:?}"
            );
            assert_eq!(
                wire(Field::Secret(Secret::new(text))).unwrap_err(),
                "the secret for header `X-Name` is not a valid header value \
                 (a line break, or a control character)",
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_failed_certificate_check_says_what_to_do() {
        use rustls::CertificateError;
        let bad = || rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer);
        // As ureq reports a handshake failure: inside an I/O error.
        let io = ureq::Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, bad()));
        let direct = ureq::Error::Rustls(bad());
        for e in [io, direct] {
            let m = untrusted_certificate(&e).unwrap();
            assert!(m.contains("UnknownIssuer"), "{m}");
            assert!(m.contains("Mozilla's roots"), "{m}");
            assert!(m.contains("never skipped"), "{m}");
            assert!(m.contains("http://127.0.0.1"), "{m}");
        }
        let other = ureq::Error::Rustls(rustls::Error::HandshakeNotComplete);
        assert_eq!(untrusted_certificate(&other), None);
        let refused = ureq::Error::Io(std::io::ErrorKind::ConnectionRefused.into());
        assert_eq!(untrusted_certificate(&refused), None);
    }

    #[test]
    fn one_line_escapes_controls_and_collapses_whitespace() {
        assert_eq!(one_line("  a\n\n b\t\tc \r\n", 100), "a b c");
        assert_eq!(one_line("a\x1bb\x07", 100), "a\\u{1b}b\\u{7}");
        assert_eq!(one_line("abcdef", 3), "abc...");
        assert_eq!(one_line("ééé", 3), "é...", "cut on a character boundary");
        assert_eq!(one_line("", 3), "");
        assert_eq!(one_line("ab cd", 3), "ab ...");
        assert_eq!(one_line("abc   ", 3), "abc", "trailing space is no cut");
    }

    /// An escape goes in whole or not at all, and a huge input is read only
    /// as far as the cut: the result is at most `max + 3` bytes.
    #[test]
    fn one_line_never_halves_an_escape_and_stops_at_the_cut() {
        assert_eq!(one_line("ab\x1b", 8), "ab\\u{1b}");
        assert_eq!(one_line("ab\x1bc", 8), "ab\\u{1b}...");
        for max in 2..8 {
            assert_eq!(one_line("ab\x1b", max), "ab...", "{max}");
        }
        // A `<secret>` is a piece of its own, too.
        assert_eq!(one_line("ab <secret>", 11), "ab <secret>");
        for max in 3..11 {
            assert_eq!(one_line("ab <secret> c", max), "ab ...", "{max}");
        }
        let huge = format!("{}\x1b", "x".repeat(5 << 20));
        let line = one_line(&huge, 160);
        assert_eq!(line, format!("{}...", "x".repeat(160)));
        let huge = "\x1b".repeat(1 << 20);
        let line = one_line(&huge, 160);
        assert!(line.len() <= 163, "{}", line.len());
        assert!(line.ends_with("}..."), "{line}");
    }

    #[test]
    fn base64_matches_rfc_4648() {
        for (plain, enc) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("martin:secret", "bWFydGluOnNlY3JldA=="),
        ] {
            assert_eq!(base64(plain.as_bytes()), enc);
        }
    }

    #[test]
    fn a_secret_header_value_debugs_as_its_size() {
        let h = HeaderSpec {
            name: "X-API-Key".into(),
            value: Field::Secret(Secret::new("hunter2")),
        };
        let dbg = format!("{h:?}");
        assert!(dbg.contains("<secret, 7 bytes>"), "{dbg}");
        assert!(!dbg.contains("hunter2"), "{dbg}");
    }
}
