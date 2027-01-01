use std::collections::{HashMap, HashSet};
use std::error::Error as StdError;
use std::future::Future;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use base64::Engine;
use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderValue, PROXY_AUTHORIZATION};
use hyper::rt::{Read as HyperRead, ReadBufCursor, Write as HyperWrite};
use hyper::{Request, Response, Uri};
use hyper_rustls::{HttpsConnector, MaybeHttpsStream};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{Connected, Connection, HttpConnector};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use parking_lot::Mutex;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tower_service::Service;
use url::Url;

const MAX_CACHED_PROXY_CLIENTS: usize = 64;
const MAX_WARM_AUTHORITIES: usize = 128;
const POOLED_SEND_REPLAY_MAX_ELAPSED: Duration = Duration::from_millis(1_000);
const MAX_CONNECT_RESPONSE_BYTES: usize = 16 * 1024;

type DirectRawClient = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;
type ProxiedRawClient = Client<HttpsConnector<ProxyTcpConnector>, Full<Bytes>>;
type ProxiedClientEntry = (ProxiedRawClient, Option<HeaderValue>);
type ProxiedClientCache = Arc<Mutex<HashMap<String, ProxiedClientEntry>>>;

#[derive(Clone)]
pub struct UpstreamClient {
    direct: DirectRawClient,
    connect_timeout: Duration,
    pool_idle_timeout: Duration,
    pool_max_idle_per_host: usize,
    proxied: ProxiedClientCache,
    warm_authorities: Arc<Mutex<HashSet<String>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProxyKind {
    Http,
    Https,
    Socks5 { remote_dns: bool },
}

#[derive(Clone, Debug)]
struct ParsedProxy {
    kind: ProxyKind,
    host: String,
    port: u16,
    username: Option<String>,
    password: Option<String>,
    basic_auth_header: Option<HeaderValue>,
}

impl ParsedProxy {
    fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let parsed = Url::parse(trimmed).map_err(|e| format!("invalid proxy URL: {e}"))?;
        let kind = match parsed.scheme().to_ascii_lowercase().as_str() {
            "http" => ProxyKind::Http,
            "https" => ProxyKind::Https,
            "socks5" => ProxyKind::Socks5 { remote_dns: false },
            "socks5h" => ProxyKind::Socks5 { remote_dns: true },
            other => {
                return Err(format!(
                    "unsupported proxy scheme '{other}' (expected http, https, socks5, or socks5h)"
                ));
            }
        };
        let host = parsed
            .host_str()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .ok_or_else(|| "proxy URL is missing host".to_string())?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let port = parsed.port_or_known_default().unwrap_or(match kind {
            ProxyKind::Http => 80,
            ProxyKind::Https => 443,
            ProxyKind::Socks5 { .. } => 1080,
        });
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err("proxy URL must not contain query string or fragment".to_string());
        }
        if !matches!(parsed.path(), "" | "/") {
            return Err("proxy URL must not contain a path".to_string());
        }

        let username = if parsed.username().is_empty() {
            None
        } else {
            Some(percent_decode(parsed.username()))
        };
        let password = parsed.password().map(percent_decode);
        let basic_auth_header = if username.is_some() || password.is_some() {
            let user = username.as_deref().unwrap_or("");
            let pass = password.as_deref().unwrap_or("");
            let encoded =
                base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
            let value = HeaderValue::from_str(&format!("Basic {encoded}"))
                .map_err(|_| "invalid proxy credentials for HTTP Basic header".to_string())?;
            Some(value)
        } else {
            None
        };

        Ok(Self {
            kind,
            host,
            port,
            username,
            password,
            basic_auth_header,
        })
    }

    fn proxy_https_uri(&self) -> Result<Uri, String> {
        let authority = format_host_port(&self.host, self.port);
        format!("https://{authority}/")
            .parse::<Uri>()
            .map_err(|e| format!("invalid https proxy URI: {e}"))
    }
}

pub fn validate_proxy_url(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.eq_ignore_ascii_case("direct") {
        return Ok(Some("direct".to_string()));
    }
    let _ = ParsedProxy::parse(trimmed)?;
    Ok(Some(trimmed.to_string()))
}

pub fn mask_proxy_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("direct") {
        return "direct".to_string();
    }
    let Ok(mut parsed) = Url::parse(trimmed) else {
        return trimmed.to_string();
    };
    if parsed.password().is_some() {
        let _ = parsed.set_password(Some("****"));
    }
    let rendered = parsed.to_string();
    rendered.trim_end_matches('/').to_string()
}

