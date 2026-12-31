//! What every connection the client opens goes through: [`connector`],
//! ureq's own proxy, TCP and rustls connectors with a wrapper of ours on
//! each side of the TLS. They add two things ureq does not do.
//!
//! **A body ends only at a clean close** ([`Checked`], outermost). ureq
//! reads a body framed by neither a `Content-Length` nor chunked encoding
//! until the server closes the connection, and treats a reset, an abort and
//! an unexpected EOF as that close (`run.rs`, lines 808-820 in ureq 3.6.1),
//! so such a body cut short is taken as whole. [`Checked`] turns those three
//! errors into one of kind `Other`, which ureq reports, so only a clean FIN,
//! or over TLS a `close_notify`, ends such a body: a TLS stream that ends
//! without one is `UnexpectedEof` from rustls. A body with a length or
//! chunked framing is not affected, since ureq stops reading it at its end
//! without asking the transport again.
//!
//! **No wait for the body lasts longer than the op's timeout** ([`Idle`],
//! on the socket). ureq's timeouts are deadlines for a phase, and
//! [`Download`](super::Download) gives the body none, so a server that
//! stops sending mid-body would hang the step. While a body is read,
//! [`idle_cap`] names a longest wait, and each `await_input` passes ureq
//! the shorter of it and ureq's own timeout: a slow body that keeps
//! arriving is never cut, a silent one fails. It is carried by a
//! thread-local because a connection outlives the request that opened it
//! (ureq pools them), so the transport cannot be told at connect time; the
//! body is read on the caller's thread, which is where ureq calls
//! `await_input`.
//!
//! The cap is under the TLS because one read above it may take many from
//! the socket: rustls returns nothing until a whole record, up to 16 KiB,
//! has arrived, and since 3.5 ureq takes the timeout it is given there as a
//! deadline for all of them, which would cut a body that is still arriving.
//! That is also why the chain is spelled out here: ureq's
//! `DefaultConnector`, the same connectors in the same order, takes nothing
//! in its middle.
//!
//! `ureq::unversioned` does not follow semver: ureq may change it in a
//! minor release, and a ureq bump must re-run these tests. The code and the
//! tests compile with every ureq from the minimum in the workspace's
//! `Cargo.toml` to the one in its lockfile, so neither names what only some
//! of them have, such as the fields 3.5 added to `NextTimeout`.

use std::cell::Cell;
use std::io;
use std::time::Duration;

use ureq::unversioned::transport::{
    Buffers, ConnectProxyConnector, ConnectionDetails, Connector, Either, NextTimeout,
    RustlsConnector, TcpConnector, Transport, time,
};

/// How the client's agent connects; see the module docs. A SOCKS proxy is
/// not in the chain, since `rustible-std` does not enable ureq's
/// `socks-proxy`.
pub(crate) fn connector() -> impl Connector {
    ().chain(ConnectProxyConnector::default())
        .chain(IdleTcpConnector::default())
        .chain(RustlsConnector::default())
        .chain(CheckedConnector)
}

/// ureq's `TcpConnector`, with the socket it opens wrapped in [`Idle`]. A
/// connection through a proxy comes from this same chain, run for the
/// proxy, so its socket is wrapped already.
#[derive(Debug, Default)]
struct IdleTcpConnector(TcpConnector);

impl<In: Transport> Connector<In> for IdleTcpConnector {
    type Out = Either<In, Idle<<TcpConnector as Connector>::Out>>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        if let Some(proxied) = chained {
            return Ok(Some(Either::A(proxied)));
        }
        let socket = self.0.connect(details, None::<()>)?;
        Ok(socket.map(|inner| Either::B(Idle { inner })))
    }
}

/// A transport whose reads wait no longer than [`idle_cap`]; see the module
/// docs.
#[derive(Debug)]
struct Idle<T> {
    inner: T,
}

impl<T: Transport> Transport for Idle<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.inner.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.inner
            .await_input(capped(timeout, IDLE.with(Cell::get)))
    }

    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

/// Wraps whatever transport the connectors before it produced in
/// [`Checked`].
#[derive(Debug)]
struct CheckedConnector;

impl<In: Transport> Connector<In> for CheckedConnector {
    type Out = Checked<In>;

    fn connect(
        &self,
        _: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        Ok(chained.map(|inner| Checked { inner }))
    }
}

/// A transport whose reads report an unclean close as an error; see the
/// module docs.
#[derive(Debug)]
struct Checked<T> {
    inner: T,
}

impl<T: Transport> Transport for Checked<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.inner.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.inner.await_input(timeout).map_err(unclean_close)
    }

    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

