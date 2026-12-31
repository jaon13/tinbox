//! HTTP/1.1 codec and threaded Named Pipe server for the Docker-compatible Engine API.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::Serialize;

use crate::win_pipe::{
    connect_client, current_user_sddl, pipe_exists, NamedPipeServer, PipeStream,
};

const MAX_HEADER: usize = 64 * 1024;
const MAX_BODY: usize = 16 * 1024 * 1024;

/// Parsed HTTP/1.1 request received over a Windows Named Pipe.
#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub raw_path: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// HTTP/1.1 response serialized back over a Windows Named Pipe.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub reason: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Builds a JSON response with `Content-Type: application/json`.
    #[must_use]
    pub fn json<T: Serialize>(status: u16, reason: &'static str, payload: &T) -> Self {
        match serde_json::to_vec(payload) {
            Ok(b) => Self::text(status, reason, "application/json", b),
            Err(e) => Self::docker_error(500, "Internal Server Error", format!("JSON: {e}")),
        }
    }

    /// Builds a response with an explicit `Content-Type` and body bytes.
    #[must_use]
    pub fn text(status: u16, reason: &'static str, ctype: &str, body: impl Into<Vec<u8>>) -> Self {
        let headers = vec![("Content-Type".into(), ctype.into())];
        Self {
            status,
            reason,
            headers,
            body: body.into(),
        }
    }

    /// Builds a `204 No Content` response.
    #[must_use]
    pub fn no_content() -> Self {
        let (headers, body) = (Vec::new(), Vec::new());
        Self {
            status: 204,
            reason: "No Content",
            headers,
            body,
        }
    }

    /// Builds a `304 Not Modified` response.
    #[must_use]
    pub fn not_modified() -> Self {
        let (headers, body) = (Vec::new(), Vec::new());
        Self {
            status: 304,
            reason: "Not Modified",
            headers,
            body,
        }
    }

    /// Builds a Docker Engine API JSON error response `{"message":"..."}`.
    #[must_use]
    pub fn docker_error(status: u16, reason: &'static str, msg: impl Into<String>) -> Self {
        let b = serde_json::to_vec(&serde_json::json!({ "message": msg.into() }))
            .unwrap_or_else(|_| br#"{"message":"internal error"}"#.to_vec());
        Self::text(status, reason, "application/json", b)
    }
}

/// Strips a leading `/v<major>.<minor>` Docker API version prefix if present.
#[must_use]
pub fn strip_api_version_prefix(path: &str) -> &str {
    let Some(rest) = path.strip_prefix("/v") else {
        return path;
    };
    let (ver, tail) = rest
        .find('/')
        .map_or((rest, "/"), |p| (&rest[..p], &rest[p..]));
    let num = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    match ver.split_once('.') {
        Some((a, b)) if num(a) && num(b) => tail,
        _ => path,
    }
}

fn pct_decode(s: &str, plus: bool) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if plus && b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn read_line<R: BufRead>(r: &mut R, limit: usize) -> Result<Option<String>, String> {
    let mut buf = Vec::new();
    let mut limited = r.by_ref().take((limit + 1) as u64);
    let n = limited
        .read_until(b'\n', &mut buf)
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Ok(None);
    }
    if n > limit {
        return Err("HTTP line too long".into());
    }
    let s = String::from_utf8_lossy(&buf);
    Ok(Some(s.trim_end_matches(['\r', '\n']).into()))
}

fn read_chunked<R: BufRead>(r: &mut R) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    loop {
        let line = read_line(r, 1024)?.ok_or("EOF in chunk size")?;
        let hex = line.split(';').next().unwrap_or("").trim();
        let len = usize::from_str_radix(hex, 16).map_err(|_| format!("Bad chunk '{hex}'"))?;
        if len == 0 {
            while read_line(r, 4096)?.is_some_and(|t| !t.is_empty()) {}
            return Ok(body);
        }
        if body.len().saturating_add(len) > MAX_BODY {
            return Err("Body > 16 MiB".into());
        }
        let start = body.len();
        body.resize(start + len, 0);
        r.read_exact(&mut body[start..])
            .map_err(|e| e.to_string())?;
        r.read_exact(&mut [0u8; 2]).map_err(|e| e.to_string())?;
    }
}

