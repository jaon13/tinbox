//! HTTP/1.1 request-head parsing, response formatting, and header rewriting helpers for the proxy.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};

use serde_json::json;

use super::router::{normalize_host, RouteTable};

const MAX_HEADER_BYTES: usize = 64 * 1024;

pub(super) struct ParsedHead {
    pub(super) request_line: String,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body_prefix: Vec<u8>,
}

pub(super) fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

pub(super) fn read_request_head(
    stream: &mut TcpStream,
) -> Result<Option<ParsedHead>, (u16, &'static str)> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        match stream.read(&mut chunk) {
            Ok(0) => {
                if buf.is_empty() {
                    return Ok(None);
                }
                return Err((400, "Bad Request"));
            }
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = find_header_end(&buf) {
                    break pos;
                }
                if buf.len() > MAX_HEADER_BYTES {
                    return Err((431, "Request Header Fields Too Large"));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err((400, "Bad Request")),
        }
    };

    let head_str = std::str::from_utf8(&buf[..header_end]).map_err(|_| (400, "Bad Request"))?;
    let mut lines = head_str.split("\r\n");
    let Some(req_line) = lines.next().filter(|l| !l.trim().is_empty()) else {
        return Err((400, "Bad Request"));
    };
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            headers.push((name.trim().to_owned(), val.trim().to_owned()));
        }
    }
    let body_prefix = buf[header_end + 4..].to_vec();
    Ok(Some(ParsedHead {
        request_line: req_line.to_owned(),
        headers,
        body_prefix,
    }))
}

pub(super) fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

pub(super) fn wants_json(headers: &[(String, String)]) -> bool {
    header_value(headers, "accept")
        .is_some_and(|a| a.to_ascii_lowercase().contains("application/json"))
}

pub(super) fn is_upgrade_request(headers: &[(String, String)]) -> bool {
    let has_conn_upgrade = header_value(headers, "connection").is_some_and(|v| {
        v.split(',')
            .any(|tok| tok.trim().eq_ignore_ascii_case("upgrade"))
    });
    let has_upgrade = header_value(headers, "upgrade").is_some_and(|v| !v.trim().is_empty());
    has_conn_upgrade && has_upgrade
}

pub(super) fn parse_content_length(headers: &[(String, String)]) -> usize {
    header_value(headers, "content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0)
}

pub(super) fn is_chunked(headers: &[(String, String)]) -> bool {
    header_value(headers, "transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
}

fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub(super) fn send_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &str,
) {
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    if let Err(err) = stream
        .write_all(resp.as_bytes())
        .and_then(|()| stream.flush())
    {
        eprintln!("Warning: proxy failed writing HTTP {status}: {err}");
    }
}

fn send_error(stream: &mut TcpStream, status: u16, reason: &str, json_mode: bool, body: String) {
    let ctype = if json_mode {
        "application/json"
    } else {
        "text/html; charset=utf-8"
    };
    send_http_response(stream, status, reason, ctype, &body);
}

pub(super) fn send_not_found(
    stream: &mut TcpStream,
    host: &str,
    table: &RouteTable,
    json_mode: bool,
) {
    let norm = normalize_host(host);
    if json_mode {
        let body = json!({ "error": "route not found", "host": norm, "routes": table.routes });
        return send_error(stream, 404, "Not Found", true, body.to_string());
    }
    let rows = if table.routes.is_empty() {
        "<li><em>No active routes</em></li>".to_owned()
    } else {
        table
            .routes
            .iter()
            .map(|r| {
                format!(
                    "<li><code>{}</code> &rarr; 127.0.0.1:{} ({})</li>",
                    html_escape(&r.host),
                    r.upstream_port,
                    html_escape(&r.source)
                )
            })
            .collect::<String>()
    };
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>404 Route Not Found</title></head>\
         <body><h1>404 Route Not Found</h1><p>Host <code>{}</code> has no active Tinbox route.</p>\
         <h2>Active Routes</h2><ul>{rows}</ul></body></html>",
        html_escape(&norm)
    );
    send_error(stream, 404, "Not Found", false, body);
}

pub(super) fn send_bad_gateway(
    stream: &mut TcpStream,
    host: &str,
    upstream: SocketAddr,
    err: &str,
    json_mode: bool,
) {
    let norm = normalize_host(host);
    if json_mode {
        let body = json!({ "error": "bad gateway", "host": norm, "upstream": upstream.to_string(), "detail": err });
        return send_error(stream, 502, "Bad Gateway", true, body.to_string());
    }
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>502 Bad Gateway</title></head>\
         <body><h1>502 Bad Gateway</h1><p>Failed connecting to <code>{upstream}</code> for host <code>{}</code>: {}</p></body></html>",
        html_escape(&norm),
        html_escape(err)
    );
    send_error(stream, 502, "Bad Gateway", false, body);
}

pub(super) fn build_upstream_head(
    head: &ParsedHead,
    host: &str,
    peer_ip: &str,
    upgrade: bool,
) -> Vec<u8> {
    let mut out = String::with_capacity(512);
    out.push_str(&head.request_line);
    out.push_str("\r\n");
    let mut has_xfh = false;
    let mut has_xfp = false;
    let mut has_xff = false;
    for (name, val) in &head.headers {
        if !upgrade && name.eq_ignore_ascii_case("connection") {
            continue;
        }
        if name.eq_ignore_ascii_case("x-forwarded-host") {
            has_xfh = true;
        } else if name.eq_ignore_ascii_case("x-forwarded-proto") {
            has_xfp = true;
        } else if name.eq_ignore_ascii_case("x-forwarded-for") {
            has_xff = true;
        }
        out.push_str(name);
        out.push_str(": ");
        out.push_str(val);
        out.push_str("\r\n");
    }
    if !has_xfh {
        out.push_str(&format!("X-Forwarded-Host: {host}\r\n"));
    }
    if !has_xfp {
        out.push_str("X-Forwarded-Proto: http\r\n");
    }
    if !has_xff {
        out.push_str(&format!("X-Forwarded-For: {peer_ip}\r\n"));
    }
    if !upgrade {
        out.push_str("Connection: close\r\n");
    }
    out.push_str("\r\n");
    out.into_bytes()
}
