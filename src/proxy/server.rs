//! Pure-Rust HTTP/1.1 reverse proxy on `127.0.0.1:<port>` with `Host:` dispatch,
//! WebSocket bidirectional tunnel passthrough, and clean 404/502 error responses.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::http::{
    build_upstream_head, header_value, is_chunked, is_upgrade_request, parse_content_length,
    read_request_head, send_bad_gateway, send_http_response, send_not_found, wants_json,
};
use super::router::{collect_route_table, RouteTable};

const ROUTE_CACHE_TTL: Duration = Duration::from_secs(2);
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(30);
const TUNNEL_IO_TIMEOUT: Duration = Duration::from_secs(300);

/// Dynamic route table provider invoked by [`ProxyServer`] for each incoming request.
pub type RouteResolver = Arc<dyn Fn() -> RouteTable + Send + Sync>;

/// Running local HTTP reverse proxy handle with clean shutdown.
pub struct ProxyServer {
    bind_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ProxyServer {
    /// Starts the reverse proxy using a 2-second cached [`collect_route_table`] resolver.
    pub fn start(engine_root: PathBuf, port: u16, suffix: String) -> Result<Self, String> {
        let cache: Arc<Mutex<Option<(Instant, RouteTable)>>> = Arc::new(Mutex::new(None));
        let resolver: RouteResolver = Arc::new(move || {
            let now = Instant::now();
            if let Ok(guard) = cache.lock() {
                if let Some((fetched, table)) = guard.as_ref() {
                    if now.duration_since(*fetched) < ROUTE_CACHE_TTL {
                        return table.clone();
                    }
                }
            }
            let fresh = collect_route_table(&engine_root, &suffix);
            if let Ok(mut guard) = cache.lock() {
                *guard = Some((now, fresh.clone()));
            }
            fresh
        });
        Self::start_with_resolver(port, resolver)
    }

    /// Starts the reverse proxy on `127.0.0.1:<port>` with a custom route resolver.
    pub fn start_with_resolver(port: u16, resolver: RouteResolver) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .map_err(|e| format!("Failed binding proxy on 127.0.0.1:{port}: {e}"))?;
        let bind_addr = listener
            .local_addr()
            .map_err(|e| format!("Failed reading proxy local addr: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Failed setting proxy listener nonblocking: {e}"))?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_flag = Arc::clone(&shutdown);
        let handle = thread::Builder::new()
            .name("tinbox-proxy".to_owned())
            .spawn(move || accept_loop(listener, shutdown_flag, resolver))
            .map_err(|e| format!("Failed spawning proxy accept thread: {e}"))?;

        Ok(Self {
            bind_addr,
            shutdown,
            handle: Some(handle),
        })
    }

    /// Returns the actual bound loopback address (useful when started on port `0`).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.bind_addr
    }

    /// Signals shutdown and joins the accept thread cleanly.
    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            if let Err(_err) = handle.join() {
                eprintln!("Warning: proxy accept thread panicked during shutdown");
            }
        }
    }
}

impl Drop for ProxyServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(listener: TcpListener, shutdown: Arc<AtomicBool>, resolver: RouteResolver) {
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let res = Arc::clone(&resolver);
                if let Err(err) = thread::Builder::new()
                    .name("tinbox-proxy-conn".to_owned())
                    .spawn(move || handle_connection(stream, peer, res.as_ref()))
                {
                    eprintln!("Warning: failed spawning proxy connection thread: {err}");
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn copy_exact_bytes(
    src: &mut TcpStream,
    dst: &mut TcpStream,
    mut remaining: usize,
) -> io::Result<()> {
    let mut buf = [0u8; 8192];
    while remaining > 0 {
        let to_read = remaining.min(buf.len());
        let n = src.read(&mut buf[..to_read])?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])?;
        remaining -= n;
    }
    dst.flush()
}

fn forward_tunnel(client: TcpStream, upstream: TcpStream) {
    let Ok(mut c_read) = client.try_clone() else {
        return;
    };
    let Ok(mut u_write) = upstream.try_clone() else {
        return;
    };
    let mut u_read = upstream;
    let mut c_write = client;
    thread::scope(|s| {
        s.spawn(move || {
            let copied = io::copy(&mut c_read, &mut u_write);
            if copied.is_ok() {
                drop(u_write.shutdown(Shutdown::Write));
            }
        });
        let copied = io::copy(&mut u_read, &mut c_write);
        if copied.is_ok() {
            drop(c_write.shutdown(Shutdown::Write));
        }
    });
}

fn set_stream_timeouts(stream: &TcpStream, timeout: Duration) {
    drop(stream.set_read_timeout(Some(timeout)));
    drop(stream.set_write_timeout(Some(timeout)));
    drop(stream.set_nodelay(true));
}