pub fn resolve_effective_proxy<'a>(
    provider_proxy: Option<&'a str>,
    global_proxy: Option<&'a str>,
) -> Option<&'a str> {
    if let Some(p) = provider_proxy.map(str::trim).filter(|s| !s.is_empty()) {
        if p.eq_ignore_ascii_case("direct") {
            return None;
        }
        return Some(p);
    }
    global_proxy
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("direct"))
}

pub fn new_upstream_client(
    connect_timeout: Duration,
    pool_idle_timeout: Duration,
    pool_max_idle_per_host: usize,
) -> Result<UpstreamClient, String> {
    let direct = build_direct_client(connect_timeout, pool_idle_timeout, pool_max_idle_per_host)?;
    Ok(UpstreamClient {
        direct,
        connect_timeout,
        pool_idle_timeout,
        pool_max_idle_per_host,
        proxied: Arc::new(Mutex::new(HashMap::new())),
        warm_authorities: Arc::new(Mutex::new(HashSet::new())),
    })
}

fn clone_full_bytes_request(
    method: &hyper::Method,
    uri: &Uri,
    version: hyper::Version,
    headers: &hyper::HeaderMap,
    body: &Bytes,
) -> Request<Full<Bytes>> {
    let mut req = Request::new(Full::new(body.clone()));
    *req.method_mut() = method.clone();
    *req.uri_mut() = uri.clone();
    *req.version_mut() = version;
    *req.headers_mut() = headers.clone();
    req
}

fn should_replay_pooled_send_error(
    err: &hyper_util::client::legacy::Error,
    authority_was_warm: bool,
    elapsed: Duration,
) -> bool {
    if err.is_connect() {
        return false;
    }
    if let Some(hyper_err) = err
        .source()
        .and_then(|source| source.downcast_ref::<hyper::Error>())
        && (hyper_err.is_canceled() || hyper_err.is_closed())
    {
        return true;
    }
    authority_was_warm && err.connect_info().is_some() && elapsed < POOLED_SEND_REPLAY_MAX_ELAPSED
}

impl UpstreamClient {
    fn pool_authority_key(uri: &Uri, proxy_url: Option<&str>) -> Option<String> {
        let authority = uri.authority()?.as_str();
        let scheme = uri.scheme_str().unwrap_or("http");
        Some(match proxy_url {
            Some(proxy) => format!("{proxy}|{scheme}://{authority}"),
            None => format!("{scheme}://{authority}"),
        })
    }

    fn is_warm_authority(&self, key: Option<&str>) -> bool {
        key.is_some_and(|k| self.warm_authorities.lock().contains(k))
    }

    fn mark_warm_authority(&self, key: Option<String>) {
        let Some(key) = key else {
            return;
        };
        let mut guard = self.warm_authorities.lock();
        if !guard.contains(&key) {
            if guard.len() >= MAX_WARM_AUTHORITIES {
                guard.clear();
            }
            guard.insert(key);
        }
    }

    pub async fn request(
        &self,
        req: Request<Full<Bytes>>,
    ) -> Result<Response<Incoming>, hyper_util::client::legacy::Error> {
        self.direct.request(req).await
    }

