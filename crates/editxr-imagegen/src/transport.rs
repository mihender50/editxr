//! HTTPS transport (ADR-471 D6) over `ureq` with rustls.
//!
//! The key can only be sent to an [`Endpoint`], and an `Endpoint` can only be
//! the Gemini host over `https`. Redirects are never followed (so the key
//! header cannot be forwarded), connect and total timeouts always apply, and
//! the response body is read through a bounded reader.

use crate::provider::{generate_path, GEMINI_HOST, KEY_HEADER, MAX_RESPONSE_BYTES};
use crate::secret::ApiKey;
use std::fmt;
use std::time::Duration;

/// A URL the key may be sent to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    url: String,
}

/// Why a URL or request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    /// The URL is not `https`.
    InsecureUrl,
    /// The URL's host is not the allowed host, or it carries userinfo, a port,
    /// a query or a fragment.
    HostNotAllowed,
    /// Connect, read or total timeout.
    Timeout,
    /// The response body exceeded the cap.
    ResponseTooLarge,
    /// Connection, DNS or TLS failure.
    Network,
    /// The server answered with a redirect (not followed).
    Redirected,
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InsecureUrl => "refusing to send the key over a non-https URL",
            Self::HostNotAllowed => {
                "refusing to send the key to a host other than the image service"
            }
            Self::Timeout => "the image service did not answer in time",
            Self::ResponseTooLarge => "the image service response is too large",
            Self::Network => "could not reach the image service (network or TLS error)",
            Self::Redirected => {
                "the image service tried to redirect the request; redirects are refused"
            }
        })
    }
}

impl std::error::Error for TransportError {}

impl Endpoint {
    /// The production Gemini `generateContent` endpoint.
    #[must_use]
    pub fn gemini() -> Self {
        Self {
            url: format!("https://{GEMINI_HOST}{}", generate_path()),
        }
    }

    /// Validates a URL: `https` scheme, host exactly [`GEMINI_HOST`], no
    /// userinfo, port, query or fragment.
    ///
    /// # Errors
    ///
    /// [`TransportError::InsecureUrl`] or [`TransportError::HostNotAllowed`].
    pub fn parse(url: &str) -> Result<Self, TransportError> {
        let Some((scheme, rest)) = url.split_once("://") else {
            return Err(TransportError::InsecureUrl);
        };
        if !scheme.eq_ignore_ascii_case("https") {
            return Err(TransportError::InsecureUrl);
        }
        let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.' | ':');
        if !authority.eq_ignore_ascii_case(GEMINI_HOST)
            || !path.chars().all(plain)
            || path.split('/').any(|seg| matches!(seg, "." | ".."))
            || path.contains("..")
        {
            return Err(TransportError::HostNotAllowed);
        }
        Ok(Self {
            url: format!("https://{GEMINI_HOST}{path}"),
        })
    }

    /// The host part of the URL, for consent display and consent lookup.
    #[must_use]
    pub fn host(&self) -> &str {
        let rest = self
            .url
            .split_once("://")
            .map_or(self.url.as_str(), |(_, r)| r);
        rest.split(['/', ':']).next().unwrap_or(rest)
    }

    /// The URL, for display. It never contains the key.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Loopback endpoint for tests with a local server. Compiled only into
    /// test builds, so no production path can aim the key at plain HTTP.
    #[cfg(test)]
    pub(crate) fn loopback(port: u16, path: &str) -> Self {
        Self {
            url: format!("http://127.0.0.1:{port}{path}"),
        }
    }
}

/// Limits applied to every request.
#[derive(Debug, Clone, Copy)]
pub struct TransportLimits {
    /// Connect timeout.
    pub connect_timeout: Duration,
    /// Total time for the whole request including the body.
    pub total_timeout: Duration,
    /// Largest accepted response body.
    pub max_response_bytes: usize,
}

impl Default for TransportLimits {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            total_timeout: Duration::from_secs(120),
            max_response_bytes: MAX_RESPONSE_BYTES,
        }
    }
}

/// A raw HTTP response.
#[derive(Debug)]
pub struct HttpResponse {
    /// Status code.
    pub status: u16,
    /// Body, at most `max_response_bytes`.
    pub body: Vec<u8>,
}