fn handle_connection(mut client: TcpStream, peer: SocketAddr, resolver: &dyn Fn() -> RouteTable) {
    set_stream_timeouts(&client, HTTP_IO_TIMEOUT);
    let head = match read_request_head(&mut client) {
        Ok(Some(h)) => h,
        Ok(None) => return,
        Err((code, reason)) => {
            return send_http_response(
                &mut client,
                code,
                reason,
                "text/plain; charset=utf-8",
                reason,
            );
        }
    };
    let json_mode = wants_json(&head.headers);
    let Some(host) = header_value(&head.headers, "host") else {
        return send_http_response(
            &mut client,
            400,
            "Bad Request",
            "text/plain; charset=utf-8",
            "Missing Host header",
        );
    };
    let table = resolver();
    let Some(route) = table.lookup(host) else {
        return send_not_found(&mut client, host, &table, json_mode);
    };
    let upstream_addr = SocketAddr::from(([127, 0, 0, 1], route.upstream_port));
    let mut upstream = match TcpStream::connect_timeout(&upstream_addr, UPSTREAM_CONNECT_TIMEOUT) {
        Ok(s) => s,
        Err(err) => {
            return send_bad_gateway(
                &mut client,
                host,
                upstream_addr,
                &err.to_string(),
                json_mode,
            );
        }
    };
    let upgrade = is_upgrade_request(&head.headers);
    let io_timeout = if upgrade {
        TUNNEL_IO_TIMEOUT
    } else {
        HTTP_IO_TIMEOUT
    };
    set_stream_timeouts(&client, io_timeout);
    set_stream_timeouts(&upstream, io_timeout);

    let out_head = build_upstream_head(&head, host, &peer.ip().to_string(), upgrade);
    if upstream.write_all(&out_head).is_err()
        || (!head.body_prefix.is_empty() && upstream.write_all(&head.body_prefix).is_err())
    {
        return send_bad_gateway(
            &mut client,
            host,
            upstream_addr,
            "failed forwarding request to upstream",
            json_mode,
        );
    }
    drop(upstream.flush());

    if upgrade {
        return forward_tunnel(client, upstream);
    }

    let remaining_body = parse_content_length(&head.headers).saturating_sub(head.body_prefix.len());
    if remaining_body == 0 && !is_chunked(&head.headers) {
        drop(io::copy(&mut upstream, &mut client));
        drop(client.flush());
        return;
    }

    let (Ok(mut c_read), Ok(mut u_write)) = (client.try_clone(), upstream.try_clone()) else {
        return;
    };
    thread::scope(|s| {
        s.spawn(move || {
            if remaining_body > 0 {
                drop(copy_exact_bytes(&mut c_read, &mut u_write, remaining_body));
            } else {
                drop(io::copy(&mut c_read, &mut u_write));
            }
            drop(u_write.shutdown(Shutdown::Write));
        });
        drop(io::copy(&mut upstream, &mut client));
        drop(client.flush());
    });
}

#[cfg(test)]
mod tests {
    use super::super::http::find_header_end;
    use super::super::router::RouteEntry;
    use super::*;

    fn static_resolver(routes: Vec<RouteEntry>) -> RouteResolver {
        let table = RouteTable {
            suffix: "tinbox.local".to_owned(),
            routes,
        };
        Arc::new(move || table.clone())
    }

