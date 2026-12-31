//! [`Request`]: one HTTP request, as a step or from an operation's own
//! code. Ansible's `ansible.builtin.uri`.

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rustible_sdk::mask::{self, PLACEHOLDER};
use rustible_sdk::prelude::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::http::Method;

use super::client::{
    self, Field, HeaderSpec, Outgoing, ReadError, Timeout, base64, mask_url, secret_note,
};
use super::{DEFAULT_TIMEOUT, validate_url};

/// How much of a request body a diff shows before it says it was cut.
const SHOWN_BODY_BYTES: usize = 2048;

/// The largest JSON request body a diff validates and reindents. Above it
/// the body is shown as it is sent. Either way, only the start that is
/// shown is escaped.
const WHOLE_BODY_BYTES: usize = 64 << 10;

/// The deepest JSON a diff reindents; deeper, it is shown as it is sent.
const MAX_REINDENT_DEPTH: usize = 128;

/// How much of an unexpected response's body a status failure quotes.
const QUOTED_BODY_BYTES: usize = 512;

type Predicate = Arc<dyn Fn(&Response) -> bool + Send + Sync>;

/// One HTTP request. Ansible's `ansible.builtin.uri`; the
/// [module docs](super) have the full mapping.
///
/// ```no_run
/// use rustible::prelude::*;
/// use rustible_std::http::{self, json};
/// use serde::Deserialize;
///
/// #[derive(Deserialize)]
/// struct Folder {
///     id: String,
///     #[serde(rename = "type")]
///     kind: String,
/// }
///
/// fn folder(ctx: &mut Ctx, key: &Secret) -> Result<()> {
///     let url = "http://127.0.0.1:8384/rest/config/folders/dcim";
///     // In a block: under --check the GET has no output, and reading it
///     // ends this block rather than the host's dry run.
///     ctx.block("DCIM is receive-only", |ctx| {
///         let got = ctx.step("Read folder", http::Request::get(url).header_secret("X-API-Key", key))?;
///         let folder: Folder = got.json_as()?;
///         if folder.kind != "receiveonly" {
///             ctx.step(
///                 format!("Make {} receive-only", folder.id),
///                 http::Request::patch(url)
///                     .header_secret("X-API-Key", key)
///                     .json(&json!({ "type": "receiveonly" })),
///             )?;
///         }
///         Ok(())
///     })?;
///     Ok(())
/// }
/// # fn main() {}
/// ```
///
/// **Under `--check` nothing is sent**, whatever the method (vision 12): a
/// dry run touches nothing outside the target, and even a `GET` can be
/// logged, rate-limited or billed. `check` contacts nothing in either mode;
/// it validates the request and plans it, so a dry run reports the step
/// `would change` with no output, its diff the method and URL and, on the
/// lines after them (shown at `-v`), the body it would send. A later read
/// of the response ends the enclosing `ctx.block` with a warning, so put
/// the code that reads it in a block.
///
/// **In a real run** `apply` sends it. A `GET`, `HEAD` or `OPTIONS` reports
/// `ok` (with the note `ran, unchanged`): reading changes nothing. Any other
/// method reports `changed`, and is marked as an action, because Rustible
/// cannot know what a `POST` did; [`Request::changed_when`] decides from the
/// response instead, either way. This is a departure from `uri`, which
/// reports `changed: false` for every method.
///
/// **Status.** Any `2xx` is success by default; [`Request::status`] lists
/// the codes to accept instead (Ansible's `status_code`, whose default is
/// `[200]` alone). Anything else fails the step with
/// `<METHOD> <url> returned <code> <reason>, expected <codes>: <the first 512
/// bytes of the body>`.
///
/// **Secrets.** A header given with [`Request::header_secret`], the
/// credentials of [`Request::bearer`] and [`Request::basic_auth`], and a
/// body given with [`Request::body_secret`] show as `<secret, N bytes>` in
/// `Debug`. The diff never names a header or a credential; a `body_secret`
/// shows there as `<secret, N bytes>`. A URL's `user:pass@` shows as
/// `user:********@` wherever the URL is printed. Each of these, the Basic
/// pair as it is encoded, and the URL's password are registered with the
/// run's [masker](rustible_sdk::mask), so every event the run emits shows
/// `<secret>` where one appears, raw, as `.json` writes it, or as `.form`
/// writes it: in a server's answer quoted in a status failure, or in a body
/// the diff shows, masked whole even where the quote or the diff cuts it or
/// escapes its characters. A body given with `.json`, `.form` or `.body` is
/// not a secret, and the diff shows it. For a body that is secret, use
/// [`Request::body_secret`]: to send a password in a JSON body,
/// `.body_secret(&s).content_type("application/json")`.
///
/// **Redirects** are followed for `GET` and `HEAD` and not for anything
/// else (Ansible's `safe`); [`Request::follow_redirects`] changes that. At
/// most ten hops; credentials are dropped when one leaves the scheme, host
/// and port, and a `Host` header when one leaves the host; and a redirect
/// from `https://` to `http://` with a credential attached is refused. The
/// [module docs](super) have the method rules.
///
/// **Limits.** [`Request::timeout`] bounds the whole exchange, redirects
/// and body included, 30 seconds by default as in Ansible. The response
/// body is held in memory, as large as the server sends unless
/// [`Request::max_bytes`] sets a limit. `validate_certs: no` has no
/// equivalent: certificates are always checked against Mozilla's roots.
#[derive(Clone)]
pub struct Request {
    method: String,
    url: String,
    headers: Vec<HeaderSpec>,
    auth: Option<Auth>,
    body: Body,
    content_type: Option<String>,
    status: Option<Vec<u16>>,
    timeout: Duration,
    max_bytes: Option<u64>,
    follow: Option<bool>,
    changed_when: Option<Predicate>,
}

#[derive(Clone)]
enum Auth {
    Bearer(Secret),
    Basic { user: String, password: Secret },
}

#[derive(Clone)]
enum Body {
    None,
    Plain {
        bytes: Vec<u8>,
        kind: Kind,
    },
    Secret(Secret),
    /// A `.json(..)` value that did not serialize, reported at `check`.
    Invalid(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Raw,
    Json,
    Form,
}

/// Text that `Debug` prints as it is, unquoted.
struct Raw(String);

impl fmt::Debug for Raw {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `{:?}` shows what a request *is* without its secrets: the URL masked,
/// a secret header, credential or body as `<secret, N bytes>`, and a plain
/// body as its size.
impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let auth = self.auth.as_ref().map(|a| match a {
            Auth::Bearer(s) => Raw(format!("bearer {}", secret_note(s))),
            Auth::Basic { user, password } => {
                Raw(format!("basic {user:?} {}", secret_note(password)))
            }
        });
        let body = match &self.body {
            Body::None => None,
            Body::Plain { bytes, kind } => Some(Raw(format!("{kind:?}, {} bytes", bytes.len()))),
            Body::Secret(s) => Some(Raw(secret_note(s))),
            Body::Invalid(e) => Some(Raw(format!("invalid: {e}"))),
        };
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("url", &mask_url(&self.url))
            .field("headers", &self.headers)
            .field("auth", &auth)
            .field("body", &body)
            .field("content_type", &self.content_type)
            .field("status", &self.status)
            .field("timeout", &self.timeout)
            .field("max_bytes", &self.max_bytes)
            .field("follow_redirects", &self.follow)
            .field(
                "changed_when",
                &self.changed_when.as_ref().map(|_| "<closure>"),
            )
            .finish()
    }
}

impl Request {
    /// A request with any method: `Request::method("OPTIONS", url)`, or an
    /// extension method such as `PROPFIND`. The name is upper-cased. Only
    /// `GET`, `HEAD` and `OPTIONS` count as reads (see the type's docs).
    pub fn method(method: impl Into<String>, url: impl Into<String>) -> Self {
        let url = url.into();
        client::register_userinfo(&url);
        Request {
            method: method.into().to_ascii_uppercase(),
            url,
            headers: vec![],
            auth: None,
            body: Body::None,
            content_type: None,
            status: None,
            timeout: DEFAULT_TIMEOUT,
            max_bytes: None,
            follow: None,
            changed_when: None,
        }
    }

    /// `GET url`. Reports `ok` in a real run.
    pub fn get(url: impl Into<String>) -> Self {
        Self::method("GET", url)
    }

    /// `HEAD url`. Reports `ok` in a real run; the response has no body.
    pub fn head(url: impl Into<String>) -> Self {
        Self::method("HEAD", url)
    }

    /// `POST url`. Reports `changed` unless [`Request::changed_when`] says.
    pub fn post(url: impl Into<String>) -> Self {
        Self::method("POST", url)
    }

    /// `PUT url`. Reports `changed` unless [`Request::changed_when`] says.
    pub fn put(url: impl Into<String>) -> Self {
        Self::method("PUT", url)
    }

    /// `PATCH url`. Reports `changed` unless [`Request::changed_when`] says.
    pub fn patch(url: impl Into<String>) -> Self {
        Self::method("PATCH", url)
    }

    /// `DELETE url`. Reports `changed` unless [`Request::changed_when`] says.
    pub fn delete(url: impl Into<String>) -> Self {
        Self::method("DELETE", url)
    }