thread_local! {
    /// The longest one wait for input may last on this thread, while a
    /// body is being read under [`idle_cap`].
    static IDLE: Cell<Option<Duration>> = const { Cell::new(None) };
}

/// Run `f` (a read of a body) with every wait for input on this thread
/// capped at `cap`; `None` leaves ureq's own timeouts alone. A wait the cap
/// cuts short fails as `ureq::Error::Timeout(Timeout::RecvBody)`.
pub(crate) fn idle_cap<R>(cap: Option<Duration>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Duration>);
    impl Drop for Restore {
        fn drop(&mut self) {
            IDLE.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(IDLE.with(|c| c.replace(cap)));
    f()
}

/// The wait ureq asked for, or `cap` when that is shorter; whatever else
/// ureq put in `timeout` stays as it is. Pure.
fn capped(mut timeout: NextTimeout, cap: Option<Duration>) -> NextTimeout {
    if let Some(cap) = cap
        && cap < *timeout.after
    {
        timeout.after = time::Duration::Exact(cap);
        timeout.reason = ureq::Timeout::RecvBody;
    }
    timeout
}

/// A reset, an abort or an unexpected EOF as an error ureq reports rather
/// than takes for the end of a body. Anything else as it was.
fn unclean_close(e: ureq::Error) -> ureq::Error {
    let ureq::Error::Io(io) = e else {
        return e;
    };
    let what = match io.kind() {
        io::ErrorKind::ConnectionReset => "the server reset the connection",
        io::ErrorKind::ConnectionAborted => "the connection was aborted",
        io::ErrorKind::UnexpectedEof => "the connection ended without a TLS close_notify",
        _ => return ureq::Error::Io(io),
    };
    ureq::Error::Io(io::Error::other(format!(
        "{what} before the response was complete ({io})"
    )))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use ureq::Agent;
    use ureq::config::{Config, ConfigBuilder};
    use ureq::typestate::AgentScope;
    use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
    use ureq::unversioned::transport::LazyBuffers;

    use super::*;

    /// A transport that answers each `await_input` with the next scripted
    /// result, appending the bytes of an `Ok`, and records the timeout it
    /// was given.
    #[derive(Debug)]
    struct Script {
        buffers: LazyBuffers,
        steps: VecDeque<Result<Vec<u8>, io::ErrorKind>>,
        seen: Vec<NextTimeout>,
    }

    impl Script {
        fn new(steps: Vec<Result<Vec<u8>, io::ErrorKind>>) -> Script {
            Script {
                buffers: LazyBuffers::new(1024, 1024),
                steps: steps.into(),
                seen: vec![],
            }
        }
    }

    impl Transport for Script {
        fn buffers(&mut self) -> &mut dyn Buffers {
            &mut self.buffers
        }

        fn transmit_output(&mut self, _: usize, _: NextTimeout) -> Result<(), ureq::Error> {
            Ok(())
        }

        fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
            self.seen.push(timeout);
            match self.steps.pop_front().expect("a scripted step") {
                Ok(bytes) => {
                    let buf = self.buffers.input_append_buf();
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    self.buffers.input_appended(bytes.len());
                    Ok(!bytes.is_empty())
                }
                Err(kind) => Err(ureq::Error::Io(io::Error::new(kind, "scripted"))),
            }
        }

        fn is_open(&mut self) -> bool {
            true
        }
    }

    /// Two settings ureq has since 3.5. A type's own method is called before
    /// a trait's, so these, which do nothing, are called only on 3.4.
    #[allow(dead_code)]
    trait PerIo: Sized {
        fn timeout_per_read(self, _: Option<Duration>) -> Self {
            self
        }
        fn timeout_per_write(self, _: Option<Duration>) -> Self {
            self
        }
    }

    impl PerIo for ConfigBuilder<AgentScope> {}

    /// A `NextTimeout` that never happens, with a per-read and a per-write
    /// timeout set in it where ureq has them. ureq makes it, for the
    /// resolver of a request that goes no further: writing one out takes
    /// every field, and those differ between the versions these tests
    /// compile against.
    fn forever() -> NextTimeout {
        #[derive(Debug)]
        struct Keep(Arc<Mutex<Option<NextTimeout>>>);
        impl Resolver for Keep {
            fn resolve(
                &self,
                _: &ureq::http::Uri,
                _: &Config,
                timeout: NextTimeout,
            ) -> Result<ResolvedSocketAddrs, ureq::Error> {
                *self.0.lock().unwrap() = Some(timeout);
                Err(ureq::Error::HostNotFound)
            }
        }

        let kept = Arc::new(Mutex::new(None));
        let config = Agent::config_builder()
            .proxy(None)
            .timeout_per_read(Some(Duration::from_secs(7)))
            .timeout_per_write(Some(Duration::from_secs(8)))
            .build();
        Agent::with_parts(config, connector(), Keep(kept.clone()))
            .get("http://host.invalid/")
            .call()
            .unwrap_err();
        let timeout = kept.lock().unwrap().expect("the resolver was asked");
        assert!(timeout.after.is_not_happening(), "{timeout:?}");
        timeout
    }

    /// `timeout`, happening after `after` for `reason`.
    fn sooner(mut timeout: NextTimeout, after: Duration, reason: ureq::Timeout) -> NextTimeout {
        timeout.after = time::Duration::Exact(after);
        timeout.reason = reason;
        timeout
    }

    /// The three errors ureq takes for the end of a close-delimited body
    /// (run.rs 808-820 in 3.6.1), which is how a TLS stream that ends
    /// without `close_notify` reaches it (rustls says `UnexpectedEof`), are
    /// errors of another kind after the wrapper, each saying what happened.
    #[test]
    fn an_unclean_close_is_an_error_ureq_reports() {
        for (kind, words) in [
            (io::ErrorKind::UnexpectedEof, "without a TLS close_notify"),
            (io::ErrorKind::ConnectionReset, "reset the connection"),
            (io::ErrorKind::ConnectionAborted, "was aborted"),
        ] {
            let mut t = Checked {
                inner: Script::new(vec![Ok(b"partial".to_vec()), Err(kind)]),
            };
            assert!(t.await_input(forever()).unwrap());
            let e = t.await_input(forever()).unwrap_err();
            let ureq::Error::Io(io) = &e else {
                panic!("{e:?}")
            };
            assert_eq!(io.kind(), io::ErrorKind::Other, "{kind:?}");
            let text = e.to_string();
            assert!(text.contains(words), "{text}");
            assert!(text.contains("before the response was complete"), "{text}");
        }
    }

    /// A clean close, the end ureq already knows, passes through untouched,
    /// and so does any other error.
    #[test]
    fn a_clean_close_and_other_errors_pass_through() {
        let mut t = Checked {
            inner: Script::new(vec![Ok(vec![]), Err(io::ErrorKind::BrokenPipe)]),
        };
        assert!(!t.await_input(forever()).unwrap());
        let e = t.await_input(forever()).unwrap_err();
        let ureq::Error::Io(io) = &e else {
            panic!("{e:?}")
        };
        assert_eq!(io.kind(), io::ErrorKind::BrokenPipe);
    }

    /// Under `idle_cap`, each wait is the shorter of the cap and ureq's own
    /// timeout, and the cap is gone once the read returns.
    #[test]
    fn the_cap_shortens_each_wait_and_only_inside_the_read() {
        let mut t = Idle {
            inner: Script::new(vec![Ok(b"a".to_vec()); 4]),
        };
        let cap = Duration::from_millis(300);
        let forever = forever();
        let soon = sooner(forever, Duration::from_millis(100), ureq::Timeout::Global);
        idle_cap(Some(cap), || {
            t.await_input(forever).unwrap();
            t.await_input(soon).unwrap();
        });
        t.await_input(forever).unwrap();
        idle_cap(None, || t.await_input(forever).unwrap());
        assert_eq!(
            t.inner.seen,
            [
                sooner(forever, cap, ureq::Timeout::RecvBody),
                soon,
                forever,
                forever,
            ]
        );
    }

    /// The cap changes how long a wait may last and why it ended, and hands
    /// on everything else ureq put in the timeout: since 3.5, a per-read and
    /// a per-write timeout, which the socket is what applies.
    #[test]
    fn the_cap_keeps_the_rest_of_the_timeout() {
        let given = forever();
        let text = format!("{given:?}");
        assert!(!text.contains("per_read: None"), "{text}");
        assert!(!text.contains("per_write: None"), "{text}");

        let cap = Duration::from_secs(1);
        let shorter = capped(given, Some(cap));
        assert_eq!(shorter, sooner(given, cap, ureq::Timeout::RecvBody));
        assert_eq!(capped(given, None), given);
        assert_eq!(capped(shorter, Some(cap * 2)), shorter);
    }

    /// A self-signed certificate for `localhost` and its key, made for these
    /// tests. Nothing trusts it: the client below verifies nothing.
    const CERT: &str = "\
-----BEGIN CERTIFICATE-----
MIIBgDCCASWgAwIBAgIUVGepTTiLim8k/K8W5m20WinJkicwCgYIKoZIzj0EAwIw
FDESMBAGA1UEAwwJbG9jYWxob3N0MCAXDTI2MTIzMTIxMDc1NFoYDzIxMjYxMjA3
MjEwNzU0WjAUMRIwEAYDVQQDDAlsb2NhbGhvc3QwWTATBgcqhkjOPQIBBggqhkjO
PQMBBwNCAAQd9a+IbQzn+7q0u2y6NwMkttDPcJM+B7D3fuzfUUMZNqRj9fYfLiNy
T7a+pLtaaebqESe89Re2StVNJfHG+HYNo1MwUTAdBgNVHQ4EFgQUV9Jy/S8kmbzA
Gt2E3ozJHnHSYyQwHwYDVR0jBBgwFoAUV9Jy/S8kmbzAGt2E3ozJHnHSYyQwDwYD
VR0TAQH/BAUwAwEB/zAKBggqhkjOPQQDAgNJADBGAiEA5IQv+o2MhA8Dy1Iis8n0
IcH+KtCDJy97iXM2cxfT4J4CIQD6B1euf0Qf/AiY2XIrMdW/4IRCqTAxmVTuW0Kk
pBDX6Q==
-----END CERTIFICATE-----";
    const KEY: &str = "\
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgUVz77sWbkYDqZbIB
D9T/lr2Pansge/0m5o65Z435nKuhRANCAAQd9a+IbQzn+7q0u2y6NwMkttDPcJM+
B7D3fuzfUUMZNqRj9fYfLiNyT7a+pLtaaebqESe89Re2StVNJfHG+HYN
-----END PRIVATE KEY-----";

    /// An https server on 127.0.0.1 for one request. It answers with a head
    /// declaring `body`, and then hands `send` the body as it goes on the
    /// wire, one TLS record, to write to the socket as it likes. Returns
    /// the URL.
    fn serve_tls(
        body: Vec<u8>,
        send: impl FnOnce(&mut TcpStream, &[u8]) + Send + 'static,
    ) -> String {
        let cert = CertificateDer::from_pem_slice(CERT.as_bytes()).unwrap();
        let key = PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(crate::tls::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_nodelay(true).unwrap();
            let mut tls = rustls::ServerConnection::new(Arc::new(config)).unwrap();
            let mut stream = rustls::Stream::new(&mut tls, &mut socket);
            let mut request = vec![];
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            stream.write_all(head.as_bytes()).unwrap();
            stream.flush().unwrap();
            tls.writer().write_all(&body).unwrap();
            let mut wire = vec![];
            while tls.wants_write() {
                tls.write_tls(&mut wire).unwrap();
            }
            send(&mut socket, &wire);
        });
        url
    }

    /// Read `url`'s body with each wait capped at `cap`.
    fn read_capped(url: &str, cap: Duration) -> Result<Vec<u8>, ureq::Error> {
        let tls = ureq::tls::TlsConfig::builder()
            .unversioned_rustls_crypto_provider(crate::tls::provider())
            .disable_verification(true)
            .build();
        let config = Agent::config_builder().proxy(None).tls_config(tls).build();
        let agent = Agent::with_parts(config, connector(), DefaultResolver::default());
        let mut reader = agent.get(url).call()?.into_body().into_reader();
        let mut out = vec![];
        idle_cap(Some(cap), || reader.read_to_end(&mut out))?;
        Ok(out)
    }

    /// #112 over TLS: the cap bounds each wait for bytes from the socket,
    /// not the arrival of a whole TLS record, of which rustls returns
    /// nothing until all of it is there. Here a record takes four times the
    /// cap to arrive, a piece every 60 ms, and is read whole.
    #[test]
    fn a_tls_record_that_keeps_arriving_is_not_cut() {
        let body = vec![b'x'; 16_000];
        let url = serve_tls(body.clone(), |socket, wire| {
            for piece in wire.chunks(wire.len().div_ceil(20)) {
                std::thread::sleep(Duration::from_millis(60));
                socket.write_all(piece).unwrap();
            }
        });
        let started = std::time::Instant::now();
        assert_eq!(read_capped(&url, Duration::from_millis(300)).unwrap(), body);
        assert!(started.elapsed() > Duration::from_millis(900));
    }

    /// #112 over TLS: a server that goes silent in the middle of a record
    /// fails the read with a body timeout, though ureq has no deadline.
    #[test]
    fn a_tls_record_that_stalls_is_a_body_timeout() {
        let url = serve_tls(vec![b'x'; 16_000], |socket, wire| {
            socket.write_all(&wire[..wire.len() / 2]).unwrap();
            // Silent, and open, until the client gives up.
            let _ = socket.set_read_timeout(Some(Duration::from_secs(10)));
            let _ = socket.read(&mut [0; 1]);
        });
        let started = std::time::Instant::now();
        let e = read_capped(&url, Duration::from_millis(300)).unwrap_err();
        assert!(
            matches!(e, ureq::Error::Timeout(ureq::Timeout::RecvBody)),
            "{e:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