    pub async fn request_with_proxy(
        &self,
        mut req: Request<Full<Bytes>>,
        proxy_url: Option<&str>,
    ) -> Result<Response<Incoming>, String> {
        let normalized_proxy = proxy_url
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("direct"));
        let proxied_entry = match normalized_proxy {
            Some(url) => Some(self.get_or_build_proxied_client(url)?),
            None => None,
        };
        if let Some((_, ref basic_auth_header)) = proxied_entry {
            let is_plain_http_target = req
                .uri()
                .scheme_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("http"));
            if is_plain_http_target
                && let Some(auth_val) = basic_auth_header
                && !req.headers().contains_key(PROXY_AUTHORIZATION)
            {
                req.headers_mut()
                    .insert(PROXY_AUTHORIZATION, auth_val.clone());
            }
        }

        let authority_key = Self::pool_authority_key(req.uri(), normalized_proxy);
        let authority_was_warm = self.is_warm_authority(authority_key.as_deref());
        let method = req.method().clone();
        let uri = req.uri().clone();
        let version = req.version();
        let headers = req.headers().clone();
        let (parts, full_body) = req.into_parts();
        let body_bytes = http_body_util::BodyExt::collect(full_body)
            .await
            .map(|collected| collected.to_bytes())
            .unwrap_or_default();
        let first_req = Request::from_parts(parts, Full::new(body_bytes.clone()));

        let started = Instant::now();
        let first_result = match proxied_entry.as_ref() {
            Some((client, _)) => client.request(first_req).await,
            None => self.direct.request(first_req).await,
        };

        match first_result {
            Ok(resp) => {
                self.mark_warm_authority(authority_key);
                Ok(resp)
            }
            Err(err) => {
                let elapsed = started.elapsed();
                if let Some(info) = err.connect_info() {
                    info.poison();
                }
                if should_replay_pooled_send_error(&err, authority_was_warm, elapsed) {
                    let retry_req =
                        clone_full_bytes_request(&method, &uri, version, &headers, &body_bytes);
                    let retry_res = match proxied_entry.as_ref() {
                        Some((client, _)) => client.request(retry_req).await,
                        None => self.direct.request(retry_req).await,
                    };
                    return match retry_res {
                        Ok(resp) => {
                            self.mark_warm_authority(authority_key);
                            Ok(resp)
                        }
                        Err(retry_err) => {
                            if let Some(info) = retry_err.connect_info() {
                                info.poison();
                            }
                            Err(retry_err.to_string())
                        }
                    };
                }
                Err(err.to_string())
            }
        }
    }

    fn get_or_build_proxied_client(
        &self,
        proxy_url: &str,
    ) -> Result<(ProxiedRawClient, Option<HeaderValue>), String> {
        {
            let guard = self.proxied.lock();
            if let Some(cached) = guard.get(proxy_url) {
                return Ok(cached.clone());
            }
        }

        let parsed = ParsedProxy::parse(proxy_url)?;
        let is_http_proxy = matches!(parsed.kind, ProxyKind::Http | ProxyKind::Https);
        let plain_http_auth = if is_http_proxy {
            parsed.basic_auth_header.clone()
        } else {
            None
        };
        let proxy_tls_connector = if matches!(parsed.kind, ProxyKind::Https) {
            Some(build_https_connector(self.connect_timeout)?)
        } else {
            None
        };

        let connector = ProxyTcpConnector {
            proxy: Arc::new(parsed),
            connect_timeout: self.connect_timeout,
            proxy_tls_connector,
        };
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_native_roots()
            .map_err(|e| e.to_string())?
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .wrap_connector(connector);

        let mut builder = Client::builder(TokioExecutor::new());
        builder
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(self.pool_idle_timeout)
            .pool_max_idle_per_host(self.pool_max_idle_per_host);
        let client = builder.build(https);

        let mut guard = self.proxied.lock();
        if guard.len() >= MAX_CACHED_PROXY_CLIENTS {
            guard.clear();
        }
        guard.insert(
            proxy_url.to_string(),
            (client.clone(), plain_http_auth.clone()),
        );
        Ok((client, plain_http_auth))
    }
}

fn build_https_connector(
    connect_timeout: Duration,
) -> Result<HttpsConnector<HttpConnector>, String> {
    let mut http = HttpConnector::new();
    http.enforce_http(false);
    http.set_connect_timeout(Some(connect_timeout));
    Ok(hyper_rustls::HttpsConnectorBuilder::new()
        .with_native_roots()
        .map_err(|e| e.to_string())?
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .wrap_connector(http))
}

fn build_direct_client(
    connect_timeout: Duration,
    pool_idle_timeout: Duration,
    pool_max_idle_per_host: usize,
) -> Result<DirectRawClient, String> {
    let https = build_https_connector(connect_timeout)?;
    let mut builder = Client::builder(TokioExecutor::new());
    // hyper-util only performs proactive idle eviction when a timer is installed.
    // Keep the pool bounded so traffic bursts cannot retain every HTTP/1 connection forever.
    builder
        .pool_timer(TokioTimer::new())
        .pool_idle_timeout(pool_idle_timeout)
        .pool_max_idle_per_host(pool_max_idle_per_host);
    Ok(builder.build(https))
}

#[derive(Clone)]
struct ProxyTcpConnector {
    proxy: Arc<ParsedProxy>,
    connect_timeout: Duration,
    proxy_tls_connector: Option<HttpsConnector<HttpConnector>>,
}