/// Seam for the network, so the worker is tested without one.
pub trait HttpTransport: Send + Sync {
    /// POSTs `body` as JSON to `endpoint` with the key in the key header.
    ///
    /// # Errors
    ///
    /// A [`TransportError`]; the key is never part of it.
    fn post_json(
        &self,
        endpoint: &Endpoint,
        key: &ApiKey,
        body: &[u8],
    ) -> Result<HttpResponse, TransportError>;
}

/// The production transport.
pub struct UreqTransport {
    agent: ureq::Agent,
    max_response_bytes: usize,
}

impl UreqTransport {
    /// HTTPS-only transport with `limits`.
    #[must_use]
    pub fn new(limits: TransportLimits) -> Self {
        Self::build(limits, true)
    }

    fn build(limits: TransportLimits, https_only: bool) -> Self {
        let config = ureq::Agent::config_builder()
            .https_only(https_only)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(limits.connect_timeout))
            .timeout_global(Some(limits.total_timeout))
            .build();
        Self {
            agent: config.into(),
            max_response_bytes: limits.max_response_bytes,
        }
    }

    /// Plain-HTTP transport for the local test server. Test builds only.
    #[cfg(test)]
    pub(crate) fn plain_http_for_tests(limits: TransportLimits) -> Self {
        Self::build(limits, false)
    }
}

impl Default for UreqTransport {
    fn default() -> Self {
        Self::new(TransportLimits::default())
    }
}

/// The key as a header value, marked sensitive so `Debug` output and HTTP
/// stacks that honour the flag never print it. (`ureq` additionally logs only
/// a fixed allow-list of header names, which does not include this one.)
fn key_header_value(key: &ApiKey) -> Result<ureq::http::HeaderValue, TransportError> {
    let mut value =
        ureq::http::HeaderValue::from_str(key.expose()).map_err(|_| TransportError::Network)?;
    value.set_sensitive(true);
    Ok(value)
}

fn map_error(err: &ureq::Error) -> TransportError {
    match err {
        ureq::Error::Timeout(_) => TransportError::Timeout,
        ureq::Error::BodyExceedsLimit(_) => TransportError::ResponseTooLarge,
        ureq::Error::RequireHttpsOnly(_) => TransportError::InsecureUrl,
        _ => TransportError::Network,
    }
}

impl HttpTransport for UreqTransport {
    fn post_json(
        &self,
        endpoint: &Endpoint,
        key: &ApiKey,
        body: &[u8],
    ) -> Result<HttpResponse, TransportError> {
        let key_value = key_header_value(key)?;
        let mut response = self
            .agent
            .post(endpoint.url())
            .header(KEY_HEADER, key_value)
            .header("content-type", "application/json")
            .send(body)
            .map_err(|e| map_error(&e))?;
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            return Err(TransportError::Redirected);
        }
        let limit = u64::try_from(self.max_response_bytes).unwrap_or(u64::MAX);
        let body = response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|e| map_error(&e))?;
        Ok(HttpResponse { status, body })
    }
}

#[cfg(test)]
pub(crate) mod test_server {
    //! A throwaway local HTTP server: records each raw request and answers
    //! with a canned reply. No real network.

    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    pub(crate) struct Server {
        pub port: u16,
        pub requests: Arc<Mutex<Vec<String>>>,
    }

    pub(crate) enum Reply {
        Raw(Vec<u8>),
        /// Accept, read the request, then never answer.
        Stall,
        /// Send headers then trickle the body forever.
        Trickle,
    }

