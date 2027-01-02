#![warn(missing_docs)]
//! A pooled Reqwest backend for outbound HTTP provider calls: an
//! [`HttpTransport`] reaches one provider at a base URL. What a transport
//! does to a call and its answer is the HTTP wire's
//! (`respan_gateway_http::call`), shared with every transport.

use std::sync::Arc;

use bytes::Bytes;
use http::header::{COOKIE, LOCATION};
use http::{HeaderMap, Method, StatusCode, Uri};
use http_body_util::BodyExt;
use respan_gateway_core::Fault;

use respan_gateway_http::call::{CONNECT_TIMEOUT, MAX_BODY, credentials, invalid, own_headers};
use respan_gateway_http::path::Located;
use respan_gateway_http::rules::{is_connection_header, remove_if};
use respan_gateway_http::{Body, ProviderIo, Sent};
use respan_gateway_http::{call::is_credential, call::prepare_call, call::strip_origin_headers};

/// The Reqwest this transport is built on, at its version.
pub use reqwest;

mod network;
pub use network::Network;

/// The most redirects a call follows.
const REDIRECTS: usize = 5;

/// Whether a redirect to a URI is followed.
type Allow = dyn Fn(&Uri) -> bool + Send + Sync;

/// Reaches one provider over HTTP(S) at a base URL, which each call's path
/// extends, sharing one connection pool. A call that names its own location
/// ([`Located`]) goes there instead, if redirects may
/// ([`follow_redirects`](Self::follow_redirects)). It prepares
/// a call ([`prepare_call`]) and strips the response
/// ([`strip_origin_headers`]). It sets no timeout on an answer: timing is
/// [`watchdog`](respan_gateway_http::call::watchdog)'s.
#[derive(Clone)]
pub struct HttpTransport {
    client: reqwest::Client,
    /// The base URL, without a trailing `/`.
    base: String,
    headers: HeaderMap,
    follow: Option<Arc<Allow>>,
}

impl std::fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Header values may be keys.
        f.debug_struct("HttpTransport")
            .field("base", &self.base)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// A network's client for transports: it returns redirects unfollowed, as
/// they are the client's to follow, and gives up connecting after
/// [`CONNECT_TIMEOUT`].
fn client_of(network: &Network) -> Result<reqwest::Client, Fault> {
    network.client("HTTP transport", |builder| {
        Ok(builder
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none()))
    })
}

impl HttpTransport {
    /// A transport to `base_url`: `http` or `https` ([`base_url`](respan_gateway_http::call::base_url)),
    /// else
    /// `Err` with `config`. It connects within 10 s, through
    /// [`Network::shared`], and reads up to 128 MiB of one answer at once,
    /// until told otherwise.
    pub fn new(base_url: impl Into<String>) -> Result<Self, Fault> {
        Ok(Self {
            client: client_of(Network::shared())?,
            base: respan_gateway_http::call::base_url(&base_url.into(), &["http", "https"])?,
            headers: HeaderMap::new(),
            follow: None,
        })
    }

    /// Connect through `network`, sharing its transports' client.
    pub fn with_network(mut self, network: &Network) -> Result<Self, Fault> {
        self.client = client_of(network)?;
        Ok(self)
    }