enum ProxyStreamInner {
    Tcp(TokioIo<TcpStream>),
    HttpsProxy(Box<MaybeHttpsStream<TokioIo<TcpStream>>>),
}

struct ProxyStream {
    inner: ProxyStreamInner,
    is_http_proxy: bool,
}

impl Connection for ProxyStream {
    fn connected(&self) -> Connected {
        let base = match &self.inner {
            ProxyStreamInner::Tcp(_) => Connected::new(),
            ProxyStreamInner::HttpsProxy(stream) => stream.connected(),
        };
        if self.is_http_proxy {
            base.proxy(true)
        } else {
            base
        }
    }
}

impl HyperRead for ProxyStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            ProxyStreamInner::Tcp(io) => Pin::new(io).poll_read(cx, buf),
            ProxyStreamInner::HttpsProxy(io) => Pin::new(io.as_mut()).poll_read(cx, buf),
        }
    }
}

impl HyperWrite for ProxyStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut self.get_mut().inner {
            ProxyStreamInner::Tcp(io) => Pin::new(io).poll_write(cx, buf),
            ProxyStreamInner::HttpsProxy(io) => Pin::new(io.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            ProxyStreamInner::Tcp(io) => Pin::new(io).poll_flush(cx),
            ProxyStreamInner::HttpsProxy(io) => Pin::new(io.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            ProxyStreamInner::Tcp(io) => Pin::new(io).poll_shutdown(cx),
            ProxyStreamInner::HttpsProxy(io) => Pin::new(io.as_mut()).poll_shutdown(cx),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match &self.inner {
            ProxyStreamInner::Tcp(io) => io.is_write_vectored(),
            ProxyStreamInner::HttpsProxy(io) => io.is_write_vectored(),
        }
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match &mut self.get_mut().inner {
            ProxyStreamInner::Tcp(io) => Pin::new(io).poll_write_vectored(cx, bufs),
            ProxyStreamInner::HttpsProxy(io) => Pin::new(io.as_mut()).poll_write_vectored(cx, bufs),
        }
    }
}

impl Service<Uri> for ProxyTcpConnector {
    type Response = ProxyStream;
    type Error = Box<dyn StdError + Send + Sync>;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, dst: Uri) -> Self::Future {
        let proxy = self.proxy.clone();
        let timeout = self.connect_timeout;
        let tls_connector = self.proxy_tls_connector.clone();

        Box::pin(async move {
            let target_host = dst
                .host()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing target host"))?
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_string();
            let is_https_target = dst
                .scheme_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("https"));
            let target_port = dst
                .port_u16()
                .unwrap_or(if is_https_target { 443 } else { 80 });

            tokio::time::timeout(
                timeout,
                establish_proxy_stream(
                    &proxy,
                    tls_connector,
                    &target_host,
                    target_port,
                    is_https_target,
                ),
            )
            .await
            .map_err(|_| -> Box<dyn StdError + Send + Sync> {
                Box::new(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("proxy connect timed out after {timeout:?}"),
                ))
            })?
        })
    }
}

async fn establish_proxy_stream(
    proxy: &ParsedProxy,
    tls_connector: Option<HttpsConnector<HttpConnector>>,
    target_host: &str,
    target_port: u16,
    is_https_target: bool,
) -> Result<ProxyStream, Box<dyn StdError + Send + Sync>> {
    match proxy.kind {
        ProxyKind::Http => {
            let addr = format_host_port(&proxy.host, proxy.port);
            let mut tcp = TcpStream::connect(&addr).await?;
            let _ = tcp.set_nodelay(true);
            if is_https_target {
                http_connect_handshake(&mut tcp, target_host, target_port, proxy).await?;
                Ok(ProxyStream {
                    inner: ProxyStreamInner::Tcp(TokioIo::new(tcp)),
                    is_http_proxy: false,
                })
            } else {
                Ok(ProxyStream {
                    inner: ProxyStreamInner::Tcp(TokioIo::new(tcp)),
                    is_http_proxy: true,
                })
            }
        }
        ProxyKind::Https => {
            let mut connector = tls_connector
                .ok_or_else(|| io::Error::other("missing TLS connector for https proxy"))?;
            let proxy_uri = proxy
                .proxy_https_uri()
                .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;
            let stream = connector.call(proxy_uri).await?;
            if is_https_target {
                let mut compat = TokioIo::new(stream);
                http_connect_handshake(&mut compat, target_host, target_port, proxy).await?;
                Ok(ProxyStream {
                    inner: ProxyStreamInner::HttpsProxy(Box::new(compat.into_inner())),
                    is_http_proxy: false,
                })
            } else {
                Ok(ProxyStream {
                    inner: ProxyStreamInner::HttpsProxy(Box::new(stream)),
                    is_http_proxy: true,
                })
            }
        }
        ProxyKind::Socks5 { remote_dns } => {
            let addr = format_host_port(&proxy.host, proxy.port);
            let mut tcp = TcpStream::connect(&addr).await?;
            let _ = tcp.set_nodelay(true);
            socks5_handshake(&mut tcp, target_host, target_port, proxy, remote_dns).await?;
            Ok(ProxyStream {
                inner: ProxyStreamInner::Tcp(TokioIo::new(tcp)),
                is_http_proxy: false,
            })
        }
    }
}