    /// A request header, e.g. `("Accept", "application/json")`. For a token
    /// or a key, use [`Request::header_secret`].
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push(HeaderSpec {
            name: name.into(),
            value: Field::Plain(value.into()),
        });
        self
    }

    /// A header whose value is secret, e.g. `("X-API-Key", &key)`. A
    /// trailing newline is stripped. Never shown; dropped on a redirect to
    /// another origin.
    pub fn header_secret(mut self, name: impl Into<String>, value: &Secret) -> Self {
        self.headers.push(HeaderSpec::secret(name.into(), value));
        self
    }

    /// `Authorization: Bearer <token>`. A trailing newline is stripped.
    pub fn bearer(mut self, token: &Secret) -> Self {
        self.auth = Some(Auth::Bearer(token.clone()));
        self
    }

    /// `Authorization: Basic`, sent with the first request rather than in
    /// answer to a `401` (Ansible's `force_basic_auth: true`). A trailing
    /// newline on the password is stripped.
    pub fn basic_auth(mut self, user: impl Into<String>, password: &Secret) -> Self {
        self.auth = Some(Auth::Basic {
            user: user.into(),
            password: password.clone(),
        });
        self
    }

    /// The body, as bytes or a string (Ansible's `body_format: raw`). To send
    /// a file from the target: `.body(ctx.sys().read(path)?)`.
    pub fn body(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.body = Body::Plain {
            bytes: bytes.into(),
            kind: Kind::Raw,
        };
        self
    }

    /// The body as JSON, with `Content-Type: application/json` unless one is
    /// set. Takes any `Serialize`: a `#[derive(Serialize)]` struct, or a
    /// [`json!`](super::json) value.
    pub fn json(mut self, value: &impl Serialize) -> Self {
        self.body = match serde_json::to_vec(value) {
            Ok(bytes) => Body::Plain {
                bytes,
                kind: Kind::Json,
            },
            Err(e) => Body::Invalid(format!("the JSON body does not serialize: {e}")),
        };
        self
    }

    /// The body as `application/x-www-form-urlencoded` pairs (Ansible's
    /// `body_format: form-urlencoded`), with that content type unless one
    /// is set.
    pub fn form<I, K, V>(mut self, pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let pairs: Vec<(String, String)> = pairs
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        self.body = Body::Plain {
            bytes: form_encode(&pairs).into_bytes(),
            kind: Kind::Form,
        };
        self
    }

    /// A body that is secret, sent as it is: `<secret, N bytes>` in the
    /// diff, `<secret>` in any event that would quote it, and never
    /// resent to another origin by a redirect. Set its type with
    /// [`Request::content_type`].
    pub fn body_secret(mut self, body: &Secret) -> Self {
        self.body = Body::Secret(body.clone());
        self
    }

    /// The `Content-Type` to send, over the one `.json` or `.form` implies
    /// and over a `Content-Type` given with [`Request::header`].
    pub fn content_type(mut self, value: impl Into<String>) -> Self {
        self.content_type = Some(value.into());
        self
    }

    /// The status codes that mean success, in place of the default of any
    /// `2xx`: `.status([200, 204])`, or a range, `.status(200..400)`.
    pub fn status(mut self, codes: impl IntoIterator<Item = u16>) -> Self {
        self.status = Some(codes.into_iter().collect());
        self
    }

    /// The most the whole exchange may take, connecting, redirects and the
    /// body included ([`DEFAULT_TIMEOUT`] by default).
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = d;
        self
    }

    /// The largest response body to accept, in bytes. Unset by default: a
    /// response is as large as the API sends. A `Content-Length` above it
    /// fails before the body is read; a body without one fails as soon as
    /// the read passes it.
    pub fn max_bytes(mut self, n: u64) -> Self {
        self.max_bytes = Some(n);
        self
    }

    /// Whether to follow redirects. By default a `GET` or `HEAD` does and
    /// any other method does not, so a `3xx` answer is its status (and fails
    /// unless [`Request::status`] lists it).
    pub fn follow_redirects(mut self, on: bool) -> Self {
        self.follow = Some(on);
        self
    }

    /// Decide from the response whether the step counts as `changed`, over
    /// the default (reads `ok`, anything else `changed`). The request is
    /// still sent; under `--check` it is not, and the step reports `would
    /// change` either way.
    pub fn changed_when(
        mut self,
        predicate: impl Fn(&Response) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.changed_when = Some(Arc::new(predicate));
        self
    }

    /// Send the request now and return the response, for an **operation's
    /// own code** that talks to an API (a collection, say), rather than a
    /// playbook, which uses `ctx.step`. The status, redirect, secret and
    /// size rules are the step's.
    ///
    /// It contacts the network, so **an operation must not call it from
    /// `check` under `--check`**: a dry run touches nothing outside the
    /// target (vision 12). Call it from `apply`, and have `check` plan the
    /// request without sending it, as [`Request`] itself does.
    pub fn send(&self) -> Result<Response> {
        let method = self.validate()?;
        // No hint about `.max_bytes()` here: whoever calls `send` owns the
        // limit, and their own users may have no such method to call.
        self.exchange(&method, &self.url).map_err(Error::from)
    }

    /// Whether this is a read: `GET`, `HEAD` or `OPTIONS`.
    fn is_read(&self) -> bool {
        matches!(self.method.as_str(), "GET" | "HEAD" | "OPTIONS")
    }

    /// Everything `check` can judge without the network.
    fn validate(&self) -> Result<Method> {
        validate_url(&self.url).map_err(Error::msg)?;
        let method = Method::from_bytes(self.method.as_bytes())
            .map_err(|_| Error::msg(format!("`{}` is not an HTTP method", self.method)))?;
        if let Body::Invalid(e) = &self.body {
            bail!("{} {}: {e}", self.method, mask_url(&self.url));
        }
        if self.status.as_ref().is_some_and(Vec::is_empty) {
            bail!(
                "{} {}: .status([]) accepts no status at all; list the codes that mean success",
                self.method,
                mask_url(&self.url)
            );
        }
        if self.auth.is_some()
            && self
                .headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("authorization"))
        {
            bail!(
                "{} {}: an Authorization header and .bearer()/.basic_auth() both set it; keep one",
                self.method,
                mask_url(&self.url)
            );
        }
        // A header that cannot be sent, a secret one included, fails here,
        // in `check`, rather than on the wire.
        let refused =
            |e: String| Error::msg(format!("{} {}: {e}", self.method, mask_url(&self.url)));
        for h in self.wire_headers().map_err(|e| refused(e.chain()))? {
            h.to_wire().map_err(refused)?;
        }
        Ok(method)
    }

    /// The headers as sent: the given ones, the content type, and the
    /// credentials as a secret `Authorization` header.
    fn wire_headers(&self) -> Result<Vec<HeaderSpec>> {
        let mut headers: Vec<HeaderSpec> = self
            .headers
            .iter()
            .filter(|h| self.content_type.is_none() || !h.name.eq_ignore_ascii_case("content-type"))
            .cloned()
            .collect();
        for h in &headers {
            if let Field::Secret(s) = &h.value {
                client::secret_text(&h.name, s)?;
            }
        }
        let given = headers
            .iter()
            .any(|h| h.name.eq_ignore_ascii_case("content-type"));
        if !given && let Some(ct) = self.content_type_to_send() {
            headers.push(HeaderSpec {
                name: "Content-Type".into(),
                value: Field::Plain(ct),
            });
        }
        if let Some(auth) = &self.auth {
            let value = match auth {
                Auth::Bearer(token) => {
                    let token = token
                        .as_str()
                        .map_err(|_| Error::msg("the bearer token is not UTF-8"))?;
                    Secret::new(format!("Bearer {token}"))
                }
                Auth::Basic { user, password } => {
                    let password = password
                        .as_str()
                        .map_err(|_| Error::msg("the basic-auth password is not UTF-8"))?;
                    // Built in `Secret`s, so each is wiped on drop and
                    // registered with the run's masker: a server that
                    // rejects the credentials may name the base64 back.
                    let pair = Secret::new(format!("{user}:{password}"));
                    let encoded = Secret::new(base64(pair.as_bytes()));
                    let encoded = encoded.as_str()?;
                    Secret::new(format!("Basic {encoded}"))
                }
            };
            headers.push(HeaderSpec {
                name: "Authorization".into(),
                value: Field::Secret(value),
            });
        }
        Ok(headers)
    }

    /// The content type this request sends: `.content_type`, else a
    /// `Content-Type` header, else what `.json` or `.form` implies.
    fn content_type_to_send(&self) -> Option<String> {
        if let Some(ct) = &self.content_type {
            return Some(ct.clone());
        }
        let header = self.headers.iter().find_map(|h| match &h.value {
            Field::Plain(v) if h.name.eq_ignore_ascii_case("content-type") => Some(v.clone()),
            _ => None,
        });
        header.or(match &self.body {
            Body::Plain {
                kind: Kind::Json, ..
            } => Some("application/json".into()),
            Body::Plain {
                kind: Kind::Form, ..
            } => Some("application/x-www-form-urlencoded".into()),
            _ => None,
        })
    }

    /// The body as a diff shows it. A secret in it is masked by the run
    /// where the diff is emitted: a token given to `.bearer` that is also
    /// in a `.json` body shows there as `<secret>`.
    fn shown_body(&self) -> Shown {
        match &self.body {
            Body::None | Body::Invalid(_) => Shown::None,
            Body::Plain { bytes, .. } if bytes.is_empty() => Shown::None,
            Body::Plain { bytes, .. } => {
                Shown::Text(body_summary(bytes, self.content_type_to_send().as_deref()))
            }
            Body::Secret(s) => Shown::Secret(s.len()),
        }
    }

    /// Send, follow, and judge the status. The one place a request leaves.
    fn exchange(&self, method: &Method, url: &str) -> std::result::Result<Response, ReadError> {
        let other = |e: Error| ReadError::Other(e.chain());
        let headers = self.wire_headers().map_err(other)?;
        let body: Option<(&[u8], bool)> = match &self.body {
            Body::Plain { bytes, .. } => Some((bytes.as_slice(), false)),
            Body::Secret(s) => Some((s.as_bytes(), true)),
            // A POST, PUT or PATCH with no body still says so, with
            // `Content-Length: 0`.
            Body::None if matches!(*method, Method::POST | Method::PUT | Method::PATCH) => {
                Some((&[][..], false))
            }
            Body::None | Body::Invalid(_) => None,
        };
        let follow = self
            .follow
            .unwrap_or(*method == Method::GET || *method == Method::HEAD);
        let mut resp = client::send(Outgoing {
            method: method.clone(),
            url: url.to_string(),
            headers,
            body,
            follow,
            timeout: Timeout::Total(self.timeout),
        })
        .map_err(other)?;
        let status = resp.status;
        if !status_accepted(self.status.as_deref(), status) {
            let reason = resp.reason();
            let at = resp.url.clone();
            let redirected = (at != mask_url(url)).then_some(at);
            let what = format!("{method} {}", mask_url(url));
            let quoted = resp.snippet(QUOTED_BODY_BYTES);
            return Err(ReadError::Other(status_failure(
                &what,
                status,
                reason,
                redirected.as_deref(),
                self.status.as_deref(),
                &quoted,
            )));
        }
        let headers = std::mem::take(&mut resp.headers);
        let body = resp.read(self.max_bytes)?;
        Ok(Response {
            status,
            headers,
            body,
        })
    }
}

/// What [`Request`]'s `check` decided: send this method to this URL. The
/// body and the headers stay on the op; the intent holds the summary of the
/// body its diff shows.
pub struct RequestIntent {
    method: Method,
    url: String,
    body: Shown,
}

enum Shown {
    None,
    Secret(usize),
    Text(String),
}

impl fmt::Debug for RequestIntent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let body = match &self.body {
            Shown::None => None,
            Shown::Secret(n) => Some(format!("<secret, {n} bytes>")),
            Shown::Text(t) => Some(format!("{} bytes shown", t.len())),
        };
        f.debug_struct("RequestIntent")
            .field("method", &self.method)
            .field("url", &mask_url(&self.url))
            .field("body", &body)
            .finish()
    }
}

impl Intent for RequestIntent {
    /// `<METHOD> <masked url>` on the first line, the step line's; the body
    /// it sends on the lines after it, shown at `-v`. Nothing about
    /// `--check`, because the step line prints this in a real run too.
    fn diff(&self) -> Diff {
        let mut s = format!("{} {}", self.method, mask_url(&self.url));
        match &self.body {
            Shown::None => {}
            Shown::Secret(n) => s.push_str(&format!("\n<secret, {n} bytes>")),
            Shown::Text(t) => {
                s.push('\n');
                s.push_str(t);
            }
        }
        Diff::summary(s)
    }
}

impl Op for Request {
    type Output = Response;
    type Intent = RequestIntent;

    /// Contacts nothing, in either mode: it validates what it can without
    /// the network (the URL, the method, the body, the secrets) and plans
    /// the request, which is `apply`'s to send (vision 12).
    fn check(&self, sys: &System) -> Result<Plan<Self>> {
        // Portable: pure-Rust HTTP and TLS, nothing on the host but the
        // network. The supported set is written out rather than left open,
        // so a new platform is a decision made here and not an accident.
        match sys.facts().os {
            Os::Linux | Os::Macos => {}
            ref other => bail!("http::Request has no implementation for {}", other.name()),
        }
        let method = self.validate()?;
        Ok(Plan::Change(RequestIntent {
            method,
            url: self.url.clone(),
            body: self.shown_body(),
        }))
    }

    fn apply(&self, _: &System, intent: RequestIntent) -> Result<Response> {
        self.exchange(&intent.method, &intent.url)
            .map_err(|e| e.hinted("raise it with .max_bytes()"))
    }

    /// A method that changes things on the server, with no `changed_when`
    /// to say otherwise: it changes every time it runs.
    fn always_changes(&self) -> bool {
        self.changed_when.is_none() && !self.is_read()
    }

    fn changed_by_apply(&self, output: &Response) -> bool {
        match &self.changed_when {
            Some(pred) => pred(output),
            None => !self.is_read(),
        }
    }
}

/// What a [`Request`] returns: the status, the headers, the body.
#[derive(Clone, PartialEq, Eq)]
pub struct Response {
    /// The status code, after any redirect followed.
    pub status: u16,
    /// The response headers in the order received, names lowercased (as
    /// Ansible returns them), repeated headers kept. [`Response::header`]
    /// looks one up.
    pub headers: Vec<(String, String)>,
    /// The body. Empty for a `HEAD`.
    pub body: Vec<u8>,
}

/// `{:?}` shows the body as its size: an API's answer can hold a key of its
/// own (Syncthing's `/rest/config` returns its API key).
impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("body", &format!("{} bytes", self.body.len()))
            .finish()
    }
}

impl Response {
    /// The first header with this name, compared without case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The body as text. Fails when it is not UTF-8.
    pub fn text(&self) -> Result<&str> {
        std::str::from_utf8(&self.body).map_err(|e| {
            Error::msg(format!(
                "the response body ({} bytes, {}) is not UTF-8 text: {e}",
                self.body.len(),
                self.content_type()
            ))
        })
    }

    /// The body as a typed value: a `#[derive(Deserialize)]` struct naming
    /// the fields the playbook reads (fields it does not name are ignored).
    /// Prefer this to [`Response::json`]: a missing or mistyped field fails
    /// here, naming it, rather than further down as a `None`.
    ///
    /// The error says what was wrong and where (a missing field by name, a
    /// value of the wrong kind and what was expected, the line and column),
    /// but never quotes a value from the body: an API's answer can hold a
    /// key of its own.
    pub fn json_as<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|e| {
            Error::msg(format!(
                "the response body ({}) is not the JSON `{}` expects: {}",
                self.content_type(),
                short_type_name::<T>(),
                describe_json_error(&e)
            ))
        })
    }

    /// The body as untyped JSON. Parsed whatever the `Content-Type` says.
    pub fn json(&self) -> Result<Value> {
        serde_json::from_slice(&self.body).map_err(|e| {
            Error::msg(format!(
                "the response body ({}) is not JSON: {}",
                self.content_type(),
                describe_json_error(&e)
            ))
        })
    }

    fn content_type(&self) -> String {
        match self.header("content-type") {
            Some(ct) => format!("Content-Type `{ct}`"),
            None => "no Content-Type".to_string(),
        }
    }
}

// ---- pure ----

/// Whether `status` is a success: any `2xx` when no codes were given.
fn status_accepted(expected: Option<&[u16]>, status: u16) -> bool {
    match expected {
        None => (200..300).contains(&status),
        Some(codes) => codes.contains(&status),
    }
}