    /// Send its calls with `client`, in place of a network's: one of your
    /// own, with its proxy, certificates and timeouts. Have it follow no
    /// redirects ([`reqwest::redirect::Policy::none`]); this transport
    /// follows those it is told to ([`follow_redirects`](Self::follow_redirects)).
    pub fn with_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }

    /// Send `headers`, such as the API key, with every call, replacing any
    /// set before, in place of the client's ([`credentials`](respan_gateway_http::call::credentials)).
    /// `Err` with `config` for a connection header.
    pub fn with_headers(mut self, headers: HeaderMap) -> Result<Self, Fault> {
        self.headers = own_headers(headers, is_connection_header)?;
        Ok(self)
    }

    /// Follow a redirect of a `GET` or `HEAD` call to a location `allow`
    /// accepts, up to 5 in a row; any other answer is the client's to follow.
    /// A call that leaves its origin leaves its credentials behind: its
    /// `Authorization`, `Cookie` and every header or query parameter that
    /// names a key, token or secret. A `GET` or `HEAD` call that names its
    /// own location ([`Located`]) is sent to one `allow` accepts, with the
    /// transport's headers at the base's origin and, at another, without
    /// them or any credential of its own; any other fails `upstream`.
    pub fn follow_redirects(
        mut self,
        allow: impl Fn(&Uri) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.follow = Some(Arc::new(allow));
        self
    }

    /// Send an encoded call and return its response.
    pub async fn send(&self, mut call: http::Request<Body>) -> Sent {
        match call.extensions().get::<Located>() {
            Some(Located) => self.locate(&mut call)?,
            None => prepare_call(&mut call, &self.base, &self.headers)?,
        }
        let (mut parts, body) = call.into_parts();
        let no_body = !body.is_streaming() && body.full_bytes().is_none_or(|b| b.is_empty());
        let reads = matches!(parts.method, Method::GET | Method::HEAD);
        let follow = self.follow.as_ref().filter(|_| no_body && reads);
        // A whole call is one frame, or none if empty, and goes with its length.
        let mut body = Some(body);
        let mut hops = 0;
        let resp = loop {
            let sent = match body.take() {
                Some(body) if body.is_streaming() => reqwest::Body::wrap_stream(body),
                Some(body) => body.full_bytes().cloned().unwrap_or_default().into(),
                None => reqwest::Body::from(Bytes::new()),
            };
            let mut head = http::Request::new(sent);
            *head.method_mut() = parts.method.clone();
            *head.uri_mut() = parts.uri.clone();
            *head.headers_mut() = parts.headers.clone();
            let req = reqwest::Request::try_from(head).map_err(invalid)?;
            let resp = self
                .client
                .execute(req)
                .await
                // The error names the provider's URL, which is for logs only.
                .map_err(|e| match e.is_builder() {
                    true => invalid(e),
                    false => Fault::upstream("the provider could not be reached").with_source(e),
                })?;
            let next = follow.and_then(|allow| redirect(&resp, &parts.uri, allow.as_ref()));
            match next {
                Some(next) if hops < REDIRECTS => {
                    if origin(&next) != origin(&parts.uri) {
                        leave_origin(&mut parts.headers);
                    }
                    parts.uri = next;
                    hops += 1;
                }
                _ => break resp,
            }
        };
        // A plain-HTTP proxy's refusal comes back as an answer.
        if resp.status() == http::StatusCode::PROXY_AUTHENTICATION_REQUIRED {
            return Err(Fault::upstream(
                "the proxy refused the gateway (407): check the user and password in its URL",
            ));
        }
        if resp.status() == http::StatusCode::SWITCHING_PROTOCOLS {
            return Err(Fault::upstream(
                "the provider switched protocols, which this transport does not",
            ));
        }
        let broke = |e| Fault::upstream("the provider's body broke off").with_source(e);
        let mut resp = http::Response::from(resp)
            .map(|body| Body::stream(body.map_err(broke).into_data_stream()));
        strip_origin_headers(resp.headers_mut());
        Ok((resp, None))
    }

    /// Make `call`, which names its own location, the request sent there:
    /// its keys decided as any call's at the base's origin, and left behind
    /// at another.
    fn locate(&self, call: &mut http::Request<Body>) -> Result<(), Fault> {
        let reads = matches!(*call.method(), Method::GET | Method::HEAD);
        let allowed = self.follow.as_ref().is_some_and(|allow| allow(call.uri()));
        if !(reads && allowed) {
            return Err(Fault::upstream(
                "the provider named a location its calls do not go to",
            ));
        }
        let base = self.base.parse::<Uri>().map_err(invalid)?;
        match origin(call.uri()) == origin(&base) {
            true => credentials(call, &self.headers),
            false => leave_origin(call.headers_mut()),
        }
        Ok(())
    }

    /// A provider factory sharing this client's pool and configuration.
    pub fn connect(
        self,
    ) -> impl Fn(respan_gateway_core::Extensions) -> ProviderIo + Clone + Send + Sync + 'static
    {
        let client = Arc::new(self);
        respan_gateway_http::connect(
            move |request| {
                let client = client.clone();
                async move { client.send(request).await }
            },
            MAX_BODY,
        )
    }
}

/// `answer`'s body as JSON, read up to the default limit. An answer other
/// than a success is the provider's refusal
/// ([`provider_fault`](respan_gateway_http_faults::provider_fault)), and a
/// body that is no JSON, or larger, an `upstream` fault.
pub async fn json(answer: http::Response<Body>) -> Result<serde_json::Value, Fault> {
    let (head, body) = answer.into_parts();
    let body = body.read_answer(MAX_BODY).await?;
    if !head.status.is_success() {
        let answer = http::Response::from_parts(head, body);
        return Err(respan_gateway_http_faults::provider_fault(answer));
    }
    serde_json::from_slice(&body).map_err(|_| Fault::upstream("its answer is not JSON"))
}

