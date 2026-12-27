//! Just enough HTTP/1.1 for the page: its files, what it asks and says (`/api/…`) and the switch to
//! WebSocket.

use crate::relay::Relay;
use crate::FILES;
use anyhow::{bail, Result};
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::spawn_local;
use tokio::time::timeout;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;

/// A request's head may not be larger.
const HEAD: usize = 16 * 1024;
const IDLE: Duration = Duration::from_secs(30);
/// Connections at a time, all pages together.
const CONNECTIONS: usize = 256;

pub async fn serve(relay: Rc<Relay>, listener: std::net::TcpListener, tls: Arc<ServerConfig>) -> anyhow::Error {
    let listener = match TcpListener::from_std(listener) {
        Ok(l) => l,
        Err(e) => return e.into(),
    };
    let acceptor = TlsAcceptor::from(tls);
    let room = Rc::new(tokio::sync::Semaphore::new(CONNECTIONS));
    loop {
        let Ok(place) = room.clone().acquire_owned_local().await else { unreachable!() };
        let (tcp, peer) = match listener.accept().await {
            Ok(c) => c,
            // Out of file descriptors, or the other side gave up already.
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let (relay, acceptor) = (relay.clone(), acceptor.clone());
        spawn_local(async move {
            let _ = connection(relay, acceptor, tcp, peer).await;
            drop(place);
        });
    }
}

/// `Semaphore::acquire_owned` for an `Rc`.
trait AcquireLocal {
    async fn acquire_owned_local(self) -> Result<Place>;
}

struct Place(Rc<tokio::sync::Semaphore>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.add_permits(1);
    }
}

impl AcquireLocal for Rc<tokio::sync::Semaphore> {
    async fn acquire_owned_local(self) -> Result<Place> {
        self.acquire().await?.forget();
        Ok(Place(self))
    }
}

async fn connection(relay: Rc<Relay>, acceptor: TlsAcceptor, mut tcp: TcpStream, peer: SocketAddr) -> Result<()> {
    let _ = tcp.set_nodelay(true);
    let peer = SocketAddr::new(peer.ip().to_canonical(), peer.port());
    let mut first = [0];
    timeout(IDLE, tcp.peek(&mut first)).await??;
    // Not TLS: someone typed the address without https://.
    if first[0] != 0x16 {
        let (req, _) = timeout(IDLE, Request::read(&mut tcp, Vec::new())).await??;
        let to = format!("https://{}{}", req.header("host").unwrap_or_default(), req.path);
        let head = format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        tcp.write_all(head.as_bytes()).await?;
        return Ok(tcp.shutdown().await?);
    }
    let mut io = timeout(IDLE, acceptor.accept(tcp)).await??;
    let mut left = Vec::new();
    loop {
        let (req, more) = timeout(IDLE, Request::read(&mut io, left)).await??;
        left = more;
        if let Some(kind) = req.path.strip_prefix("/ws/") {
            let Some(accept) = req.websocket() else {
                return Ok(answer(&mut io, "400 Bad Request", &[], b"").await?);
            };
            // Anything on the internet may open a WebSocket to this address from the user's
            // browser: only our own page is served.
            if !req.same_origin() {
                return Ok(answer(&mut io, "403 Forbidden", &[], b"").await?);
            }
            let head = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            io.write_all(head.as_bytes()).await?;
            io.flush().await?;
            return relay.websocket(kind, &req.query, io, left, peer).await;
        }
        respond(&relay, &mut io, &req, peer).await?;
    }
}

async fn respond(relay: &Rc<Relay>, io: &mut (impl AsyncWrite + Unpin), req: &Request, peer: SocketAddr) -> Result<()> {
    if req.method != "GET" {
        return answer(io, "405 Method Not Allowed", &[], b"").await;
    }
    let json = |v: serde_json::Value| v.to_string().into_bytes();
    const JSON: (&str, &str) = ("Content-Type", "application/json");
    const FRESH: (&str, &str) = ("Cache-Control", "no-store");
    match req.path.as_str() {
        "/api/info" => answer(io, "200 OK", &[JSON, FRESH], &json(relay.info(on_site(peer.ip())))).await,
        "/api/reach" => answer(io, "200 OK", &[JSON, FRESH], &json(relay.reach(&req.query, peer).await)).await,
        "/api/leave" => {
            relay.leave(&req.query);
            answer(io, "204 No Content", &[FRESH], b"").await
        }
        "/api/devices" => {
            // Names and addresses of the network's computers are for those in it.
            let found = if on_site(peer.ip()) { relay.devices(&req.query).await } else { json!([]) };
            answer(io, "200 OK", &[JSON, FRESH], &json(found)).await
        }
        path => {
            let name = if path == "/" { "index.html" } else { &path[1..] };
            // While working on the page: from there, as it is now.
            if let Some(dir) = std::env::var_os("UULAN_WEB_PAGE").filter(|_| !name.contains(['/', '\\', ':']) && !name.starts_with('.')) {
                if let Ok(b) = std::fs::read(std::path::Path::new(&dir).join(name)) {
                    return answer(io, "200 OK", &[FRESH, ("Content-Type", content_type(name))], &b).await;
                }
            }
            let Some(f) = FILES.iter().find(|f| f.name == name) else {
                return answer(io, "404 Not Found", &[], b"").await;
            };
            let tag = format!("\"{}\"", f.tag);
            let mut head = vec![("ETag", tag.as_str()), ("Cache-Control", "no-cache"), ("Content-Type", content_type(name))];
            if req.header("if-none-match") == Some(&tag) {
                return answer(io, "304 Not Modified", &head, b"").await;
            }
            head.push(("Content-Encoding", "gzip"));
            answer(io, "200 OK", &head, f.gz).await
        }
    }
}

