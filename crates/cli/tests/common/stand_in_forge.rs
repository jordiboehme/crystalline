//! A stand-in for GitHub over plain HTTP, for the tests that run a real
//! connect of a team domain.
#![allow(dead_code)]

/// A stand-in for GitHub answering exactly what a nameless connect of
/// `acme/kb` asks, over plain HTTP on a local port the config's
/// `github.api_url` points at: the token check (`/user`), the repository's
/// default branch (`trunk`), the MANIFEST read (`manifest` when given, else
/// 404: then the repository declares no name, and the connect falls back to
/// the repository's own, `kb`), the branch head and the tarball. Every path
/// asked is recorded.
pub struct StandInForge {
    pub url: String,
    asked: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    _thread: std::thread::JoinHandle<()>,
}

impl StandInForge {
    pub const HEAD: &'static str = "c0ffee";

    pub fn start(tarball: Vec<u8>, manifest: Option<&str>) -> StandInForge {
        let manifest = manifest.map(|m| m.as_bytes().to_vec());
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let seen = asked.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    continue;
                }
                // Drain the headers; every request here is a bodiless GET.
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let target = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                let path = target.split('?').next().unwrap_or_default().to_string();
                seen.lock().unwrap().push(target.clone());
                let (status, kind, body): (&str, &str, Vec<u8>) = match path.as_str() {
                    "/user" => (
                        "200 OK",
                        "application/json",
                        br#"{"login":"probe"}"#.to_vec(),
                    ),
                    "/repos/acme/kb" => (
                        "200 OK",
                        "application/json",
                        br#"{"default_branch":"trunk"}"#.to_vec(),
                    ),
                    "/repos/acme/kb/git/ref/heads/trunk" => (
                        "200 OK",
                        "application/json",
                        format!(r#"{{"object":{{"sha":"{}"}}}}"#, Self::HEAD).into_bytes(),
                    ),
                    "/repos/acme/kb/contents/MANIFEST.md" if manifest.is_some() => (
                        "200 OK",
                        "application/vnd.github.raw+json",
                        manifest.clone().unwrap(),
                    ),
                    p if p == format!("/repos/acme/kb/tarball/{}", Self::HEAD) => {
                        ("200 OK", "application/x-gzip", tarball.clone())
                    }
                    _ => (
                        "404 Not Found",
                        "application/json",
                        br#"{"message":"Not Found"}"#.to_vec(),
                    ),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        StandInForge {
            url,
            asked,
            _thread: thread,
        }
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

/// `files` as GitHub serves a repository tarball: gzipped, every entry under
/// one top-level `<owner>-<repo>-<sha>/` directory.
pub fn github_tarball(files: &[(&str, &str)]) -> Vec<u8> {
    let mut archive = Vec::new();
    {
        let encoder = flate2::write::GzEncoder::new(&mut archive, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (path, text) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(text.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    format!("acme-kb-{}/{path}", StandInForge::HEAD),
                    text.as_bytes(),
                )
                .unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
    }
    archive
}