/// Why a call that failed with `e` could not reach its provider, naming no
/// URL, as the error itself does: `could not be reached: <cause>`.
pub fn unreachable(e: &reqwest::Error) -> String {
    let mut cause = None;
    let mut next = std::error::Error::source(e);
    while let Some(e) = next {
        cause = Some(e.to_string());
        next = e.source();
    }
    let cause = match (cause, e.is_timeout()) {
        (Some(cause), _) => cause,
        (None, true) => "timed out".to_owned(),
        (None, false) => "the connection failed".to_owned(),
    };
    format!("could not be reached: {cause}")
}

/// Where `resp`, an answer to a call to `from`, redirects it, if `allow`
/// accepts that.
fn redirect(resp: &reqwest::Response, from: &Uri, allow: &Allow) -> Option<Uri> {
    let redirects = matches!(
        resp.status(),
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    );
    let location = resp.headers().get(LOCATION)?.to_str().ok()?;
    let to = reqwest::Url::parse(&from.to_string())
        .ok()?
        .join(location)
        .ok()?;
    let to: Uri = to.as_str().parse().ok()?;
    (redirects && allow(&to)).then_some(to)
}

/// A URI's scheme, host and port.
fn origin(uri: &Uri) -> (Option<&str>, Option<&str>, Option<u16>) {
    (uri.scheme_str(), uri.host(), uri.port_u16())
}

/// Remove from `headers` what only the origin they were meant for may see.
/// `Authorization` and `Proxy-Authorization` name a credential too.
fn leave_origin(headers: &mut HeaderMap) {
    headers.remove(COOKIE);
    remove_if(headers, |n| is_credential(n.as_str()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;
    use http::header::AUTHORIZATION;

    /// A `method` call that names `url` as its location, carrying a key of
    /// its own.
    fn located(method: Method, url: &str) -> http::Request<Body> {
        let (mut head, body) = http::Request::new(Body::full("")).into_parts();
        head.method = method;
        head.headers
            .insert("x-api-key", HeaderValue::from_static("own"));
        respan_gateway_http::path::set_location(&mut head, url).expect("a URL");
        http::Request::from_parts(head, body)
    }

    #[test]
    fn a_located_call_goes_where_redirects_may_and_leaves_its_key_at_another_origin() {
        let key = HeaderMap::from_iter([(AUTHORIZATION, HeaderValue::from_static("Bearer k"))]);
        let regions = |uri: &Uri| uri.host().is_some_and(|h| h.ends_with(".api.example"));
        let transport = HttpTransport::new("https://api.example/v1")
            .and_then(|t| t.with_headers(key))
            .expect("a transport");
        let mut call = located(Method::GET, "https://eu1.api.example/v1/result?id=7");
        assert!(
            transport.locate(&mut call).is_err(),
            "no location is allowed"
        );

        let transport = transport.follow_redirects(regions);
        transport.locate(&mut call).expect("allowed");
        assert_eq!(call.uri(), "https://eu1.api.example/v1/result?id=7");
        assert!(call.headers().is_empty(), "another origin gets no key");

        let mut call = located(Method::GET, "https://api.example/v2/result?id=7");
        assert!(transport.locate(&mut call).is_err(), "not a region");
        let mut call = located(Method::POST, "https://eu1.api.example/v1/result");
        assert!(transport.locate(&mut call).is_err(), "only a read");
    }

    #[test]
    fn a_located_call_at_the_bases_origin_carries_the_transports_key() {
        let key = HeaderMap::from_iter([(AUTHORIZATION, HeaderValue::from_static("Bearer k"))]);
        let transport = HttpTransport::new("https://api.example/v1")
            .and_then(|t| t.with_headers(key))
            .expect("a transport")
            .follow_redirects(|uri| uri.host() == Some("api.example"));
        let mut call = located(Method::GET, "https://api.example/v2/result?id=7");
        transport.locate(&mut call).expect("allowed");
        assert_eq!(call.uri(), "https://api.example/v2/result?id=7");
        let sent = call.headers().get(AUTHORIZATION).map(HeaderValue::as_bytes);
        assert_eq!(sent, Some(&b"Bearer k"[..]));
        assert!(call.headers().get("x-api-key").is_none());
    }

    fn answer(body: impl Into<Bytes>) -> http::Response<Body> {
        http::Response::new(Body::full(body))
    }

    #[tokio::test]
    async fn an_answer_is_read_as_json_up_to_the_limit() {
        let read = json(answer(r#"{"data":[]}"#)).await;
        assert_eq!(read.ok(), Some(serde_json::json!({"data": []})));
        // Regression: a listing was read whole, however large.
        let over = json(answer(vec![b' '; MAX_BODY + 1])).await;
        let fault = over.err().map(|f| f.message().to_owned());
        let said = format!("the provider's answer is over the limit of {MAX_BODY} bytes");
        assert_eq!(fault.as_deref(), Some(said.as_str()));
    }
}