/// In the same local network, or one's own tunnel to it.
pub fn on_site(ip: IpAddr) -> bool {
    match ip {
        // 100.64.0.0/10: Tailscale and the like.
        IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local() || (a.octets()[0] == 100 && a.octets()[1] & 0xC0 == 64),
        IpAddr::V6(a) => a.is_loopback() || a.is_unique_local() || a.is_unicast_link_local(),
    }
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("webmanifest") => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

async fn answer(io: &mut (impl AsyncWrite + Unpin), status: &str, head: &[(&str, &str)], body: &[u8]) -> Result<()> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; \
         img-src 'self' blob: data:; connect-src 'self' https: wss:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n",
        body.len()
    );
    for (k, v) in head {
        out += &format!("{k}: {v}\r\n");
    }
    out += "\r\n";
    io.write_all(out.as_bytes()).await?;
    io.write_all(body).await?;
    Ok(io.flush().await?)
}

#[derive(Debug, Default)]
struct Request {
    method: String,
    path: String,
    query: String,
    /// Names in lower case.
    headers: Vec<(String, String)>,
}

impl Request {
    /// The next request's head, and what came after it. `had`: read already.
    async fn read(io: &mut (impl AsyncRead + Unpin), mut had: Vec<u8>) -> Result<(Request, Vec<u8>)> {
        loop {
            if let Some(end) = had.windows(4).position(|w| w == b"\r\n\r\n") {
                let rest = had.split_off(end + 4);
                return Ok((Request::parse(std::str::from_utf8(&had[..end])?)?, rest));
            }
            let mut buf = [0; 4096];
            let n = io.read(&mut buf).await?;
            if n == 0 || had.len() + n > HEAD {
                bail!("no request");
            }
            had.extend_from_slice(&buf[..n]);
        }
    }

    fn parse(head: &str) -> Result<Request> {
        let mut lines = head.split("\r\n");
        let mut first = lines.next().unwrap_or_default().split(' ');
        let (Some(method), Some(target), Some("HTTP/1.1" | "HTTP/1.0")) = (first.next(), first.next(), first.next()) else {
            bail!("not HTTP");
        };
        if !target.starts_with('/') {
            bail!("a proxy's request");
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let headers = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string())).collect();
        Ok(Request { method: method.into(), path: path.into(), query: query.into(), headers })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// The answer to the key of a WebSocket's request.
    fn websocket(&self) -> Option<String> {
        let ws = self.header("upgrade")?.eq_ignore_ascii_case("websocket") && self.header("sec-websocket-version")? == "13";
        ws.then(|| Some(derive_accept_key(self.header("sec-websocket-key")?.as_bytes())))?
    }

    fn same_origin(&self) -> bool {
        same_origin(self.header("origin"), self.header("host").unwrap_or_default())
    }
}

/// Whether the page that asks came from here: `Origin` names the address it asked.
pub fn same_origin(origin: Option<&str>, host: &str) -> bool {
    !host.is_empty() && origin.and_then(|o| o.strip_prefix("https://")).is_some_and(|o| o.eq_ignore_ascii_case(host))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests() {
        let r = Request::parse("GET /ws/control?host=10.0.0.2 HTTP/1.1\r\nHost: 10.0.0.1:47803\r\nOrigin: https://10.0.0.1:47803\r\nUpgrade: WebSocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==").unwrap();
        assert_eq!((r.path.as_str(), r.query.as_str()), ("/ws/control", "host=10.0.0.2"));
        assert_eq!(r.websocket().unwrap(), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert!(r.same_origin());
        assert!(Request::parse("GET / HTTP/2").is_err() && Request::parse("GET http://a/ HTTP/1.1").is_err() && Request::parse("").is_err());
    }

    #[test]
    fn only_our_own_page() {
        assert!(!same_origin(None, "10.0.0.1:47803"));
        assert!(!same_origin(Some("https://evil.example"), "10.0.0.1:47803"));
        assert!(!same_origin(Some("http://10.0.0.1:47803"), "10.0.0.1:47803"));
        assert!(!same_origin(Some("https://"), ""));
        assert!(same_origin(Some("https://mac.local:47803"), "Mac.local:47803"));
    }

    #[test]
    fn who_is_on_site() {
        for (ip, yes) in [("10.0.0.7", true), ("100.101.1.2", true), ("203.0.113.9", false), ("100.1.1.1", false), ("fe80::1", true), ("2001:db8::1", false)] {
            assert_eq!(on_site(ip.parse().unwrap()), yes, "{ip}");
        }
    }
}