    fn read_request(stream: &mut std::net::TcpStream) -> String {
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while let Ok(n) = stream.read(&mut chunk) {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                let want = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if buf.len() >= end + 4 + want {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    pub(crate) fn http(status_line: &str, extra_headers: &str, body: &[u8]) -> Reply {
        let mut v = format!(
            "HTTP/1.1 {status_line}\r\ncontent-length: {}\r\nconnection: close\r\n{extra_headers}\r\n",
            body.len()
        )
        .into_bytes();
        v.extend_from_slice(body);
        Reply::Raw(v)
    }

    /// Serves `replies` to successive connections, then stops accepting.
    pub(crate) fn serve(replies: Vec<Reply>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&requests);
        std::thread::spawn(move || {
            for reply in replies {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let req = read_request(&mut stream);
                log.lock().unwrap().push(req);
                match reply {
                    Reply::Raw(bytes) => {
                        let _ = stream.write_all(&bytes);
                    }
                    Reply::Stall => std::thread::sleep(Duration::from_secs(3)),
                    Reply::Trickle => {
                        let _ = stream
                            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100000000\r\n\r\n");
                        for _ in 0..30 {
                            if stream.write_all(b"x").is_err() {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            }
        });
        Server { port, requests }
    }
}

#[cfg(test)]
mod tests {
    use super::test_server::{http, serve, Reply};
    use super::*;

    const CANARY: &str = "CANARY-KEY-7f3a9c0d51e84b26";

    fn limits() -> TransportLimits {
        TransportLimits {
            connect_timeout: Duration::from_millis(500),
            total_timeout: Duration::from_millis(800),
            max_response_bytes: 1024,
        }
    }

    fn key() -> ApiKey {
        ApiKey::new(CANARY.into())
    }

    // F-059-UNW-04
    #[test]
    fn only_https_gemini_urls_are_endpoints() {
        assert_eq!(Endpoint::gemini().url(), "https://generativelanguage.googleapis.com/v1beta/models/gemini-nano-banana-2.1:generateContent");
        assert!(Endpoint::parse(
            "https://generativelanguage.googleapis.com/v1beta/models/x:generateContent"
        )
        .is_ok());
        assert!(Endpoint::parse("HTTPS://GenerativeLanguage.googleapis.com/v1beta/x").is_ok());
        assert_eq!(
            Endpoint::parse("http://generativelanguage.googleapis.com/v1beta/x"),
            Err(TransportError::InsecureUrl)
        );
        assert_eq!(
            Endpoint::parse("ftp://generativelanguage.googleapis.com/"),
            Err(TransportError::InsecureUrl)
        );
        assert_eq!(
            Endpoint::parse("generativelanguage.googleapis.com/v1beta"),
            Err(TransportError::InsecureUrl)
        );
        for bad in [
            "https://evil.example/v1beta",
            "https://generativelanguage.googleapis.com.evil.example/v1beta",
            "https://generativelanguage.googleapis.com@evil.example/v1beta",
            concat!(
                "https://evil.example",
                "@generativelanguage.googleapis.com/v1beta"
            ),
            "https://generativelanguage.googleapis.com:8443/v1beta",
            "https://generativelanguage.googleapis.com\\@evil.example/",
            "https://127.0.0.1/v1beta",
            "https://generativelanguage.googleapis.com/v1beta?key=abc",
            "https://generativelanguage.googleapis.com/v1beta#frag",
            "https://generativelanguage.googleapis.com/../x",
            "https://generativelanguage.googleapis.com/a b",
        ] {
            assert_eq!(
                Endpoint::parse(bad),
                Err(TransportError::HostNotAllowed),
                "{bad}"
            );
        }
    }

    // F-059-UBI-01
    #[test]
    fn key_goes_in_the_header_never_the_url_and_body_arrives_intact() {
        let server = serve(vec![http("200 OK", "", br#"{"ok":true}"#)]);
        let t = UreqTransport::plain_http_for_tests(limits());
        let ep = Endpoint::loopback(server.port, "/v1beta/models/m:generateContent");
        let resp = t.post_json(&ep, &key(), br#"{"a":1}"#).unwrap();
        assert_eq!(
            (resp.status, resp.body.as_slice()),
            (200, br#"{"ok":true}"#.as_slice())
        );
        let reqs = server.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        let head = reqs[0].to_lowercase();
        assert!(head.starts_with("post /v1beta/models/m:generatecontent http/1.1"));
        assert!(head.contains(&format!("x-goog-api-key: {}", CANARY.to_lowercase())));
        assert!(
            !head
                .lines()
                .next()
                .unwrap()
                .contains(&CANARY.to_lowercase()),
            "key must not be in the request line"
        );
        assert!(reqs[0].ends_with(r#"{"a":1}"#));
    }

    // F-059-UNW-04
    #[test]
    fn production_transport_refuses_plain_http_and_connects_to_nothing() {
        let server = serve(vec![http("200 OK", "", b"{}")]);
        let t = UreqTransport::new(limits());
        let ep = Endpoint::loopback(server.port, "/x");
        assert_eq!(
            t.post_json(&ep, &key(), b"{}").unwrap_err(),
            TransportError::InsecureUrl
        );
        std::thread::sleep(Duration::from_millis(150));
        assert!(
            server.requests.lock().unwrap().is_empty(),
            "no request, so no key, reached the server"
        );
    }

    // F-059-UNW-04
    #[test]
    fn redirects_are_not_followed_and_the_key_is_not_forwarded() {
        let target = serve(vec![http("200 OK", "", b"{}")]);
        let loc = format!("location: http://127.0.0.1:{}/stolen\r\n", target.port);
        let server = serve(vec![http("302 Found", &loc, b"")]);
        let t = UreqTransport::plain_http_for_tests(limits());
        let ep = Endpoint::loopback(server.port, "/x");
        assert_eq!(
            t.post_json(&ep, &key(), b"{}").unwrap_err(),
            TransportError::Redirected
        );
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(server.requests.lock().unwrap().len(), 1);
        assert!(
            target.requests.lock().unwrap().is_empty(),
            "redirect target was contacted"
        );
    }

    // F-059-UNW-04
    #[test]
    fn a_response_over_the_cap_is_cut_off() {
        let big = vec![b'a'; 4096];
        let server = serve(vec![http("200 OK", "", &big)]);
        let t = UreqTransport::plain_http_for_tests(limits());
        let ep = Endpoint::loopback(server.port, "/x");
        assert_eq!(
            t.post_json(&ep, &key(), b"{}").unwrap_err(),
            TransportError::ResponseTooLarge
        );
    }

    // F-059-UNW-04
    #[test]
    fn a_server_that_never_answers_times_out() {
        let server = serve(vec![Reply::Stall]);
        let t = UreqTransport::plain_http_for_tests(limits());
        let ep = Endpoint::loopback(server.port, "/x");
        let started = std::time::Instant::now();
        assert_eq!(
            t.post_json(&ep, &key(), b"{}").unwrap_err(),
            TransportError::Timeout
        );
        assert!(started.elapsed() < Duration::from_secs(120));
    }

    // F-059-UNW-04
    #[test]
    fn a_trickling_body_is_bounded_by_the_total_timeout() {
        let server = serve(vec![Reply::Trickle]);
        let t = UreqTransport::plain_http_for_tests(limits());
        let ep = Endpoint::loopback(server.port, "/x");
        let started = std::time::Instant::now();
        let err = t.post_json(&ep, &key(), b"{}").unwrap_err();
        assert!(
            matches!(
                err,
                TransportError::Timeout | TransportError::ResponseTooLarge
            ),
            "{err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(120));
    }

    // F-059-UBI-02
    #[test]
    fn transport_errors_never_contain_the_key() {
        for e in [
            TransportError::InsecureUrl,
            TransportError::HostNotAllowed,
            TransportError::Timeout,
            TransportError::ResponseTooLarge,
            TransportError::Network,
            TransportError::Redirected,
        ] {
            assert!(!format!("{e} {e:?}").contains(CANARY));
        }
        // Connection refused: nothing listens on this port.
        let t = UreqTransport::plain_http_for_tests(limits());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let err = t
            .post_json(&Endpoint::loopback(port, "/x"), &key(), b"{}")
            .unwrap_err();
        assert_eq!(err, TransportError::Network);
        assert!(!format!("{err:?}").contains(CANARY));
    }

    // F-059-UBI-02
    #[test]
    fn the_key_header_value_is_marked_sensitive_and_bad_keys_are_refused() {
        let value = key_header_value(&key()).unwrap();
        assert!(value.is_sensitive());
        assert!(
            !format!("{value:?}").contains(CANARY),
            "Debug of a sensitive value is redacted"
        );
        assert_eq!(
            key_header_value(&ApiKey::new("bad\nkey".into())).unwrap_err(),
            TransportError::Network
        );
    }
}