    fn spawn_http_echo_backend() -> (u16, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            let header_end = loop {
                let n = conn.read(&mut tmp).unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = find_header_end(&buf) {
                    break pos;
                }
            };
            let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
            let content_len = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            let mut body = buf[header_end + 4..].to_vec();
            while body.len() < content_len {
                let n = conn.read(&mut tmp).unwrap();
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&tmp[..n]);
            }
            let reply_body = format!(
                "BACKEND_OK|{}|{}",
                head.lines().next().unwrap_or(""),
                String::from_utf8_lossy(&body)
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply_body}",
                reply_body.len()
            );
            conn.write_all(resp.as_bytes()).unwrap();
            conn.flush().unwrap();
        });
        (port, handle)
    }

    fn spawn_ws_echo_backend() -> (u16, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            let header_end = loop {
                let n = conn.read(&mut tmp).unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = find_header_end(&buf) {
                    break pos;
                }
            };
            let head = String::from_utf8_lossy(&buf[..header_end]);
            assert!(head.to_ascii_lowercase().contains("upgrade: websocket"));
            conn.write_all(
                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n",
            )
            .unwrap();
            conn.flush().unwrap();
            let mut echo = [0u8; 64];
            let n = conn.read(&mut echo).unwrap();
            conn.write_all(b"ECHO:").unwrap();
            conn.write_all(&echo[..n]).unwrap();
            conn.flush().unwrap();
        });
        (port, handle)
    }

    fn send_raw(addr: SocketAddr, req: &str) -> String {
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        s.flush().unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    }

    #[test]
    fn dispatches_by_normalized_host_and_forwards_body() {
        let (backend_port, backend_thread) = spawn_http_echo_backend();
        let proxy = ProxyServer::start_with_resolver(
            0,
            static_resolver(vec![RouteEntry {
                host: "web.tinbox.local".to_owned(),
                upstream_host: "127.0.0.1".to_owned(),
                upstream_port: backend_port,
                guest_port: 80,
                source: "container".to_owned(),
                container_id: "c1".to_owned(),
                container_name: "web".to_owned(),
                project: None,
                service: None,
            }]),
        )
        .unwrap();

        let resp = send_raw(
            proxy.local_addr(),
            "POST /hello HTTP/1.1\r\nHost: WEB.TINBOX.LOCAL.:8080\r\nContent-Length: 5\r\n\r\nworld",
        );
        assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"), "resp={resp}");
        assert!(
            resp.contains("BACKEND_OK|POST /hello HTTP/1.1|world"),
            "resp={resp}"
        );
        backend_thread.join().unwrap();
    }

    #[test]
    fn returns_404_with_active_routes_for_unknown_host() {
        let proxy = ProxyServer::start_with_resolver(
            0,
            static_resolver(vec![RouteEntry {
                host: "api.tinbox.local".to_owned(),
                upstream_host: "127.0.0.1".to_owned(),
                upstream_port: 19999,
                guest_port: 80,
                source: "container".to_owned(),
                container_id: "c1".to_owned(),
                container_name: "api".to_owned(),
                project: None,
                service: None,
            }]),
        )
        .unwrap();

        let html = send_raw(
            proxy.local_addr(),
            "GET / HTTP/1.1\r\nHost: missing.tinbox.local\r\n\r\n",
        );
        assert!(html.starts_with("HTTP/1.1 404 Not Found\r\n"));
        assert!(html.contains("api.tinbox.local"));

        let json_resp = send_raw(
            proxy.local_addr(),
            "GET / HTTP/1.1\r\nHost: missing.tinbox.local\r\nAccept: application/json\r\n\r\n",
        );
        assert!(json_resp.starts_with("HTTP/1.1 404 Not Found\r\n"));
        assert!(json_resp.contains("application/json"));
        assert!(json_resp.contains("\"api.tinbox.local\""));
    }

    #[test]
    fn tunnels_websocket_upgrade_bidirectionally() {
        let (ws_port, ws_thread) = spawn_ws_echo_backend();
        let proxy = ProxyServer::start_with_resolver(
            0,
            static_resolver(vec![RouteEntry {
                host: "ws.tinbox.local".to_owned(),
                upstream_host: "127.0.0.1".to_owned(),
                upstream_port: ws_port,
                guest_port: 8080,
                source: "container".to_owned(),
                container_id: "w1".to_owned(),
                container_name: "ws".to_owned(),
                project: None,
                service: None,
            }]),
        )
        .unwrap();

        let mut s = TcpStream::connect(proxy.local_addr()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(
            b"GET /sock HTTP/1.1\r\nHost: ws.tinbox.local\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n",
        )
        .unwrap();
        s.flush().unwrap();

        let mut buf = [0u8; 256];
        let mut got = Vec::new();
        while !got.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = s.read(&mut buf).unwrap();
            assert!(n > 0);
            got.extend_from_slice(&buf[..n]);
        }
        assert!(String::from_utf8_lossy(&got).starts_with("HTTP/1.1 101 Switching Protocols"));

        s.write_all(b"ping123").unwrap();
        s.flush().unwrap();
        let mut reply = [0u8; 12];
        s.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"ECHO:ping123");
        ws_thread.join().unwrap();
    }

    #[test]
    fn returns_502_when_upstream_refuses_connection() {
        let unused = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = unused.local_addr().unwrap().port();
        drop(unused);

        let proxy = ProxyServer::start_with_resolver(
            0,
            static_resolver(vec![RouteEntry {
                host: "down.tinbox.local".to_owned(),
                upstream_host: "127.0.0.1".to_owned(),
                upstream_port: dead_port,
                guest_port: 80,
                source: "container".to_owned(),
                container_id: "d1".to_owned(),
                container_name: "down".to_owned(),
                project: None,
                service: None,
            }]),
        )
        .unwrap();

        let resp = send_raw(
            proxy.local_addr(),
            "GET / HTTP/1.1\r\nHost: down.tinbox.local\r\nAccept: application/json\r\n\r\n",
        );
        assert!(
            resp.starts_with("HTTP/1.1 502 Bad Gateway\r\n"),
            "resp={resp}"
        );
        assert!(resp.contains("bad gateway"));
    }
}