/// The codes a request accepts, as a message names them: `2xx`, or the
/// list with runs collapsed (`200, 204, 300-399`).
fn describe_expected(expected: Option<&[u16]>) -> String {
    let Some(codes) = expected else {
        return "2xx".to_string();
    };
    let mut codes = codes.to_vec();
    codes.sort_unstable();
    codes.dedup();
    let mut parts = Vec::new();
    let mut i = 0;
    while i < codes.len() {
        let start = codes[i];
        let mut end = start;
        while i + 1 < codes.len() && codes[i + 1] == end + 1 {
            i += 1;
            end = codes[i];
        }
        parts.push(if start == end {
            start.to_string()
        } else {
            format!("{start}-{end}")
        });
        i += 1;
    }
    parts.join(", ")
}

/// The message for a status outside the expected set.
fn status_failure(
    what: &str,
    status: u16,
    reason: &str,
    redirected_to: Option<&str>,
    expected: Option<&[u16]>,
    quoted: &str,
) -> String {
    let mut s = format!("{what} returned {status}");
    if !reason.is_empty() {
        s.push(' ');
        s.push_str(reason);
    }
    if let Some(at) = redirected_to {
        s.push_str(&format!(" (after redirects, at {at})"));
    }
    s.push_str(&format!(", expected {}", describe_expected(expected)));
    if !quoted.is_empty() {
        s.push_str(": ");
        s.push_str(quoted);
    }
    s
}

/// A type's name as a message shows it: the last path segment of each
/// type in it, so `ws::__pb::Folder` reads `Folder` and
/// `alloc::vec::Vec<my::Key>` reads `Vec<Key>`.
fn short_type_name<T>() -> String {
    let full = std::any::type_name::<T>();
    let mut out = String::new();
    let mut word = String::new();
    for c in full.chars() {
        if c.is_alphanumeric() || c == '_' || c == ':' {
            word.push(c);
        } else {
            out.push_str(word.rsplit("::").next().unwrap_or_default());
            word.clear();
            out.push(c);
        }
    }
    out.push_str(word.rsplit("::").next().unwrap_or_default());
    out
}

/// A `serde_json` error without the text of any value from the input, which
/// serde quotes (`invalid type: string "hunter2", expected u32`). What is
/// kept comes from the type being read (a field's name, what it expected)
/// or from the parser (the line and column).
fn describe_json_error(e: &serde_json::Error) -> String {
    use serde_json::error::Category;
    let at = format!("line {}, column {}", e.line(), e.column());
    match e.classify() {
        Category::Syntax => format!("not valid JSON (at {at})"),
        Category::Eof => format!("the JSON ends early (at {at})"),
        Category::Io => "the body could not be read".to_string(),
        Category::Data => {
            let msg = e.to_string();
            let msg = msg.rsplit_once(" at line ").map(|(m, _)| m).unwrap_or(&msg);
            let expected = msg
                .rsplit_once(", expected ")
                .map(|(_, x)| format!(", expected {x}"))
                .unwrap_or_default();
            let what = if let Some(rest) = msg.strip_prefix("missing field `") {
                // The field's name comes from the type, not the body.
                format!(
                    "missing field `{}`",
                    rest.split('`').next().unwrap_or_default()
                )
            } else if let Some(rest) = msg
                .strip_prefix("invalid type: ")
                .or_else(|| msg.strip_prefix("invalid value: "))
            {
                format!(
                    "a value of the wrong kind ({}{expected})",
                    unexpected_kind(rest)
                )
            } else if msg.starts_with("invalid length ") {
                format!("a list or map of the wrong length{expected}")
            } else if msg.starts_with("unknown field ") {
                format!("a field it does not know{expected}")
            } else if msg.starts_with("unknown variant ") {
                format!("a value it does not know{expected}")
            } else if msg.starts_with("duplicate field ") {
                "a field given twice".to_string()
            } else {
                "a value that does not fit".to_string()
            };
            format!("{what} at {at}")
        }
    }
}

/// The kind of value serde's `Unexpected` names, without the value: the
/// words before the quoted value (`string`, `integer`, `map`, ...).
fn unexpected_kind(rest: &str) -> &'static str {
    const KINDS: [&str; 16] = [
        "boolean",
        "integer",
        "floating point",
        "character",
        "string",
        "byte array",
        "unit value",
        "Option value",
        "newtype struct",
        "sequence",
        "map",
        "enum",
        "unit variant",
        "newtype variant",
        "tuple variant",
        "struct variant",
    ];
    if rest.starts_with("null") {
        return "null";
    }
    KINDS
        .iter()
        .find(|k| rest.starts_with(*k))
        .copied()
        .unwrap_or("a value")
}

/// Whether a `Content-Type` is JSON: `application/json`, or any type with a
/// `+json` suffix (RFC 6839), such as `application/merge-patch+json`.
fn is_json_content_type(ct: &str) -> bool {
    let media = ct.split(';').next().unwrap_or_default().trim();
    let Some((_, sub)) = media.split_once('/') else {
        return false;
    };
    let sub = sub.to_ascii_lowercase();
    sub == "json" || sub.ends_with("+json")
}

/// A request body as a diff shows it: reindented when it is JSON, as text
/// when it is text, as a size when it is neither. Control characters but a
/// newline and a tab and the characters [`escape_controls`] lists are
/// escaped (`\u{1b}`, `\u{202e}`), and the result is cut at about 2 KiB. A
/// note on the last line says when it was reindented or cut, and how many
/// bytes are sent.
///
/// Reindenting changes only the whitespace between JSON's tokens: keys,
/// their order, duplicates and every value are shown as they are sent. A
/// body over [`WHOLE_BODY_BYTES`], or nested deeper than
/// [`MAX_REINDENT_DEPTH`], is shown as it is sent. The run's secrets are
/// masked before the cut and the escaping. Past validation the work is
/// bounded by what is shown and the masker's lookahead, not by the body:
/// only that start is reindented, masked and escaped.
fn body_summary(bytes: &[u8], content_type: Option<&str>) -> String {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return format!("<{} bytes of binary data>", bytes.len());
    };
    let json = text.len() <= WHOLE_BODY_BYTES && content_type.is_some_and(is_json_content_type);
    let mut reformatted = false;
    // Masked before the cut and the escaping, so a secret across the cut,
    // or one holding characters the escaping rewrites, is masked whole.
    // Reindenting changes only the whitespace between tokens, never a
    // string, so it goes first, as far as the masker asks.
    let (start, mut cut) = mask::apply_prefix(SHOWN_BODY_BYTES, |want| {
        match json.then(|| reindent_json(text, want)).flatten() {
            Some((r, whole)) => {
                reformatted = if whole {
                    r != text.trim_end()
                } else {
                    !text.starts_with(r.as_str())
                };
                Cow::Owned(r)
            }
            None => Cow::Borrowed(text),
        }
    });
    let (shown, whole) = escape_controls(&start, SHOWN_BODY_BYTES);
    cut |= !whole;
    let note = match (reformatted, cut) {
        (false, false) => return shown,
        (true, false) => "(reformatted",
        (false, true) => "... (cut",
        (true, true) => "... (reformatted and cut",
    };
    format!(
        "{shown}\n{note} for display; {} bytes are sent)",
        bytes.len()
    )
}

/// `text` with every control character escaped (`\u{1b}`, `\r`) except a
/// newline, a tab, and the `\r` of a `\r\n`, so a body cannot move the
/// cursor or recolour the terminal it is shown on; and these characters
/// that reorder, hide or break text: the soft hyphen U+00AD, the Arabic
/// letter mark U+061C, the Mongolian vowel separator U+180E, U+200B–U+200F
/// (zero-width characters, left-to-right and right-to-left marks), the
/// line and paragraph separators U+2028 and U+2029, the bidi embeddings and
/// overrides U+202A–U+202E, the word joiner and invisible operators
/// U+2060–U+2064, the bidi isolates U+2066–U+2069, and the byte-order mark
/// U+FEFF. Stops once `budget` bytes are written, never inside an escape or
/// a [`PLACEHOLDER`]; the flag says whether all of `text` was.
fn escape_controls(text: &str, budget: usize) -> (String, bool) {
    let format = |c: char| {
        matches!(
            c,
            '\u{ad}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
    };
    let mut out = String::with_capacity(text.len().min(budget) + 16);
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if out.len() >= budget {
            return (out, false);
        }
        if let Some(after) = rest.strip_prefix(PLACEHOLDER) {
            out.push_str(PLACEHOLDER);
            rest = after;
            continue;
        }
        rest = &rest[c.len_utf8()..];
        match c {
            '\n' | '\t' => out.push(c),
            '\r' if rest.starts_with('\n') => out.push(c),
            c if c.is_control() || format(c) => out.extend(c.escape_default()),
            c => out.push(c),
        }
    }
    (out, true)
}

/// Valid JSON laid out as `serde_json` pretty-prints it (two-space indent,
/// `"key": value`, `{}` and `[]` when empty) by changing only the whitespace
/// between tokens, stopping once more than `limit` bytes are written. The
/// flag says whether all of it was. `None` when `text` is not valid JSON or
/// is nested deeper than [`MAX_REINDENT_DEPTH`].
fn reindent_json(text: &str, limit: usize) -> Option<(String, bool)> {
    serde_json::from_str::<serde::de::IgnoredAny>(text).ok()?;
    // Strings scanned the same way below: a bracket inside one is text.
    let mut tokens = Tokens::default();
    let mut depth = 0;
    for c in text.chars() {
        match tokens.structural(c) {
            Some('{' | '[') => depth += 1,
            Some('}' | ']') => depth -= 1,
            _ => {}
        }
        if depth > MAX_REINDENT_DEPTH {
            return None;
        }
    }
    let is_ws = |c: &char| matches!(c, ' ' | '\t' | '\n' | '\r');
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        out.push_str(&"  ".repeat(depth));
    };
    let mut out = String::with_capacity(limit.min(text.len() * 2) + 64);
    let mut depth = 0;
    let mut tokens = Tokens::default();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if out.len() > limit {
            return Some((out, false));
        }
        match tokens.structural(c) {
            None => out.push(c),
            Some(c) if is_ws(&c) => {}
            Some(c @ ('{' | '[')) => {
                out.push(c);
                while chars.next_if(is_ws).is_some() {}
                match chars.next_if(|n| matches!(n, '}' | ']')) {
                    Some(close) => out.push(close),
                    None => {
                        depth += 1;
                        newline(&mut out, depth);
                    }
                }
            }
            Some(c @ ('}' | ']')) => {
                depth -= 1;
                newline(&mut out, depth);
                out.push(c);
            }
            Some(',') => {
                out.push(',');
                newline(&mut out, depth);
            }
            Some(':') => out.push_str(": "),
            Some(c) => out.push(c),
        }
    }
    Some((out, true))
}

/// Where a character of JSON text falls: inside a string, or between them.
#[derive(Default)]
struct Tokens {
    in_string: bool,
    escaped: bool,
}

impl Tokens {
    /// `c` itself when it is outside a string (a quote that opens one
    /// included), `None` when it is inside one (its closing quote included).
    fn structural(&mut self, c: char) -> Option<char> {
        if self.in_string {
            match c {
                _ if self.escaped => self.escaped = false,
                '\\' => self.escaped = true,
                '"' => self.in_string = false,
                _ => {}
            }
            return None;
        }
        if c == '"' {
            self.in_string = true;
        }
        Some(c)
    }
}