async fn http_connect_handshake<S>(
    stream: &mut S,
    target_host: &str,
    target_port: u16,
    proxy: &ParsedProxy,
) -> Result<(), Box<dyn StdError + Send + Sync>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let authority = format_host_port(target_host, target_port);
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = &proxy.basic_auth_header
        && let Ok(auth_str) = auth.to_str()
    {
        req.push_str(&format!("Proxy-Authorization: {auth_str}\r\n"));
    }
    req.push_str("Proxy-Connection: Keep-Alive\r\n\r\n");
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;

    let mut response = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while response.len() < MAX_CONNECT_RESPONSE_BYTES {
        let n = stream.read(&mut byte).await?;
        if n == 0 {
            return Err(Box::new(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "proxy closed connection during HTTP CONNECT",
            )));
        }
        response.push(byte[0]);
        if response.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header_text = String::from_utf8_lossy(&response);
    let first_line = header_text.lines().next().unwrap_or("");
    let status_code = first_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status_code) {
        return Err(Box::new(io::Error::other(format!(
            "HTTP proxy CONNECT failed: {}",
            first_line.trim()
        ))));
    }
    Ok(())
}

async fn socks5_handshake(
    stream: &mut TcpStream,
    target_host: &str,
    target_port: u16,
    proxy: &ParsedProxy,
    remote_dns: bool,
) -> Result<(), Box<dyn StdError + Send + Sync>> {
    let has_auth = proxy.username.is_some() || proxy.password.is_some();
    if has_auth {
        stream.write_all(&[0x05, 0x02, 0x00, 0x02]).await?;
    } else {
        stream.write_all(&[0x05, 0x01, 0x00]).await?;
    }
    stream.flush().await?;

    let mut method_resp = [0u8; 2];
    stream.read_exact(&mut method_resp).await?;
    if method_resp[0] != 0x05 {
        return Err(Box::new(io::Error::other(format!(
            "invalid SOCKS5 server version: {}",
            method_resp[0]
        ))));
    }
    match method_resp[1] {
        0x00 => {}
        0x02 => {
            let user = proxy.username.as_deref().unwrap_or("").as_bytes();
            let pass = proxy.password.as_deref().unwrap_or("").as_bytes();
            if user.len() > 255 || pass.len() > 255 {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SOCKS5 username/password exceeds 255 bytes",
                )));
            }
            let mut auth_buf = Vec::with_capacity(3 + user.len() + pass.len());
            auth_buf.push(0x01);
            auth_buf.push(user.len() as u8);
            auth_buf.extend_from_slice(user);
            auth_buf.push(pass.len() as u8);
            auth_buf.extend_from_slice(pass);
            stream.write_all(&auth_buf).await?;
            stream.flush().await?;

            let mut auth_resp = [0u8; 2];
            stream.read_exact(&mut auth_resp).await?;
            if auth_resp[1] != 0x00 {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "SOCKS5 username/password authentication rejected",
                )));
            }
        }
        0xFF => {
            return Err(Box::new(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "SOCKS5 proxy rejected authentication methods",
            )));
        }
        other => {
            return Err(Box::new(io::Error::other(format!(
                "unsupported SOCKS5 authentication method: {other}"
            ))));
        }
    }

    let mut req = Vec::with_capacity(6 + target_host.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]); // VER=5, CMD=CONNECT, RSV=0

    if let Ok(ip) = target_host.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                req.push(0x01);
                req.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                req.push(0x04);
                req.extend_from_slice(&v6.octets());
            }
        }
    } else if remote_dns || target_host.len() <= 255 {
        if target_host.len() > 255 {
            return Err(Box::new(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SOCKS5 target hostname exceeds 255 bytes",
            )));
        }
        req.push(0x03);
        req.push(target_host.len() as u8);
        req.extend_from_slice(target_host.as_bytes());
    } else {
        return Err(Box::new(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SOCKS5 target hostname is too long",
        )));
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    stream.write_all(&req).await?;
    stream.flush().await?;

    let mut head = [0u8; 4];
    stream.read_exact(&mut head).await?;
    if head[0] != 0x05 {
        return Err(Box::new(io::Error::other("invalid SOCKS5 reply version")));
    }
    if head[1] != 0x00 {
        return Err(Box::new(io::Error::other(format!(
            "SOCKS5 CONNECT failed with reply code 0x{:02x}",
            head[1]
        ))));
    }
    match head[3] {
        0x01 => {
            let mut rest = [0u8; 6];
            stream.read_exact(&mut rest).await?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut rest = vec![0u8; len[0] as usize + 2];
            stream.read_exact(&mut rest).await?;
        }
        0x04 => {
            let mut rest = [0u8; 18];
            stream.read_exact(&mut rest).await?;
        }
        atyp => {
            return Err(Box::new(io::Error::other(format!(
                "invalid SOCKS5 bound address type 0x{atyp:02x}"
            ))));
        }
    }
    Ok(())
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use tokio::net::TcpListener;

    #[test]
    fn validates_and_masks_proxy_urls() {
        assert_eq!(validate_proxy_url("").unwrap(), None);
        assert_eq!(
            validate_proxy_url("DIRECT").unwrap(),
            Some("direct".to_string())
        );
        assert_eq!(
            validate_proxy_url("http://alice:s3cr3t@127.0.0.1:8080").unwrap(),
            Some("http://alice:s3cr3t@127.0.0.1:8080".to_string())
        );
        assert_eq!(
            validate_proxy_url("socks5h://user:p%40ss@127.0.0.1:1080").unwrap(),
            Some("socks5h://user:p%40ss@127.0.0.1:1080".to_string())
        );
        assert!(validate_proxy_url("ftp://127.0.0.1:21").is_err());
        assert!(validate_proxy_url("http://127.0.0.1:8080/path").is_err());

        assert_eq!(
            mask_proxy_url("http://alice:s3cr3t@127.0.0.1:8080"),
            "http://alice:****@127.0.0.1:8080"
        );
        assert_eq!(
            mask_proxy_url("socks5://127.0.0.1:1080"),
            "socks5://127.0.0.1:1080"
        );
        assert_eq!(
            resolve_effective_proxy(Some("direct"), Some("http://global:8080")),
            None
        );
        assert_eq!(
            resolve_effective_proxy(None, Some("http://global:8080")),
            Some("http://global:8080")
        );
    }

    #[tokio::test]
    async fn routes_http_request_through_local_http_proxy_with_auth() {
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_port = proxy_listener.local_addr().unwrap().port();

        let server = tokio::spawn(async move {
            let (mut socket, _) = proxy_listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).into_owned();
            assert!(req_text.starts_with("GET http://target.example/v1/models HTTP/1.1"));
            assert!(req_text.contains("proxy-authorization: Basic "));
            let body = r#"{"via":"http-proxy"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
        });

        let client =
            new_upstream_client(Duration::from_secs(5), Duration::from_secs(30), 4).unwrap();
        let req = Request::builder()
            .uri("http://target.example/v1/models")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let proxy_url = format!("http://alice:pass123@127.0.0.1:{proxy_port}");
        let resp = client
            .request_with_proxy(req, Some(&proxy_url))
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], br#"{"via":"http-proxy"}"#);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn routes_http_request_through_local_socks5_proxy_with_auth() {
        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        let target_task = tokio::spawn(async move {
            let (mut socket, _) = target_listener.accept().await.unwrap();
            let mut buf = vec![0u8; 1024];
            let _ = socket.read(&mut buf).await.unwrap();
            let body = r#"{"via":"socks5-proxy"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
        });

        let socks_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socks_port = socks_listener.local_addr().unwrap().port();
        let socks_task = tokio::spawn(async move {
            let (mut client_sock, _) = socks_listener.accept().await.unwrap();
            let mut greeting = [0u8; 4];
            client_sock.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [0x05, 0x02, 0x00, 0x02]);
            // Select username/password auth (0x02)
            client_sock.write_all(&[0x05, 0x02]).await.unwrap();

            let mut auth_head = [0u8; 2];
            client_sock.read_exact(&mut auth_head).await.unwrap();
            assert_eq!(auth_head[0], 0x01);
            let mut user = vec![0u8; auth_head[1] as usize];
            client_sock.read_exact(&mut user).await.unwrap();
            let mut plen = [0u8; 1];
            client_sock.read_exact(&mut plen).await.unwrap();
            let mut pass = vec![0u8; plen[0] as usize];
            client_sock.read_exact(&mut pass).await.unwrap();
            assert_eq!(&user, b"bob");
            assert_eq!(&pass, b"p@ss");
            client_sock.write_all(&[0x01, 0x00]).await.unwrap();

            // Read CONNECT request (IPv4 127.0.0.1:target_port)
            let mut req_head = [0u8; 4];
            client_sock.read_exact(&mut req_head).await.unwrap();
            assert_eq!(req_head, [0x05, 0x01, 0x00, 0x01]);
            let mut addr_port = [0u8; 6];
            client_sock.read_exact(&mut addr_port).await.unwrap();
            let dst_port = u16::from_be_bytes([addr_port[4], addr_port[5]]);
            assert_eq!(dst_port, target_port);

            let mut upstream = TcpStream::connect(("127.0.0.1", dst_port)).await.unwrap();
            client_sock
                .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            let _ = tokio::io::copy_bidirectional(&mut client_sock, &mut upstream).await;
        });

        let client =
            new_upstream_client(Duration::from_secs(5), Duration::from_secs(30), 4).unwrap();
        let req = Request::builder()
            .uri(format!("http://127.0.0.1:{target_port}/v1/models"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        let proxy_url = format!("socks5h://bob:p%40ss@127.0.0.1:{socks_port}");
        let resp = client
            .request_with_proxy(req, Some(&proxy_url))
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], br#"{"via":"socks5-proxy"}"#);

        target_task.await.unwrap();
        socks_task.await.unwrap();
    }

    #[tokio::test]
    async fn replays_stale_pooled_keep_alive_connection_once_on_post() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            // Connection 1: serve first POST with keep-alive, then drop as soon as bytes of 2nd POST arrive.
            let (mut sock1, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 1024];
            let _ = sock1.read(&mut buf).await.unwrap();
            let body1 = r#"{"turn":1}"#;
            let resp1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body1}",
                body1.len()
            );
            sock1.write_all(resp1.as_bytes()).await.unwrap();
            // Wait for 2nd POST to write onto the pooled socket, then abruptly close without responding.
            let _ = sock1.read(&mut buf).await;
            drop(sock1);

            // Connection 2: fresh connection opened by transparent replay.
            let (mut sock2, _) = listener.accept().await.unwrap();
            let n = sock2.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]);
            assert!(req_text.contains(r#"{"prompt":"hello"}"#));
            let body2 = r#"{"turn":2}"#;
            let resp2 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body2}",
                body2.len()
            );
            sock2.write_all(resp2.as_bytes()).await.unwrap();
        });

        let client =
            new_upstream_client(Duration::from_secs(5), Duration::from_secs(30), 4).unwrap();
        let url = format!("http://127.0.0.1:{port}/v1/responses");

        let req1 = Request::builder()
            .method("POST")
            .uri(&url)
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from_static(br#"{"prompt":"warmup"}"#)))
            .unwrap();
        let resp1 = client.request_with_proxy(req1, None).await.unwrap();
        assert_eq!(resp1.status(), 200);
        let _ = resp1.into_body().collect().await.unwrap();

        // Give hyper a brief moment to return conn1 to the idle pool.
        tokio::time::sleep(Duration::from_millis(20)).await;

        let req2 = Request::builder()
            .method("POST")
            .uri(&url)
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from_static(br#"{"prompt":"hello"}"#)))
            .unwrap();
        let resp2 = client.request_with_proxy(req2, None).await.unwrap();
        assert_eq!(resp2.status(), 200);
        let bytes2 = resp2.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes2[..], br#"{"turn":2}"#);

        server.await.unwrap();
    }
}