/// Parses a single HTTP/1.1 request from `reader`. Returns `Ok(None)` on EOF before request line.
pub fn parse_http_request<R: Read>(reader: &mut R) -> Result<Option<HttpRequest>, String> {
    let mut br = BufReader::new(reader);
    let Some(req_line) = read_line(&mut br, MAX_HEADER)? else {
        return Ok(None);
    };
    if req_line.is_empty() {
        return Ok(None);
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().ok_or("Missing method")?.to_ascii_uppercase();
    let raw_path = parts.next().ok_or("Missing path")?.to_owned();
    let _ver = parts.next().ok_or("Missing HTTP version")?;

    let (p_only, qs) = raw_path.split_once('?').unwrap_or((raw_path.as_str(), ""));
    let path = pct_decode(p_only, false);
    let mut query = HashMap::new();
    for pair in qs.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        query.insert(pct_decode(k, true), pct_decode(v, true));
    }
    let (mut headers, mut total) = (HashMap::new(), req_line.len());
    while let Some(line) = read_line(&mut br, MAX_HEADER)? {
        if line.is_empty() {
            break;
        }
        total = total.saturating_add(line.len());
        if total > MAX_HEADER {
            return Err("Headers > 64 KiB".into());
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let te = headers.get("transfer-encoding");
    let body = if te.is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        read_chunked(&mut br)?
    } else if let Some(cl) = headers.get("content-length") {
        let len = cl.parse::<usize>().map_err(|_| format!("Bad CL '{cl}'"))?;
        if len > MAX_BODY {
            return Err("Body > 16 MiB".into());
        }
        let mut buf = vec![0u8; len];
        br.read_exact(&mut buf).map_err(|e| e.to_string())?;
        buf
    } else {
        Vec::new()
    };
    let res = HttpRequest {
        method,
        raw_path,
        path,
        query,
        headers,
        body,
    };
    Ok(Some(res))
}

fn write_resp<W: Write>(w: &mut W, r: &HttpResponse, head: bool) -> Result<(), String> {
    let mut hdr = format!(
        "HTTP/1.1 {} {}\r\nApi-Version: 1.45\r\nOSType: linux\r\nServer: Tinbox/{}\r\n",
        r.status,
        r.reason,
        env!("CARGO_PKG_VERSION")
    );
    for (k, v) in &r.headers {
        let l = k.to_ascii_lowercase();
        let skip = matches!(
            l.as_str(),
            "api-version" | "ostype" | "server" | "content-length" | "connection"
        );
        if !skip {
            hdr.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    if !matches!(r.status, 204 | 304) {
        hdr.push_str(&format!("Content-Length: {}\r\n", r.body.len()));
    }
    hdr.push_str("Connection: close\r\n\r\n");
    w.write_all(hdr.as_bytes()).map_err(|e| e.to_string())?;
    if !head && !matches!(r.status, 204 | 304) && !r.body.is_empty() {
        w.write_all(&r.body).map_err(|e| e.to_string())?;
    }
    w.flush().map_err(|e| e.to_string())
}

/// Serializes an [`HttpResponse`] over `writer` with standard Docker Engine API headers.
pub fn write_http_response<W: Write>(writer: &mut W, resp: &HttpResponse) -> Result<(), String> {
    write_resp(writer, resp, false)
}

type Handler = Arc<dyn Fn(&HttpRequest) -> HttpResponse + Send + Sync>;

fn serve_conn(mut stream: PipeStream, handler: Handler) {
    let (resp, head) = match parse_http_request(&mut stream) {
        Ok(Some(req)) => (handler(&req), req.method.eq_ignore_ascii_case("HEAD")),
        Ok(None) => return,
        Err(err) => (HttpResponse::docker_error(400, "Bad Request", err), false),
    };
    if let Err(err) = write_resp(&mut stream, &resp, head) {
        eprintln!("DockerApiServer write error: {err}");
    }
}

fn accept_loop(
    mut cur: Option<NamedPipeServer>,
    pipe: String,
    sddl: String,
    stop: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    handler: Handler,
) {
    while !stop.load(Ordering::SeqCst) {
        let next_srv = cur
            .take()
            .map_or_else(|| NamedPipeServer::create_instance(&pipe, &sddl), Ok);
        let Ok(mut srv) = next_srv else {
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        match srv.accept_one() {
            Ok(stream) if !stop.load(Ordering::SeqCst) => {
                cur = NamedPipeServer::create_instance(&pipe, &sddl).ok();
                let h = Arc::clone(&handler);
                if let Err(e) = thread::Builder::new().spawn(move || serve_conn(stream, h)) {
                    eprintln!("DockerApiServer worker error: {e}");
                }
            }
            Ok(_) => break,
            Err(_) if stop.load(Ordering::SeqCst) => break,
            Err(_) => thread::sleep(Duration::from_millis(25)),
        }
    }
    running.store(false, Ordering::SeqCst);
}

/// Background Windows Named Pipe HTTP/1.1 server for the Docker Engine API.
pub struct DockerApiServer {
    pipe_path: String,
    stop_flag: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl DockerApiServer {
    /// Starts the Docker Engine API server on `pipe_path` backed by `engine_root`.
    pub fn start(engine_root: PathBuf, pipe_path: String) -> Result<Self, String> {
        Self::start_with_handler(pipe_path, move |req| {
            crate::docker_api_handlers::handle_request(&engine_root, req)
        })
    }

    /// Starts the Named Pipe HTTP/1.1 server with a custom request handler.
    pub fn start_with_handler<F>(pipe_path: String, handler: F) -> Result<Self, String>
    where
        F: Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
    {
        if pipe_exists(&pipe_path) {
            return Err(format!(
                "Named pipe '{pipe_path}' is already in use (is Docker Desktop running?)"
            ));
        }
        let sddl = current_user_sddl()?;
        let first = NamedPipeServer::create_instance(&pipe_path, &sddl)?;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(true));
        let (s, r, p, h) = (
            Arc::clone(&stop_flag),
            Arc::clone(&running),
            pipe_path.clone(),
            Arc::new(handler) as Handler,
        );
        let t = thread::Builder::new()
            .name("tinbox-docker-api".into())
            .spawn(move || accept_loop(Some(first), p, sddl, s, r, h))
            .map_err(|e| format!("Spawn DockerApiServer failed: {e}"))?;
        Ok(Self {
            pipe_path,
            stop_flag,
            running,
            accept_thread: Some(t),
        })
    }

    /// Returns the Windows Named Pipe path this server listens on.
    #[must_use]
    pub fn pipe_path(&self) -> &str {
        &self.pipe_path
    }

    /// Returns `true` while the accept loop is actively running.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Signals shutdown, unblocks `ConnectNamedPipe`, and joins the accept thread cleanly.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Ok(s) = connect_client(&self.pipe_path, 500) {
            drop(s);
        }
        if let Some(h) = self.accept_thread.take() {
            if h.join().is_err() {
                eprintln!("DockerApiServer thread panicked");
            }
        }
        self.running.store(false, Ordering::SeqCst);
    }
}

impl Drop for DockerApiServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn http_codec_version_strip_chunked_and_headers() {
        assert_eq!(
            strip_api_version_prefix("/v1.45/containers/json"),
            "/containers/json"
        );
        assert_eq!(strip_api_version_prefix("/v1.45"), "/");
        let raw = b"POST /v1.45/images/create?fromImage=alpine%3Alatest HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let req = parse_http_request(&mut Cursor::new(&raw[..]))
            .unwrap()
            .unwrap();
        assert_eq!(
            req.query.get("fromImage").map(String::as_str),
            Some("alpine:latest")
        );
        assert_eq!(req.body, b"hello world");
        let (mut out, mut nc) = (Vec::new(), Vec::new());
        let ok = HttpResponse::text(200, "OK", "text/plain", "OK");
        write_http_response(&mut out, &ok).unwrap();
        let txt = String::from_utf8(out).unwrap();
        assert!(txt.starts_with("HTTP/1.1 200 OK\r\nApi-Version: 1.45\r\n"));
        assert!(txt.ends_with("\r\n\r\nOK"));
        write_http_response(&mut nc, &HttpResponse::no_content()).unwrap();
        assert!(String::from_utf8(nc).unwrap().starts_with("HTTP/1.1 204"));
    }
}