/// `application/x-www-form-urlencoded`: unreserved characters as they are,
/// a space as `+`, everything else `%XX`.
fn form_encode(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", form_component(k), form_component(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// One key or value of a form, encoded as [`form_encode`] encodes it.
fn form_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use rustible_sdk::backend::Fake;
    use rustible_sdk::event::{Collect, Event, Status};
    use serde::Deserialize;
    use serde_json::json;

    use super::super::test_server::{Server, serve};
    use super::*;

    const KEY: &str = "hunter2-api-key";
    const TOKEN: &str = "tok3n-bearer";
    const PASSWORD: &str = "pa55w0rd-basic";
    const BODY_SECRET: &str = "s3cret-body-bytes";

    fn sys(check: bool) -> (System, Arc<Collect>) {
        let sink = Arc::new(Collect::default());
        let sys = System::fake(Arc::new(Fake::new()), sink.clone()).with_check_mode(check);
        (sys, sink)
    }

    /// Each step's verdict, its note, and its diff as `-v` renders it.
    fn finished(sink: &Collect) -> Vec<(Status, Option<String>, Option<String>)> {
        sink.events()
            .into_iter()
            .filter_map(|e| match e {
                Event::StepFinished {
                    status, note, diff, ..
                } => Some((status, note, diff.map(|d| d.render()))),
                _ => None,
            })
            .collect()
    }

    /// One step in a fresh context: the result and what the sink saw.
    fn step(check: bool, op: Request) -> (Result<Applied<Response>>, Arc<Collect>) {
        let (sys, sink) = sys(check);
        let mut ctx = rustible_sdk::testing::ctx(sys);
        (ctx.step("request", op), sink)
    }

    /// The diff a dry run of `op` emits, as `-v` renders it: through the
    /// run's masker, as every event leaves.
    fn emitted_diff(op: Request) -> String {
        let (r, sink) = step(true, op);
        r.unwrap();
        finished(&sink)[0].2.clone().expect("a diff")
    }

    /// The error chain the failed step in `sink` emitted, masked.
    fn failure_note(sink: &Collect) -> String {
        finished(sink)
            .into_iter()
            .find_map(|(status, note, _)| (status == Status::Failed).then_some(note))
            .flatten()
            .expect("a failed step")
    }

    fn folder_server() -> Server {
        serve(vec![
            (
                "/rest/config/folders/dcim",
                200,
                vec![("Content-Type", "application/json".into())],
                br#"{"id":"dcim","type":"sendreceive","label":"Camera"}"#.to_vec(),
            ),
            ("/created", 201, vec![], vec![]),
            ("/conflict", 409, vec![], b"folder is busy\n".to_vec()),
            ("/big", 200, vec![], vec![b'x'; 4096]),
        ])
    }

    /// Every way a secret can be given, at once.
    fn with_secrets(op: Request) -> Request {
        op.header_secret("X-API-Key", &Secret::new(format!("{KEY}\n")))
            .bearer(&Secret::new(TOKEN))
    }

    fn assert_no_secret(text: &str) {
        for s in [KEY, TOKEN, PASSWORD, BODY_SECRET, "u5er-pw"] {
            assert!(!text.contains(s), "`{s}` leaked into: {text}");
        }
    }

    // ---- pure ----

    #[test]
    fn status_matching_defaults_to_any_2xx() {
        for ok in [200, 201, 204, 299] {
            assert!(status_accepted(None, ok), "{ok}");
        }
        for not in [100, 199, 300, 302, 404, 500] {
            assert!(!status_accepted(None, not), "{not}");
        }
        assert!(status_accepted(Some(&[200, 404]), 404));
        assert!(!status_accepted(Some(&[200]), 201));
        assert_eq!(describe_expected(None), "2xx");
        assert_eq!(describe_expected(Some(&[204, 200, 200])), "200, 204");
        let wide: Vec<u16> = (100..600).collect();
        assert_eq!(describe_expected(Some(&wide)), "100-599");
        assert_eq!(
            describe_expected(Some(&[200, 201, 202, 304])),
            "200-202, 304"
        );
    }

    #[test]
    fn the_status_failure_message_names_everything() {
        assert_eq!(
            status_failure("PATCH http://h/x", 409, "Conflict", None, None, "busy"),
            "PATCH http://h/x returned 409 Conflict, expected 2xx: busy"
        );
        assert_eq!(
            status_failure(
                "GET http://h/x",
                599,
                "",
                Some("http://g/y"),
                Some(&[200]),
                ""
            ),
            "GET http://h/x returned 599 (after redirects, at http://g/y), expected 200"
        );
    }

    #[test]
    fn json_content_types_include_the_plus_json_suffix() {
        for yes in [
            "application/json",
            "Application/JSON; charset=utf-8",
            "application/merge-patch+json",
            "application/vnd.github+json",
            "application/problem+json ; q=1",
        ] {
            assert!(is_json_content_type(yes), "{yes}");
        }
        for no in [
            "text/plain",
            "application/jsonx",
            "json",
            "",
            "application/x-json-ish",
        ] {
            assert!(!is_json_content_type(no), "{no}");
        }
    }

    #[test]
    fn a_body_is_shown_pretty_and_cut_at_about_2_kib() {
        assert_eq!(
            body_summary(br#"{"type":"receiveonly"}"#, Some("application/json")),
            "{\n  \"type\": \"receiveonly\"\n}\n(reformatted for display; 22 bytes are sent)"
        );
        // Keys keep the order they are sent in.
        assert!(
            body_summary(b"{\"b\":1,\"a\":[]}", Some("application/json"))
                .starts_with("{\n  \"b\": 1,\n  \"a\": []\n}\n(reformatted")
        );
        let as_sent = "{\n  \"a\": 1\n}";
        assert_eq!(
            body_summary(as_sent.as_bytes(), Some("application/json")),
            as_sent,
            "already as it would be shown: no note"
        );
        // Not declared JSON: shown as the text it is.
        assert_eq!(
            body_summary(br#"{"a":1}"#, Some("text/plain")),
            r#"{"a":1}"#
        );
        assert_eq!(body_summary(b"a=1&b=2", None), "a=1&b=2");
        let long = "é".repeat(3000); // 6000 bytes, two per character
        let shown = body_summary(long.as_bytes(), None);
        let (head, note) = shown.split_once("\n... (").unwrap();
        assert_eq!(head.len(), SHOWN_BODY_BYTES);
        assert_eq!(note, "cut for display; 6000 bytes are sent)");
        // Cut on a character boundary.
        let odd = format!("a{}", "é".repeat(3000));
        let shown = body_summary(odd.as_bytes(), None);
        let (head, note) = shown.split_once("\n... (").unwrap();
        assert_eq!(head.len(), SHOWN_BODY_BYTES - 1);
        assert_eq!(note, "cut for display; 6001 bytes are sent)");
    }

    /// Reindenting changes only whitespace: what `serde_json::Value` would
    /// lose or alter (a repeated key, an integer past `u64`, a float's
    /// spelling, key order) is shown as it is sent.
    #[test]
    fn reindenting_json_never_changes_its_data() {
        assert_eq!(
            body_summary(
                br#"{"a":1,"a":2,"n":340282366920938463463374607431768211455}"#,
                Some("application/json")
            ),
            "{\n  \"a\": 1,\n  \"a\": 2,\n  \"n\": 340282366920938463463374607431768211455\n}\n\
             (reformatted for display; 57 bytes are sent)"
        );
        assert_eq!(
            body_summary(
                br#" [1.50, {"s": "a,b:{\"c\"}[]"}, {}, [ ] ]"#,
                Some("application/json")
            ),
            "[\n  1.50,\n  {\n    \"s\": \"a,b:{\\\"c\\\"}[]\"\n  },\n  {},\n  []\n]\n\
             (reformatted for display; 41 bytes are sent)"
        );
        // Not JSON after all: the text as it is, with no note.
        assert_eq!(
            body_summary(b"{\"a\":", Some("application/json")),
            "{\"a\":"
        );
        // A struct's fields stay in their declared order.
        #[derive(Serialize)]
        struct Folder {
            id: &'static str,
            kind: &'static str,
        }
        let op = Request::post("http://h/x").json(&Folder {
            id: "dcim",
            kind: "receiveonly",
        });
        let Body::Plain { bytes, .. } = &op.body else {
            panic!()
        };
        assert!(
            body_summary(bytes, Some("application/json"))
                .starts_with("{\n  \"id\": \"dcim\",\n  \"kind\": \"receiveonly\"\n}")
        );
    }

    /// `check` runs on the target, so showing a body costs what is shown,
    /// not what nesting multiplies it into: 32,000 levels once took 48 s
    /// and 8 GB. Deeper than `MAX_REINDENT_DEPTH`, the text is shown as it
    /// is. Time-bounded, so a regression fails instead of hanging.
    #[test]
    fn a_deeply_nested_json_body_is_shown_in_bounded_time_and_size() {
        let deep = format!("{}1{}", "[".repeat(32000), "]".repeat(32000));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(body_summary(deep.as_bytes(), Some("application/json")));
        });
        let shown = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("showing a deeply nested body took over 5 s");
        assert!(
            shown.len() < SHOWN_BODY_BYTES + 100,
            "{} bytes",
            shown.len()
        );
        assert_eq!(
            shown,
            format!(
                "{}\n... (cut for display; 64001 bytes are sent)",
                "[".repeat(SHOWN_BODY_BYTES)
            ),
            "as sent, not reindented"
        );

        // Within the depth, only the start that is shown is reindented (all
        // of it would be 180 KB).
        let wide = format!(
            "{}\"{}\",{}{}",
            "[".repeat(20),
            "x".repeat(35), // puts one at 2040..2056 once reindented
            vec!["\"t0k3n-on-the-cut\""; 3000].join(","),
            "]".repeat(20)
        );
        let sent = wide.len();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(body_summary(wide.as_bytes(), Some("application/json")));
        });
        let shown = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("showing a wide nested body took over 5 s");
        assert!(
            shown.len() < SHOWN_BODY_BYTES + 300,
            "{} bytes",
            shown.len()
        );
        assert!(
            shown.ends_with(&format!(
                "\n... (reformatted and cut for display; {sent} bytes are sent)"
            )),
            "{shown}"
        );
    }

    /// Reindenting stops once it has written what can be shown: 127 levels
    /// of a 64 KiB array would otherwise be 8 MB.
    #[test]
    fn reindenting_stops_past_its_limit() {
        let wide = format!(
            "{}{}{}",
            "[".repeat(127),
            vec!["1"; 30000].join(","),
            "]".repeat(127)
        );
        let (out, whole) = reindent_json(&wide, 4096).unwrap();
        assert!(!whole);
        assert!(out.len() <= 4096 + 2 * 127 + 1, "{} bytes", out.len());
        let (out, whole) = reindent_json("[1,2]", 4096).unwrap();
        assert!(whole);
        assert_eq!(out, "[\n  1,\n  2\n]");
    }

    /// Format characters reorder or hide text (`safe\u{202e}txt.exe` reads
    /// as `safeexe.txt`), so they are escaped too; and the cut never splits
    /// an escape.
    #[test]
    fn format_characters_are_escaped_and_no_escape_is_cut() {
        assert_eq!(
            body_summary(
                "safe\u{202e}txt.exe\u{2066}\u{200b}\u{feff}".as_bytes(),
                None
            ),
            "safe\\u{202e}txt.exe\\u{2066}\\u{200b}\\u{feff}"
        );
        for c in [
            '\u{61c}', '\u{ad}', '\u{180e}', '\u{2028}', '\u{2029}', '\u{2060}', '\u{2064}',
        ] {
            assert_eq!(
                body_summary(format!("a{c}b").as_bytes(), None),
                format!("a{}b", c.escape_default()),
                "{:?}",
                c
            );
        }
        assert_eq!(body_summary("é ü 日本".as_bytes(), None), "é ü 日本");
        let body = format!("{}\x1byyyy", "x".repeat(SHOWN_BODY_BYTES - 2));
        assert_eq!(
            body_summary(body.as_bytes(), None),
            format!(
                "{}\\u{{1b}}\n... (cut for display; 2051 bytes are sent)",
                "x".repeat(SHOWN_BODY_BYTES - 2)
            )
        );
    }

    /// A body already laid out as it would be shown, but for a trailing
    /// newline, is not marked as reformatted.
    #[test]
    fn a_trailing_newline_is_not_a_reformat() {
        let body = "{\n  \"a\": 1\n}\n";
        assert_eq!(
            body_summary(body.as_bytes(), Some("application/json")),
            "{\n  \"a\": 1\n}"
        );
    }

    /// A body cannot move the cursor or recolour the terminal: control
    /// characters but a newline and a tab are escaped.
    #[test]
    fn control_characters_in_a_shown_body_are_escaped() {
        let (s, _) = sys(false);
        let op = Request::post("http://h/x").body("a\x1b[31mRED\rOVER\nb\tc\u{9b}d\r\ne");
        let Plan::Change(i) = op.check(&s).unwrap() else {
            panic!()
        };
        assert_eq!(
            i.diff().render(),
            "POST http://h/x\na\\u{1b}[31mRED\\rOVER\nb\tc\\u{9b}d\r\ne"
        );
    }

    /// Above `WHOLE_BODY_BYTES` only the start that is shown is read: it is
    /// not reindented, and the note counts the bytes sent.
    #[test]
    fn a_large_body_is_shown_from_its_start_only() {
        let big = format!("{{\"k\":\"{}\"}}", "v".repeat(300 << 10));
        let shown = body_summary(big.as_bytes(), Some("application/json"));
        let (head, note) = shown.split_once("\n... (").unwrap();
        assert_eq!(head, &big[..SHOWN_BODY_BYTES], "as sent, not reindented");
        assert_eq!(
            note,
            format!("cut for display; {} bytes are sent)", big.len())
        );
    }

    /// A body that is not text shows as its size, whatever it claims to be.
    #[test]
    fn a_binary_body_is_shown_as_its_size() {
        assert_eq!(
            body_summary(&[0xff, 0xfe, 0], None),
            "<3 bytes of binary data>"
        );
        assert_eq!(
            body_summary(&[0xff, 0xfe, 0], Some("application/json")),
            "<3 bytes of binary data>"
        );
    }

    #[test]
    fn forms_are_url_encoded() {
        assert_eq!(
            form_encode(&[
                ("name".into(), "a b".into()),
                ("x&y".into(), "1=2/é".into())
            ]),
            "name=a+b&x%26y=1%3D2%2F%C3%A9"
        );
    }

    #[test]
    fn the_diff_is_the_method_and_masked_url_then_the_body() {
        let (s, _) = sys(false);
        let get = Request::get("http://bob:u5er-pw@127.0.0.1:8384/rest/x");
        let Plan::Change(i) = get.check(&s).unwrap() else {
            panic!()
        };
        let d = i.diff();
        assert_eq!(d.render(), "GET http://bob:********@127.0.0.1:8384/rest/x");
        assert_eq!(d.short(), d.render());
        assert!(!d.render().contains("check"), "nothing about --check");

        let patch = Request::patch("http://h/rest/x").json(&json!({"type": "receiveonly"}));
        let Plan::Change(i) = patch.check(&s).unwrap() else {
            panic!()
        };
        let d = i.diff();
        assert_eq!(
            d.render(),
            "PATCH http://h/rest/x\n{\n  \"type\": \"receiveonly\"\n}\n\
             (reformatted for display; 22 bytes are sent)"
        );
        assert_eq!(
            d.short(),
            "PATCH http://h/rest/x …",
            "one line on the step line, marked as cut"
        );

        let raw = Request::put("http://h/x").body("a=b");
        let Plan::Change(i) = raw.check(&s).unwrap() else {
            panic!()
        };
        assert_eq!(i.diff().render(), "PUT http://h/x\na=b");
        let empty = Request::post("http://h/x").body("");
        let Plan::Change(i) = empty.check(&s).unwrap() else {
            panic!()
        };
        assert_eq!(i.diff().render(), "POST http://h/x", "no body to show");
        assert_eq!(i.diff().short(), "POST http://h/x", "and nothing cut");
        let form = Request::post("http://h/x").form([("a", "b")]);
        let Plan::Change(i) = form.check(&s).unwrap() else {
            panic!()
        };
        assert_eq!(i.diff().render(), "POST http://h/x\na=b");
        let binary = Request::put("http://h/x").body(vec![0xff, 0xfe, 0]);
        let Plan::Change(i) = binary.check(&s).unwrap() else {
            panic!()
        };
        assert_eq!(
            i.diff().render(),
            "PUT http://h/x\n<3 bytes of binary data>"
        );

        // Big JSON: reindented, cut at 2 KiB, and marked as both.
        let big = Request::post("http://h/x").json(&json!({ "k": "v".repeat(4000) }));
        let Plan::Change(i) = big.check(&s).unwrap() else {
            panic!()
        };
        let d = i.diff().render();
        let (shown, rest) = d
            .strip_prefix("POST http://h/x\n")
            .unwrap()
            .split_once("\n... (")
            .unwrap();
        assert_eq!(shown.len(), SHOWN_BODY_BYTES);
        assert!(shown.starts_with("{\n  \"k\": \"vvv"), "{shown}");
        assert_eq!(
            rest,
            "reformatted and cut for display; 4008 bytes are sent)"
        );
        assert_eq!(i.diff().short(), "POST http://h/x …");

        let secret = Request::post("http://h/x")
            .body_secret(&Secret::new(BODY_SECRET))
            .content_type("application/json");
        let Plan::Change(i) = secret.check(&s).unwrap() else {
            panic!()
        };
        assert_eq!(
            i.diff().render(),
            format!("POST http://h/x\n<secret, {} bytes>", BODY_SECRET.len())
        );
        assert_no_secret(&format!("{i:?}"));
    }

    /// A value given as a `Secret` anywhere on the request shows as
    /// `<secret>` in the body the emitted diff shows, so a bearer token that
    /// is also in a `.json` body never reaches `-v` or `--json`. The masking
    /// is the run's, where the event leaves: the intent's own diff, which
    /// nothing prints, still holds the body as it is sent.
    #[test]
    fn a_secret_in_a_plain_body_is_masked_in_the_emitted_diff() {
        let body = json!({ "key": KEY, "token": TOKEN, "u": "u5er-pw" });
        let sent = serde_json::to_vec(&body).unwrap().len();
        let bearer = || with_secrets(Request::patch("http://bob:u5er-pw@h/x")).json(&body);
        let basic = || {
            Request::post("http://h/x")
                .basic_auth("bob", &Secret::new(PASSWORD))
                .json(&json!({ "pw": PASSWORD }))
        };
        assert_eq!(
            emitted_diff(bearer()),
            format!(
                "PATCH http://bob:********@h/x\n{{\n  \"key\": \"<secret>\",\n  \
                 \"token\": \"<secret>\",\n  \"u\": \"<secret>\"\n}}\n\
                 (reformatted for display; {sent} bytes are sent)"
            )
        );
        assert!(
            emitted_diff(basic()).contains("\"pw\": \"<secret>\""),
            "{}",
            emitted_diff(basic())
        );
        // `Debug` shows the URL, masked, and the body only as its size, by
        // construction: these cover the URL, and that no body text is there.
        let (s, _) = sys(true);
        for op in [bearer(), basic()] {
            let Plan::Change(i) = op.check(&s).unwrap() else {
                panic!()
            };
            let dbg = format!("{i:?}");
            assert_no_secret(&dbg);
            assert!(dbg.contains("bytes shown"), "{dbg}");
            assert!(!dbg.contains("token") && !dbg.contains("<secret>"), "{dbg}");
        }

        // And what `--json` prints: every event of both steps.
        let (s, sink) = sys(true);
        let mut ctx = rustible_sdk::testing::ctx(s);
        ctx.step("bearer", bearer()).unwrap();
        ctx.step("basic", basic()).unwrap();
        for ev in sink.events() {
            assert_no_secret(&format!("{ev:?}"));
            assert_no_secret(&serde_json::to_string(&ev).unwrap());
        }
    }

    /// A secret is masked in whatever form the body carries it: form-
    /// encoded in a form, JSON-escaped in JSON (whatever the content type
    /// says), and the URL's password as the server decodes it.
    #[test]
    fn a_secret_is_masked_in_the_form_the_body_carries_it() {
        let form = Request::post("http://h/token")
            .basic_auth("client", &Secret::new("p@ss/w0rd="))
            .form([("client_secret", "p@ss/w0rd=")]);
        assert_eq!(
            emitted_diff(form),
            "POST http://h/token\nclient_secret=<secret>"
        );

        let json = Request::post("http://h/x")
            .bearer(&Secret::new("t0k\"en"))
            .json(&json!({ "t": "t0k\"en" }))
            .content_type("application/vnd.foo");
        assert_eq!(emitted_diff(json), "POST http://h/x\n{\"t\":\"<secret>\"}");

        let url = Request::post("http://bob:p%40ss@h/x").body("pw=p@ss");
        assert_eq!(
            emitted_diff(url),
            "POST http://bob:********@h/x\npw=<secret>"
        );
        let lone = Request::post("http://t%2Fk3n@h/x").body("t/k3n");
        assert_eq!(emitted_diff(lone), "POST http://********@h/x\n<secret>");
    }

    /// The masker's form-encoded form is exactly what `.form` writes, for
    /// every printable ASCII character: the SDK keeps its own encoder, and
    /// this pins the two together.
    #[test]
    fn the_masker_knows_the_form_encoding_form_writes() {
        // The space inside: one at either end is trimmed before registering.
        let every: String = ('!'..='~').chain(" end".chars()).collect();
        let op = Request::post("http://h/x")
            .bearer(&Secret::new(every.clone()))
            .form([("v", every.as_str())]);
        assert_eq!(emitted_diff(op), "POST http://h/x\nv=<secret>");
    }

    /// #92 item 1: a short secret after a scheme (`Token 1`) masks nothing
    /// in a body that happens to hold a `1`: the part after the scheme is
    /// under 4 characters and is not registered, and the whole value does
    /// not appear.
    #[test]
    fn a_short_credential_does_not_garble_the_shown_body() {
        let op = Request::post("http://h/x")
            .header_secret("Authorization", &Secret::new("Token 1"))
            .json(&json!({ "count": 1, "id": 210 }));
        let diff = emitted_diff(op);
        assert!(!diff.contains("<secret>"), "{diff}");
        assert!(diff.contains("\"count\": 1,\n  \"id\": 210"), "{diff}");
    }

    /// A secret across the 2 KiB the diff shows is masked whole, not cut in
    /// two with its start shown: in a body shown as it is sent, and in one
    /// reindented, however large the body.
    #[test]
    fn a_secret_across_the_shown_cut_is_masked_whole() {
        const ACROSS: &str = "t0k3n-across-the-cut-and-longer-than-the-lookahead";
        let shown = |body: String, ct: &str| {
            let sent = body.len();
            let op = Request::post("http://h/x")
                .bearer(&Secret::new(ACROSS))
                .body(body)
                .content_type(ct);
            (emitted_diff(op), sent)
        };
        let big = format!(
            "{}{ACROSS}{}",
            "x".repeat(SHOWN_BODY_BYTES - 5),
            "y".repeat(300 << 10)
        );
        let (diff, sent) = shown(big, "text/plain");
        assert!(!diff.contains("t0k"), "{diff}");
        assert!(
            diff.ends_with(&format!(
                "{}<secret>\n... (cut for display; {sent} bytes are sent)",
                "x".repeat(SHOWN_BODY_BYTES - 5)
            )),
            "{diff}"
        );

        // Reindented: `{\n  "k": "` and `",\n  "t": "` put the secret 5
        // bytes before the cut.
        let k = "x".repeat(SHOWN_BODY_BYTES - 25);
        let json = serde_json::to_string(&json!({ "k": k, "t": ACROSS, "z": "z" })).unwrap();
        let (diff, sent) = shown(json, "application/json");
        assert!(!diff.contains("t0k"), "{diff}");
        assert!(
            diff.ends_with(&format!(
                "{k}\",\n  \"t\": \"<secret>\n... (reformatted and cut for display; {sent} bytes are sent)"
            )),
            "{diff}"
        );
    }

    /// A secret holding characters the diff escapes (a control character,
    /// a bidi override) is masked before they are escaped, so it is masked
    /// at all.
    #[test]
    fn a_secret_the_diff_would_escape_is_masked() {
        let raw = "esc\x1bape\u{202e}-s3cret";
        let _secret = Secret::new(raw);
        let op = Request::post("http://h/x").body(format!("a {raw} b"));
        assert_eq!(emitted_diff(op), "POST http://h/x\na <secret> b");
    }

    /// A secret is masked raw and in the spellings `mask` registers (the
    /// JSON forms, form- and percent-encoded, HTML-escaped), whatever the
    /// body's kind or content type, and in no other. A body encoded by hand
    /// some other way (PHP's `\/`, lowercase hex) shows it as written: that
    /// is the documented limit, and `.body_secret` is the way to send a body
    /// that is secret.
    #[test]
    fn a_secret_encoded_by_hand_another_way_is_shown_as_written() {
        let shown = |secret: &str, body: &str, ct: &str| {
            emitted_diff(
                Request::post("http://h/x")
                    .bearer(&Secret::new(secret))
                    .body(body)
                    .content_type(ct),
            )
        };
        // Our own forms, whatever the content type says.
        assert_eq!(
            shown("t0k\"en", r#"{"t":"t0k\"en"}"#, "text/plain"),
            r#"POST http://h/x
{"t":"<secret>"}"#
        );
        assert_eq!(
            shown("p@ss w/rd", r#"{"s":"p%40ss+w%2Frd"}"#, "application/json"),
            "POST http://h/x\n{\n  \"s\": \"<secret>\"\n}\n\
             (reformatted for display; 21 bytes are sent)"
        );
        assert_eq!(
            shown(
                "pässwörd",
                r#"{"t":"p\u00e4ssw\u00f6rd"}"#,
                "application/json"
            ),
            "POST http://h/x\n{\n  \"t\": \"<secret>\"\n}\n\
             (reformatted for display; 26 bytes are sent)",
            "as an ASCII-only JSON encoder writes it"
        );
        // Other encoders' forms: shown as written.
        assert_eq!(
            shown("t/k3n", r#"{"t":"t\/k3n"}"#, "application/json"),
            "POST http://h/x\n{\n  \"t\": \"t\\/k3n\"\n}\n\
             (reformatted for display; 14 bytes are sent)"
        );
        let form = "application/x-www-form-urlencoded";
        assert_eq!(
            shown("p@ss w/rd", "s=p%40ss%20w%2frd", form),
            "POST http://h/x\ns=p%40ss%20w%2frd"
        );
        assert_eq!(
            shown("p@ss w/rd", "s=p%40ss+w%2Frd", form),
            "POST http://h/x\ns=<secret>",
            "as .form writes it"
        );
    }

    #[test]
    fn secrets_never_appear_in_debug() {
        let op = with_secrets(Request::post("http://bob:u5er-pw@h/x"))
            .body_secret(&Secret::new(BODY_SECRET));
        let dbg = format!("{op:?}");
        assert_no_secret(&dbg);
        assert!(
            dbg.contains("<secret, 16 bytes>"),
            "the key, newline included: {dbg}"
        );
        assert!(dbg.contains("bob:********@h"), "{dbg}");
        let basic = Request::get("http://h/").basic_auth("bob", &Secret::new(PASSWORD));
        let dbg = format!("{basic:?}");
        assert_no_secret(&dbg);
        assert!(dbg.contains("basic \"bob\" <secret, 14 bytes>"), "{dbg}");
        let (s, _) = sys(false);
        let Plan::Change(i) = op.check(&s).unwrap() else {
            panic!()
        };
        assert_no_secret(&format!("{i:?}"));
        assert_no_secret(&format!("{:?}", op.check(&s).unwrap()));
    }

    #[test]
    fn refusals_at_check_contact_nothing() {
        let (s, _) = sys(false);
        let err = |op: Request| op.check(&s).unwrap_err().chain();
        assert!(err(Request::get("ftp://h/x")).contains("not an http://"));
        assert!(err(Request::method("NOT A METHOD", "http://h/")).contains("not an HTTP method"));
        assert!(
            err(Request::get("http://h/").status([])).contains(".status([]) accepts no status")
        );
        assert!(
            err(Request::get("http://h/")
                .header("Authorization", "x")
                .bearer(&Secret::new("t")))
            .contains("both set it")
        );
        // A map with non-string keys is not JSON.
        let bad: std::collections::BTreeMap<(u8, u8), u8> = [((1, 2), 3)].into();
        assert!(err(Request::post("http://h/").json(&bad)).contains("does not serialize"));
        // A secret that cannot be a header value is refused before the
        // wire, and the refusal does not quote it.
        let e = err(Request::get("http://h/").header_secret("X-Key", &Secret::new("a\nb")));
        assert!(e.contains("`X-Key` is not a valid header value"), "{e}");
        assert!(!e.contains("a\nb"));
        let e = err(Request::get("http://h/").header_secret("X-Key", &Secret::new(vec![0xff])));
        assert_eq!(
            e,
            "GET http://h/: the secret for header `X-Key` is not UTF-8"
        );
        // Every refusal names the request it is about, a header's included.
        let e = err(Request::post("http://h/x").bearer(&Secret::new(vec![0xff])));
        assert_eq!(e, "POST http://h/x: the bearer token is not UTF-8");
        let e = err(Request::get("http://u:pw0rd@h/").basic_auth("bob", &Secret::new(vec![0xff])));
        assert_eq!(
            e,
            "GET http://u:********@h/: the basic-auth password is not UTF-8"
        );
        let e = err(Request::get("ftp://bob:u5er-pw@h/"));
        assert_no_secret(&e);
    }

    #[test]
    fn runs_on_a_mac_and_refuses_an_unclaimed_platform() {
        let server = folder_server();
        let (base, _) = sys(false);
        let mut mac = base.facts().clone();
        mac.os = Os::Macos;
        let mac = base.clone().with_facts(mac);
        let op = Request::get(server.url("/created"));
        let Plan::Change(i) = op.check(&mac).unwrap() else {
            panic!()
        };
        assert_eq!(op.apply(&mac, i).unwrap().status, 201);
        let mut bsd = base.facts().clone();
        bsd.os = Os::Other("freebsd".into());
        let e = op.check(&base.with_facts(bsd)).unwrap_err().chain();
        assert!(
            e.contains("http::Request has no implementation for freebsd"),
            "{e}"
        );
        assert_eq!(server.hits(), 1, "the refusal sent nothing");
    }

    // ---- loopback ----

    /// Vision 12: under `--check` nothing is sent, a GET no more than a
    /// PATCH. Both report `would change` with no output, and the server's
    /// counter stays at zero.
    #[test]
    fn under_check_neither_a_get_nor_a_patch_is_sent() {
        let server = folder_server();
        let url = server.url("/rest/config/folders/dcim");
        let (sys, sink) = sys(true);
        let mut ctx = rustible_sdk::testing::ctx(sys);
        let got = ctx.step("read", with_secrets(Request::get(&url))).unwrap();
        let set = ctx
            .step(
                "set",
                with_secrets(Request::patch(&url)).json(&json!({"type": "receiveonly"})),
            )
            .unwrap();
        assert_eq!(server.hits(), 0, "{:?}", server.seen());
        assert!(got.changed && !got.is_available());
        assert!(set.changed && !set.is_available());
        let steps = finished(&sink);
        assert_eq!(steps[0].0, Status::WouldChange);
        assert_eq!(steps[0].1, None, "a read is not an action");
        assert_eq!(steps[0].2.as_deref(), Some(format!("GET {url}").as_str()));
        assert_eq!(steps[1].0, Status::WouldChange);
        assert_eq!(steps[1].1.as_deref(), Some("action"));
        assert_eq!(
            steps[1].2.as_deref(),
            Some(
                format!(
                    "PATCH {url}\n{{\n  \"type\": \"receiveonly\"\n}}\n\
                     (reformatted for display; 22 bytes are sent)"
                )
                .as_str()
            )
        );
    }

    /// A real run sends: a GET reports `ok` (ran, unchanged) and a PATCH
    /// `changed` (an action), and the server saw both, secrets and body
    /// included.
    #[test]
    fn a_real_get_is_ok_and_a_real_patch_is_changed() {
        let server = folder_server();
        let url = server.url("/rest/config/folders/dcim");
        let (sys, sink) = sys(false);
        let mut ctx = rustible_sdk::testing::ctx(sys);
        let got = ctx.step("read", with_secrets(Request::get(&url))).unwrap();
        assert!(!got.changed);
        assert_eq!(got.status, 200);
        assert_eq!(got.header("CONTENT-TYPE"), Some("application/json"));
        assert!(
            got.headers
                .iter()
                .all(|(k, _)| *k == k.to_ascii_lowercase())
        );
        let set = ctx
            .step(
                "set",
                with_secrets(Request::patch(&url)).json(&json!({"type": "receiveonly"})),
            )
            .unwrap();
        assert!(set.changed);
        let steps = finished(&sink);
        assert_eq!(
            (steps[0].0, steps[0].1.as_deref()),
            (Status::Ok, Some("ran, unchanged"))
        );
        assert_eq!(
            (steps[1].0, steps[1].1.as_deref()),
            (Status::Changed, Some("action"))
        );
        let seen = server.seen();
        assert_eq!(seen.len(), 2);
        assert_eq!((seen[0].method.as_str(), seen[0].body.len()), ("GET", 0));
        assert_eq!(seen[0].header("x-api-key"), Some(KEY), "newline stripped");
        assert_eq!(
            seen[0].header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
        assert!(
            seen[0]
                .header("user-agent")
                .unwrap()
                .starts_with("rustible/")
        );
        assert_eq!(seen[1].method, "PATCH");
        assert_eq!(seen[1].body, br#"{"type":"receiveonly"}"#);
        assert_eq!(seen[1].header("content-type"), Some("application/json"));
    }

    #[test]
    fn changed_when_decides_either_way() {
        let server = folder_server();
        let url = server.url("/rest/config/folders/dcim");
        let (got, sink) = step(false, Request::get(&url).changed_when(|r| r.status == 200));
        assert!(got.unwrap().changed);
        assert_eq!(finished(&sink)[0].0, Status::Changed);
        assert_eq!(finished(&sink)[0].1, None, "not an action once it decides");
        let (set, sink) = step(
            false,
            Request::patch(&url)
                .json(&json!({}))
                .changed_when(|r| r.status != 200),
        );
        assert!(!set.unwrap().changed);
        assert_eq!(
            (finished(&sink)[0].0, finished(&sink)[0].1.as_deref()),
            (Status::Ok, Some("ran, unchanged"))
        );
        // Under --check it is `would change` whatever the predicate says.
        let (got, _) = step(true, Request::get(&url).changed_when(|_| false));
        assert!(got.unwrap().changed);
        assert_eq!(server.hits(), 2);
    }

    #[test]
    fn a_status_outside_the_expected_set_fails_with_the_exact_message() {
        let server = folder_server();
        let url = server.url("/conflict");
        let (err, sink) = step(false, Request::post(&url).json(&json!({"a": 1})));
        assert_eq!(
            err.unwrap_err().chain(),
            format!(
                "step `request`: POST {url} returned 409 Conflict, expected 2xx: folder is busy"
            )
        );
        assert_eq!(finished(&sink)[0].0, Status::Failed);
        let created = server.url("/created");
        let e = Request::put(&created)
            .status([200, 204])
            .send()
            .unwrap_err()
            .chain();
        assert_eq!(
            e,
            format!("PUT {created} returned 201 Created, expected 200, 204")
        );
        // Listing it makes it a success; so does the default 2xx.
        assert_eq!(
            Request::put(&created).status([201]).send().unwrap().status,
            201
        );
        assert_eq!(Request::put(&created).send().unwrap().status, 201);
        // And a listed non-2xx is a success too.
        let r = Request::get(server.url("/conflict"))
            .status([409])
            .send()
            .unwrap();
        assert_eq!(r.text().unwrap(), "folder is busy\n");
    }

    /// Every secret, sent for real against a URL that fails: absent from
    /// `Debug`, from the diff, from the error, and from every event, which
    /// is what `--json` prints.
    #[test]
    fn secrets_are_absent_from_debug_diffs_errors_and_events() {
        let server = folder_server();
        let url = server
            .url("/conflict")
            .replace("http://", "http://bob:u5er-pw@");
        let op = with_secrets(Request::post(&url)).body_secret(&Secret::new(BODY_SECRET));
        assert_no_secret(&format!("{op:?}"));
        let (r, sink) = step(false, op);
        let e = r.unwrap_err().chain();
        assert!(e.contains("returned 409 Conflict"), "{e}");
        assert!(e.contains("bob:********@"), "{e}");
        assert_no_secret(&e);
        for ev in sink.events() {
            assert_no_secret(&format!("{ev:?}"));
            assert_no_secret(&serde_json::to_string(&ev).unwrap());
        }
        let diff = finished(&sink)[0].2.clone().unwrap();
        assert!(diff.ends_with("\n<secret, 17 bytes>"), "{diff}");
        // Every one of them did reach the server.
        let seen = &server.seen()[0];
        assert_eq!(seen.header("x-api-key"), Some(KEY));
        assert_eq!(seen.body, BODY_SECRET.as_bytes());
        let basic = Request::get(server.url("/created"))
            .basic_auth("bob", &Secret::new(PASSWORD))
            .send()
            .unwrap();
        assert_eq!(basic.status, 201);
        assert_eq!(
            server.seen()[1].header("authorization"),
            Some(format!("Basic {}", base64(format!("bob:{PASSWORD}").as_bytes())).as_str())
        );
        // A transport failure does not quote them either.
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let e = with_secrets(Request::get(format!("http://bob:u5er-pw@{closed}/x")))
            .send()
            .unwrap_err()
            .chain();
        assert!(
            e.starts_with(&format!("GET http://bob:********@{closed}/x: ")),
            "{e}"
        );
        assert_no_secret(&e);
    }

    /// A header value outside ASCII, plain or secret, reaches the server as
    /// its UTF-8 bytes, and the secret one is masked where the server echoes
    /// it.
    #[test]
    fn a_non_ascii_header_value_arrives_as_its_utf_8_bytes() {
        const NAME: &str = "Zoë's café ☕";
        const SECRET: &str = "n0t-a-réal-ключ";
        let echo = vec![("X-Echo", String::new())];
        let s = serve(vec![("/echo", 422, echo, vec![])]);
        let op = Request::get(s.url("/echo"))
            .header("X-Name", NAME)
            .header_secret("X-API-Key", &Secret::new(SECRET));
        let (r, sink) = step(false, op);
        // The server reads its headers as UTF-8 and marks what is not, so
        // equal text is equal bytes.
        let seen = &s.seen()[0];
        assert_eq!(seen.header("x-name"), Some(NAME));
        assert_eq!(seen.header("x-api-key"), Some(SECRET));
        for text in [r.unwrap_err().chain(), failure_note(&sink)] {
            assert!(text.contains(&format!("x-name: {NAME}")), "{text}");
            assert!(text.contains("x-api-key: <secret>"), "{text}");
        }
    }

    /// The end-to-end half of `client::follow_redirect`'s tests: a redirect
    /// to another origin (another port on the same host) arrives without
    /// the key and the bearer, and with the plain headers; a redirect within
    /// the origin keeps them.
    #[test]
    fn a_redirect_to_another_origin_arrives_without_credentials() {
        let target = serve(vec![("/x", 200, vec![], b"there".to_vec())]);
        let first = serve(vec![
            ("/away", 302, vec![("Location", target.url("/x"))], vec![]),
            ("/here", 307, vec![("Location", "/ok".into())], vec![]),
            ("/ok", 200, vec![], b"here".to_vec()),
        ]);
        let op =
            |path: &str| with_secrets(Request::get(first.url(path))).header("Accept", "text/plain");
        assert_eq!(op("/away").send().unwrap().text().unwrap(), "there");
        let arrived = &target.seen()[0];
        assert_eq!(arrived.header("x-api-key"), None, "{arrived:?}");
        assert_eq!(arrived.header("authorization"), None, "{arrived:?}");
        assert_eq!(arrived.header("accept"), Some("text/plain"));
        // The first hop had them.
        assert_eq!(first.seen()[0].header("x-api-key"), Some(KEY));

        assert_eq!(op("/here").send().unwrap().text().unwrap(), "here");
        let kept = &first.seen()[2];
        assert_eq!(kept.path, "/ok");
        assert_eq!(kept.header("x-api-key"), Some(KEY));
        assert!(kept.header("authorization").is_some());
    }

    /// A `Host` header is for the host it was set for: a server on another
    /// host, reached by a redirect, is asked for its own, and one on the
    /// same host, on another port here, for the one that was set.
    #[test]
    fn a_redirect_to_another_host_arrives_with_its_own_host_header() {
        let target = serve(vec![("/x", 200, vec![], vec![])]);
        let same = target.url("/x");
        let other = same.replace("127.0.0.1", "localhost");
        let first = serve(vec![
            ("/other", 302, vec![("Location", other.clone())], vec![]),
            ("/same", 302, vec![("Location", same)], vec![]),
        ]);
        for path in ["/other", "/same"] {
            let op = Request::get(first.url(path)).header("Host", "site.example");
            assert_eq!(op.send().unwrap().status, 200);
        }
        for sent in first.seen() {
            assert_eq!(sent.header("host"), Some("site.example"));
        }
        let own = other.strip_prefix("http://").unwrap();
        let own = own.strip_suffix("/x").unwrap();
        let arrived = target.seen();
        assert_eq!(arrived[0].header("host"), Some(own));
        assert_eq!(arrived[1].header("host"), Some("site.example"));
    }

    #[test]
    fn redirects_follow_the_method_rules_and_stop_at_ten() {
        let s = serve(vec![
            (
                "/see-other",
                303,
                vec![("Location", "/landed".into())],
                vec![],
            ),
            (
                "/temporary",
                307,
                vec![("Location", "/landed".into())],
                vec![],
            ),
            ("/found", 302, vec![("Location", "/landed".into())], vec![]),
            ("/landed", 200, vec![], b"ok".to_vec()),
            ("/loop", 302, vec![("Location", "/loop".into())], vec![]),
        ]);
        // A PATCH does not follow by default: the 3xx is its answer.
        let e = Request::patch(s.url("/found"))
            .body("x")
            .send()
            .unwrap_err()
            .chain();
        assert!(e.contains("returned 302 Found, expected 2xx"), "{e}");
        assert_eq!(s.hits(), 1);
        // Told to: a 303 becomes a GET without the body or its type.
        Request::post(s.url("/see-other"))
            .json(&json!({"a": 1}))
            .follow_redirects(true)
            .send()
            .unwrap();
        let seen = s.seen();
        assert_eq!(
            (seen[2].method.as_str(), seen[2].path.as_str()),
            ("GET", "/landed")
        );
        assert!(seen[2].body.is_empty() && seen[2].header("content-type").is_none());
        // A 307 keeps both.
        Request::post(s.url("/temporary"))
            .json(&json!({"a": 1}))
            .follow_redirects(true)
            .send()
            .unwrap();
        let seen = s.seen();
        assert_eq!(
            (seen[4].method.as_str(), seen[4].body.as_slice()),
            ("POST", &br#"{"a":1}"#[..])
        );
        assert_eq!(seen[4].header("content-type"), Some("application/json"));
        // A GET follows by default, a 302 included, and gives up after ten.
        let e = Request::get(s.url("/loop")).send().unwrap_err().chain();
        assert!(e.contains("stopped after 10 redirects"), "{e}");
        assert_eq!(s.hits(), 5 + 11, "the first request and ten redirects");
        // Not following, a GET gets its 3xx.
        let r = Request::get(s.url("/found"))
            .follow_redirects(false)
            .status([302])
            .send()
            .unwrap();
        assert_eq!(r.header("location"), Some("/landed"));
    }

    #[test]
    fn max_bytes_is_enforced() {
        let server = folder_server();
        let e = Request::get(server.url("/big"))
            .max_bytes(100)
            .send()
            .unwrap_err()
            .chain();
        assert!(
            e.contains("declares a 4096 byte body (Content-Length), over the 100 byte limit"),
            "{e}"
        );
        assert!(!e.contains(".max_bytes()"), "{e}");
        // A `HEAD` answer declares the size of a body it does not send, and
        // so may a `304` or a `204` (RFC 9110 section 8.6): no body to read
        // is no body over the limit.
        let r = Request::head(server.url("/big"))
            .max_bytes(100)
            .send()
            .unwrap();
        assert!(r.body.is_empty());
        let s = serve(vec![
            (
                "/not-modified",
                304,
                vec![("X-Declare-Length", "4096".into())],
                vec![],
            ),
            (
                "/no-content",
                204,
                vec![("X-Declare-Length", "4096".into())],
                vec![],
            ),
        ]);
        for (path, status) in [("/not-modified", 304), ("/no-content", 204)] {
            let r = Request::get(s.url(path))
                .status([status])
                .max_bytes(100)
                .send()
                .unwrap();
            assert_eq!((r.status, r.body.len()), (status, 0), "{path}");
        }
        assert_eq!(
            Request::get(server.url("/big"))
                .max_bytes(4096)
                .send()
                .unwrap()
                .body
                .len(),
            4096
        );
        let s = serve(vec![(
            "/big",
            200,
            vec![("X-Omit-Length", String::new())],
            vec![b'x'; 4096],
        )]);
        let e = Request::get(s.url("/big"))
            .max_bytes(100)
            .send()
            .unwrap_err()
            .chain();
        assert!(e.contains("larger than the 100 byte limit"), "{e}");
        // `send` is for op authors, whose users may have no `.max_bytes()`:
        // the hint is the step's alone.
        assert!(!e.contains(".max_bytes()"), "{e}");
        let (r, _) = step(false, Request::get(s.url("/big")).max_bytes(100));
        let e = r.unwrap_err().chain();
        assert!(
            e.ends_with("larger than the 100 byte limit; raise it with .max_bytes()"),
            "{e}"
        );
    }

    /// No limit unless one is set (decision 20 on #87): a response over the
    /// 16 MiB a request used to refuse by default comes back whole, with a
    /// `Content-Length` and without one, as a step and from `send`.
    #[test]
    fn a_response_over_the_old_16_mib_default_is_accepted() {
        let n = (16 << 20) + 1;
        let s = serve(vec![
            ("/big", 200, vec![], vec![b'x'; n]),
            (
                "/unsized",
                200,
                vec![("X-Omit-Length", String::new())],
                vec![b'y'; n],
            ),
        ]);
        let (r, _) = step(false, Request::get(s.url("/big")));
        assert_eq!(r.unwrap().body.len(), n);
        let r = Request::get(s.url("/unsized")).send().unwrap();
        assert_eq!(r.body.len(), n);
        assert!(r.body.iter().all(|&b| b == b'y'));
    }

    /// The timeout covers the body: a server that sends its head and then
    /// stalls is cut off at the deadline, not left to hang.
    #[test]
    fn the_timeout_covers_the_body() {
        let s = serve(vec![(
            "/slow",
            200,
            vec![("X-Stall-Body", "3000".into())],
            b"late".to_vec(),
        )]);
        let started = Instant::now();
        let e = Request::get(s.url("/slow"))
            .timeout(Duration::from_millis(300))
            .send()
            .unwrap_err()
            .chain();
        assert!(e.contains("timed out after 300ms"), "{e}");
        assert!(
            started.elapsed() < Duration::from_millis(2500),
            "{:?}",
            started.elapsed()
        );
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Folder {
        id: String,
        #[serde(rename = "type")]
        kind: String,
    }

    #[test]
    fn json_as_round_trips_a_typed_struct() {
        let server = folder_server();
        let url = server.url("/rest/config/folders/dcim");
        let got = Request::get(&url).send().unwrap();
        let folder: Folder = got.json_as().unwrap();
        assert_eq!(
            folder,
            Folder {
                id: "dcim".into(),
                kind: "sendreceive".into()
            }
        );
        assert_eq!(got.json().unwrap()["label"], "Camera");
        // And back out, typed, as the request body.
        Request::put(&url).json(&folder).send().unwrap();
        let sent: Folder = serde_json::from_slice(&server.seen()[1].body).unwrap();
        assert_eq!(sent, folder);
        // A body that is not the struct fails naming the field.
        #[derive(Debug, Deserialize)]
        struct Wrong {
            #[allow(dead_code)]
            devices: Vec<String>,
        }
        let e = got.json_as::<Wrong>().unwrap_err().chain();
        assert!(e.contains("missing field `devices`"), "{e}");
        assert!(e.contains("Content-Type `application/json`"), "{e}");
    }

    #[test]
    fn a_head_has_no_body_and_a_form_is_encoded() {
        let server = folder_server();
        let r = Request::head(server.url("/rest/config/folders/dcim"))
            .send()
            .unwrap();
        assert!(r.body.is_empty());
        assert_eq!(r.status, 200);
        Request::post(server.url("/created"))
            .form([("name", "a b"), ("x", "1")])
            .send()
            .unwrap();
        Request::post(server.url("/created"))
            .header("Content-Type", "application/merge-patch+json")
            .json(&json!({}))
            .send()
            .unwrap();
        Request::post(server.url("/created")).send().unwrap();
        let seen = server.seen();
        assert_eq!(seen[1].body, b"name=a+b&x=1");
        assert_eq!(
            seen[1].header("content-type"),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(
            seen[2].header("content-type"),
            Some("application/merge-patch+json"),
            "a given Content-Type wins over .json's"
        );
        assert_eq!(seen[3].header("content-length"), Some("0"));
    }

    // ---- review round: secrets in echoes, one-line errors, json_as ----

    /// A server that echoes the request into its error page (a `400` or a
    /// `422` often does) must not put the request's secrets into what the
    /// run emits, `StepFinished` and `--json`: every form of every secret is
    /// masked in the quoted body. The quote is masked before it is cut, so
    /// the error the playbook holds shows `<secret>` too.
    #[test]
    fn an_echoing_server_does_not_leak_secrets_into_the_status_error() {
        let s = serve(vec![(
            "/echo",
            422,
            vec![("X-Echo", String::new())],
            vec![],
        )]);
        let url = s.url("/echo").replace("http://", "http://bob:u5er-pw@");
        let op = with_secrets(Request::post(&url)).body_secret(&Secret::new(BODY_SECRET));
        let (r, sink) = step(false, op);
        assert!(r.is_err());
        let e = failure_note(&sink);
        assert!(e.contains("returned 422 Unprocessable Entity"), "{e}");
        assert!(
            e.contains("x-api-key: <secret>"),
            "the echo is there, masked: {e}"
        );
        assert_no_secret(&e);
        for ev in sink.events() {
            assert_no_secret(&serde_json::to_string(&ev).unwrap());
        }
        // The server did get them all.
        let seen = &s.seen()[0];
        assert_eq!(seen.header("x-api-key"), Some(KEY));
        assert_eq!(seen.body, BODY_SECRET.as_bytes());

        let basic = Request::get(s.url("/echo")).basic_auth("bob", &Secret::new(PASSWORD));
        let (_, sink) = step(false, basic);
        let e = failure_note(&sink);
        let b64 = base64(format!("bob:{PASSWORD}").as_bytes());
        assert!(!e.contains(&b64), "{e}");
        assert!(e.contains("authorization: <secret>"), "{e}");
        assert_no_secret(&e);

        // A server that decodes the credentials and names them back: the
        // password never crossed the wire in clear, and is masked anyway.
        let says = serve(vec![(
            "/login",
            401,
            vec![],
            format!("no user bob with password {PASSWORD}; got {b64}").into_bytes(),
        )]);
        let basic = Request::get(says.url("/login")).basic_auth("bob", &Secret::new(PASSWORD));
        let (_, sink) = step(false, basic);
        let e = failure_note(&sink);
        assert!(
            e.ends_with("no user bob with password <secret>; got <secret>"),
            "{e}"
        );
    }

    /// `ureq` sends a URL's `user:pass@` as the base64 of the pair, and a
    /// user alone as the base64 of `user:`; which spelling it encodes, as
    /// written or percent-decoded, depends on its version. A server that
    /// echoes the header, or names either spelling, does not put the
    /// password into the error, base64 or not.
    #[test]
    fn an_echoed_basic_pair_from_the_url_is_masked() {
        let cases = [
            // The userinfo, the pair as written, the pair decoded.
            ("bob:n0t-real", "bob:n0t-real", "bob:n0t-real"),
            (
                "b%6Fb:p%40ss%3Aw0rd",
                "b%6Fb:p%40ss%3Aw0rd",
                "bob:p@ss:w0rd",
            ),
            ("fake-t0ken", "fake-t0ken:", "fake-t0ken:"),
            ("fake%2Ft0ken%3A", "fake%2Ft0ken%3A:", "fake/t0ken::"),
        ];
        for (userinfo, written, decoded) in cases {
            let encoded = [written, decoded].map(|pair| base64(pair.as_bytes()));
            let s = serve(vec![
                ("/echo", 422, vec![("X-Echo", String::new())], vec![]),
                (
                    "/names",
                    401,
                    vec![],
                    format!("not {}, not {}", encoded[0], encoded[1]).into_bytes(),
                ),
            ]);
            let get = |path: &str| {
                let at = format!("http://{userinfo}@");
                step(false, Request::get(s.url(path).replace("http://", &at)))
            };
            let (r, sink) = get("/echo");
            let seen = &s.seen()[0];
            let sent = seen.header("authorization").expect("credentials");
            assert!(
                encoded.iter().any(|e| sent == format!("Basic {e}")),
                "{userinfo} went out as {sent}"
            );
            for text in [r.unwrap_err().chain(), failure_note(&sink)] {
                assert!(text.contains("authorization: Basic <secret>"), "{text}");
                assert!(!encoded.iter().any(|e| text.contains(e)), "{text}");
            }
            let (r, sink) = get("/names");
            for text in [r.unwrap_err().chain(), failure_note(&sink)] {
                assert!(text.ends_with("not <secret>, not <secret>"), "{text}");
            }
        }
    }

    /// A redirect can name credentials of its own, which are sent the same
    /// way, so they are masked the same way when the next server echoes
    /// them.
    #[test]
    fn an_echoed_basic_pair_from_a_redirect_is_masked() {
        let target = serve(vec![(
            "/echo",
            422,
            vec![("X-Echo", String::new())],
            vec![],
        )]);
        let to = target
            .url("/echo")
            .replace("http://", "http://alice:n0t-real-either@");
        let first = serve(vec![("/away", 302, vec![("Location", to)], vec![])]);
        let (r, sink) = step(false, Request::get(first.url("/away")));
        let encoded = base64(b"alice:n0t-real-either");
        assert_eq!(
            target.seen()[0].header("authorization"),
            Some(format!("Basic {encoded}").as_str())
        );
        for text in [r.unwrap_err().chain(), failure_note(&sink)] {
            assert!(text.contains("authorization: Basic <secret>"), "{text}");
            assert!(!text.contains(&encoded), "{text}");
        }
    }

    /// #122: a server that answers with the secret as the request carried
    /// it, form-encoded, JSON-escaped, or raw, has it masked in the status
    /// error the run emits, each form as `.form`, `.json` and `.body` wrote
    /// it.
    #[test]
    fn a_secret_echoed_in_any_form_is_masked_in_the_status_error() {
        let secret = Secret::new("p@ss \"zebra\"");
        let pw = secret.as_str().unwrap().to_string();
        let as_json = serde_json::to_string(&pw).unwrap();
        let s = serve(vec![
            (
                "/form",
                400,
                vec![],
                b"invalid field password=p%40ss+%22zebra%22".to_vec(),
            ),
            (
                "/json",
                400,
                vec![],
                format!("{{\"error\":\"bad password\",\"got\":{as_json}}}").into_bytes(),
            ),
            (
                "/raw",
                400,
                vec![],
                format!("wrong password: {pw}").into_bytes(),
            ),
        ]);
        let cases = [
            (
                Request::post(s.url("/form")).form([("password", pw.as_str())]),
                "invalid field password=<secret>",
            ),
            (
                Request::post(s.url("/json")).json(&json!({ "password": pw })),
                "{\"error\":\"bad password\",\"got\":\"<secret>\"}",
            ),
            (
                Request::post(s.url("/raw")).body(pw.clone()),
                "wrong password: <secret>",
            ),
        ];
        for (op, want) in cases {
            let (r, sink) = step(false, op);
            // Masked where it is quoted: what the playbook holds, too.
            let held = r.unwrap_err().chain();
            assert!(held.ends_with(want), "{held}");
            let e = failure_note(&sink);
            assert!(e.ends_with(want), "{e}");
            assert!(!e.contains("zebra"), "{e}");
        }
    }

    /// #92: a bearer token next to the URL's password, overlapping in a
    /// body the server echoes, leaves no fragment of either visible.
    #[test]
    fn overlapping_secrets_leave_no_fragment() {
        let s = serve(vec![("/x", 400, vec![], b"rejected abc123xyz".to_vec())]);
        let url = s.url("/x").replace("http://", "http://u:123xyz@");
        let op = Request::post(&url)
            .bearer(&Secret::new("abc123"))
            .body("abc123xyz");
        let (_, sink) = step(false, op);
        let e = failure_note(&sink);
        assert!(e.ends_with("rejected <secret>"), "{e}");
        assert!(!e.contains("xyz") && !e.contains("abc"), "{e}");
    }

    /// A secret across the 512 bytes a status error quotes is masked whole:
    /// the answer is read far enough past them to see it, and it never
    /// shows in part, in the error the playbook holds or in what the run
    /// emits.
    #[test]
    fn a_secret_across_the_quoted_cut_is_masked_whole() {
        const ACROSS: &str = "t0k3n-across-the-cut-and-longer-than-the-lookahead";
        let at = |before: usize| format!("{}{ACROSS}{}", "x".repeat(before), "y".repeat(5000));
        let s = serve(vec![
            (
                "/fits",
                400,
                vec![],
                at(QUOTED_BODY_BYTES - 12).into_bytes(),
            ),
            ("/over", 400, vec![], at(QUOTED_BODY_BYTES - 5).into_bytes()),
        ]);
        let cases = [
            // The placeholder fits in the quote: it shows, whole.
            (
                "/fits",
                format!("{}<secret>...", "x".repeat(QUOTED_BODY_BYTES - 12)),
            ),
            // It would not: the quote ends before it.
            ("/over", format!("{}...", "x".repeat(QUOTED_BODY_BYTES - 5))),
        ];
        for (path, want) in cases {
            let op = Request::get(s.url(path)).bearer(&Secret::new(ACROSS));
            let (r, sink) = step(false, op);
            let held = r.unwrap_err().chain();
            let e = failure_note(&sink);
            for text in [&held, &e] {
                assert!(!text.contains("t0k"), "{text}");
                assert!(text.ends_with(&want), "{text}");
            }
        }
    }

    /// A secret holding a newline, a tab, a double space and a control
    /// character, which the quote collapses and escapes, is masked before
    /// that, when a server echoes it back in an error.
    #[test]
    fn a_secret_the_quote_would_rewrite_is_masked() {
        let raw = "multi\nline\tse  cret\x07bell";
        let s = serve(vec![(
            "/echo",
            400,
            vec![("X-Echo", String::new())],
            vec![],
        )]);
        let op = Request::post(s.url("/echo")).body_secret(&Secret::new(raw));
        let (r, sink) = step(false, op);
        let held = r.unwrap_err().chain();
        let e = failure_note(&sink);
        assert_eq!(s.seen()[0].body, raw.as_bytes(), "the server got it");
        for text in [&held, &e] {
            assert!(text.ends_with(" <secret>"), "{text}");
            for part in ["multi", "line", "bell", "\\u{7}"] {
                assert!(!text.contains(part), "`{part}` in: {text}");
            }
        }
    }

    /// A failed response is quoted from its first bytes and never read to
    /// its end: one whose body stalls past the quoted part does not hold
    /// the step for the stall.
    #[test]
    fn a_failed_response_is_not_read_to_its_end() {
        let s = serve(vec![(
            "/slow-error",
            500,
            vec![("X-Stall-After", "2000:4000".into())],
            vec![b'x'; 100_000],
        )]);
        let started = Instant::now();
        let e = Request::get(s.url("/slow-error"))
            .timeout(Duration::from_secs(10))
            .send()
            .unwrap_err()
            .chain();
        assert!(e.contains("returned 500"), "{e}");
        assert!(
            started.elapsed() < Duration::from_millis(2500),
            "{:?}",
            started.elapsed()
        );
    }

    /// A certificate that fails verification says what to do, against a
    /// real handshake with a self-signed server on loopback.
    #[test]
    fn an_untrusted_certificate_says_what_to_do() {
        let base = super::super::test_server::serve_untrusted_tls();
        let e = Request::get(format!("{base}/")).send().unwrap_err().chain();
        assert!(e.contains("TLS certificate failed verification"), "{e}");
        assert!(e.contains("never skipped"), "{e}");
        assert!(e.contains("http://127.0.0.1"), "{e}");
    }

    /// An error page is quoted as one line, its control characters escaped,
    /// at most 512 bytes of it, however long and however many lines it is.
    #[test]
    fn a_quoted_error_page_is_one_bounded_line() {
        let page = format!(
            "<html>\n  <body>\n\t<h1>Not Implemented</h1>\x1b[31m\r\n{}\n</body></html>\n",
            "x".repeat(100_000)
        );
        let s = serve(vec![("/page", 501, vec![], page.into_bytes())]);
        let e = Request::get(s.url("/page")).send().unwrap_err().chain();
        assert!(!e.contains('\n') && !e.contains('\x1b'), "{e:?}");
        assert!(
            e.contains(": <html> <body> <h1>Not Implemented</h1>\\u{1b}[31m xxx"),
            "{e}"
        );
        assert!(e.ends_with("..."), "{e}");
        assert!(e.len() < 512 + 200, "{} bytes: {e}", e.len());
    }

    /// The error of `json_as` names the type by its last path segment and
    /// says what was wrong and where, but never quotes a value from the
    /// body, which can hold a key (Syncthing's `/rest/config` does).
    #[test]
    fn json_as_errors_quote_no_value_from_the_body() {
        #[derive(Debug, Deserialize)]
        struct Config {
            #[allow(dead_code)]
            apikey: u32,
        }
        let r = Response {
            status: 200,
            headers: vec![],
            body: br#"{"apikey": "SUPERSECRETKEY123"}"#.to_vec(),
        };
        let e = r.json_as::<Config>().unwrap_err().chain();
        assert!(!e.contains("SUPERSECRETKEY123"), "{e}");
        assert_eq!(
            e,
            "the response body (no Content-Type) is not the JSON `Config` expects: a value of \
             the wrong kind (string, expected u32) at line 1, column 30"
        );
        let e = r.json_as::<Vec<Config>>().unwrap_err().chain();
        assert!(e.contains("JSON `Vec<Config>` expects"), "{e}");
        let bad = Response {
            body: br#"{"apikey": SUPERSECRET}"#.to_vec(),
            ..r.clone()
        };
        let e = bad.json().unwrap_err().chain();
        assert!(!e.contains("SUPERSECRET"), "{e}");
        assert!(
            e.ends_with("is not JSON: not valid JSON (at line 1, column 12)"),
            "{e}"
        );
        let e = bad.json_as::<Config>().unwrap_err().chain();
        assert!(!e.contains("SUPERSECRET"), "{e}");
    }

    #[test]
    fn an_options_request_is_a_read() {
        let server = folder_server();
        let (r, sink) = step(
            false,
            Request::method("options", server.url("/rest/config/folders/dcim")),
        );
        assert!(!r.unwrap().changed);
        assert_eq!(
            (finished(&sink)[0].0, finished(&sink)[0].1.as_deref()),
            (Status::Ok, Some("ran, unchanged"))
        );
        assert_eq!(server.seen()[0].method, "OPTIONS");
    }

    #[test]
    fn a_response_debugs_its_body_as_a_size() {
        let r = Response {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: br#"{"apikey":"SUPERSECRETKEY123"}"#.to_vec(),
        };
        let dbg = format!("{r:?}");
        assert!(!dbg.contains("SUPERSECRET"), "{dbg}");
        assert!(dbg.contains("\"30 bytes\""), "{dbg}");
    }

    /// The timeout is one deadline for the whole exchange: two hops that
    /// each take 60% of it fail, where a per-hop timeout would let both
    /// through.
    #[test]
    fn the_timeout_covers_every_redirect_hop_together() {
        let s = serve(vec![
            (
                "/first",
                302,
                vec![
                    ("Location", "/second".into()),
                    ("X-Stall-Head", "300".into()),
                ],
                vec![],
            ),
            (
                "/second",
                200,
                vec![("X-Stall-Head", "300".into())],
                b"ok".to_vec(),
            ),
        ]);
        let e = Request::get(s.url("/first"))
            .timeout(Duration::from_millis(500))
            .send()
            .unwrap_err()
            .chain();
        assert!(e.contains("timed out after 500ms"), "{e}");
        assert_eq!(s.hits(), 2, "the second hop was made, and cut short");
        // With room for both, both go through.
        let r = Request::get(s.url("/first"))
            .timeout(Duration::from_secs(5))
            .send()
            .unwrap();
        assert_eq!(r.text().unwrap(), "ok");
    }
}
