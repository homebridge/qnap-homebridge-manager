//! HTTPS GET for the app's own updates, without any other program: TLS by rustls (with ring) against the Mozilla root
//! certificates built into the program (webpki-roots), HTTP by `http.rs`. It only talks to GitHub: the address and
//! every redirect must be HTTPS on `github.com`, `api.github.com` or a `*.githubusercontent.com` host.

use crate::http::{self, Body};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::io::{BufReader, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_REDIRECTS: usize = 5;
const CONNECT_TIME: Duration = Duration::from_secs(15);
/// The longest wait for the server to send anything.
const READ_TIME: Duration = Duration::from_secs(30);

/// The hosts the app downloads from: GitHub's API, its release pages and the file servers its downloads redirect to.
pub fn allowed_host(host: &str) -> bool {
    const FILES: &str = ".githubusercontent.com";
    host == "github.com" || host == "api.github.com" || (host.len() > FILES.len() && host.ends_with(FILES))
}

#[derive(Debug, PartialEq)]
struct Url {
    host: String,
    port: u16,
    path: String,
}

fn parse(url: &str) -> Result<Url, String> {
    let rest = url.strip_prefix("https://").ok_or_else(|| format!("{url} is not an HTTPS address"))?;
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let path = if path.starts_with('?') { format!("/{path}") } else { path.to_string() };
    if path.bytes().any(|c| c <= b' ' || c == 0x7f) {
        return Err(format!("{url} is not a valid address"));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| format!("{url} is not a valid address"))?),
        None => (authority, 443),
    };
    let host = host.to_ascii_lowercase();
    if host.is_empty() || !host.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-') {
        return Err(format!("{url} is not a valid address"));
    }
    if !allowed_host(&host) {
        return Err(format!("{host} is not one of GitHub's addresses"));
    }
    Ok(Url { host, port, path })
}

/// Where a redirect leads: an HTTPS address, or a path on the same host.
fn redirect(from: &Url, location: &str) -> Result<String, String> {
    if location.starts_with("https://") {
        Ok(location.to_string())
    } else if location.starts_with('/') && !location.starts_with("//") {
        Ok(format!("https://{}:{}{location}", from.host, from.port))
    } else {
        Err(format!("the server sent the download to {location}, which is not an HTTPS address"))
    }
}

// ring has no post-quantum key exchange (the reason rustls deprecates its provider); a public package does not need
// one, and aws-lc-rs, which has it, needs cmake and a much larger C build.
#[allow(deprecated)]
fn config() -> Result<Arc<ClientConfig>, String> {
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let c = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(c))
}

fn connect(u: &Url) -> Result<TcpStream, String> {
    let addrs = (u.host.as_str(), u.port).to_socket_addrs().map_err(|e| format!("cannot find {}: {e}", u.host))?;
    let mut last = format!("cannot find {}", u.host);
    for a in addrs {
        match TcpStream::connect_timeout(&a, CONNECT_TIME) {
            Ok(s) => {
                s.set_read_timeout(Some(READ_TIME)).map_err(|e| e.to_string())?;
                s.set_write_timeout(Some(READ_TIME)).map_err(|e| e.to_string())?;
                return Ok(s);
            }
            Err(e) => last = format!("cannot connect to {}: {e}", u.host),
        }
    }
    Err(last)
}

/// Downloads `url` into `out`: at most `limit` bytes, within `time`. `progress` is told the bytes received so far.
/// Errors are technical English text, for a `{error}` argument.
pub fn get(
    url: &str,
    headers: &[(&str, &str)],
    limit: u64,
    time: Duration,
    out: &mut dyn Write,
    progress: &mut dyn FnMut(u64),
) -> Result<u64, String> {
    let deadline = Instant::now() + time;
    let cfg = config()?;
    let mut url = url.to_string();
    let mut headers = headers.to_vec();
    headers.push(("Accept-Encoding", "identity"));
    for _ in 0..=MAX_REDIRECTS {
        let u = parse(&url)?;
        let name = ServerName::try_from(u.host.clone()).map_err(|_| format!("{} is not a valid host name", u.host))?;
        let conn = ClientConnection::new(cfg.clone(), name).map_err(|e| e.to_string())?;
        let mut tls = StreamOwned::new(conn, connect(&u)?);
        let host = if u.port == 443 { u.host.clone() } else { format!("{}:{}", u.host, u.port) };
        tls.write_all(&http::request("GET", &u.path, &host, &headers, None, false)).map_err(|e| e.to_string())?;
        tls.flush().map_err(|e| e.to_string())?;
        let mut r = BufReader::new(tls);
        let head = http::read_head(&mut r).map_err(|e| e.to_string())?;
        match head.status {
            200 => {}
            301 | 302 | 303 | 307 | 308 => {
                let location = head.header("location").ok_or("the server sent a redirect without an address")?;
                url = redirect(&u, location)?;
                continue;
            }
            s => return Err(format!("the server answered HTTP {s}")),
        }
        if head.content_length().is_some_and(|n| n > limit) {
            return Err("the answer is larger than expected".into());
        }
        let mut body = Body::new(&head, r);
        // Framed by the end of the connection: a server that closes without TLS's close_notify still ends the body.
        let to_eof = matches!(body, Body::Eof(_));
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            if Instant::now() > deadline {
                return Err("the download took too long".into());
            }
            let n = match body.read(&mut buf) {
                Ok(n) => n,
                Err(e) if to_eof && e.kind() == ErrorKind::UnexpectedEof => 0,
                Err(e) => return Err(e.to_string()),
            };
            if n == 0 {
                return Ok(total);
            }
            total += n as u64;
            if total > limit {
                return Err("the answer is larger than expected".into());
            }
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            progress(total);
        }
    }
    Err("the server redirected too many times".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_github_over_https() {
        for ok in ["github.com", "api.github.com", "release-assets.githubusercontent.com", "objects.githubusercontent.com"] {
            assert!(allowed_host(ok), "{ok}");
        }
        for bad in ["githubusercontent.com", "evilgithub.com", "github.com.evil.net", "evil.net", ".githubusercontent.com"] {
            assert!(!allowed_host(bad), "{bad}");
        }
        assert_eq!(
            parse("https://api.github.com/repos/a/b/releases?per_page=30").unwrap(),
            Url { host: "api.github.com".into(), port: 443, path: "/repos/a/b/releases?per_page=30".into() }
        );
        assert_eq!(parse("https://GitHub.com").unwrap().path, "/");
        assert!(parse("http://github.com/x").is_err());
        assert!(parse("https://user@github.com/x").is_err());
        assert!(parse("https://evil.net/x").is_err());
        assert!(parse("https://github.com/a b").is_err());
        assert!(parse("https://github.com/a\r\nX: y").is_err());
    }

    #[test]
    fn redirects_stay_on_https() {
        let from = parse("https://github.com/a/b/releases/download/v1/x.qpkg").unwrap();
        assert_eq!(
            redirect(&from, "https://release-assets.githubusercontent.com/x?sig=1").unwrap(),
            "https://release-assets.githubusercontent.com/x?sig=1"
        );
        assert_eq!(redirect(&from, "/other").unwrap(), "https://github.com:443/other");
        assert!(redirect(&from, "http://release-assets.githubusercontent.com/x").is_err());
        assert!(redirect(&from, "//evil.net/x").is_err());
        assert!(parse(&redirect(&from, "https://evil.net/x").unwrap()).is_err());
    }

    #[test]
    fn the_roots_and_the_provider_are_built_in() {
        assert!(config().is_ok());
        assert!(webpki_roots::TLS_SERVER_ROOTS.len() > 100);
    }
}
