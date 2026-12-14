//! Loopback HTTP and HLS tests without public URLs. Serves `fixtures/hls`
//! over HTTP/1.0 with a moving live window, a header-protected range server
//! and a plain file server that ignores `Range`.

use crate::{cargo, cmd, run_timeout};
use anyhow::{Context, Result};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FOLDER: &str = "fixtures/hls";
const TIMEOUT: Duration = Duration::from_secs(60);

pub fn serve() -> Result<()> {
    let mut c = cmd(
        "ffmpeg",
        [
            "-nostdin",
            "-v",
            "error",
            "-y",
            "-i",
            "variant0.m3u8",
            "-t",
            "3",
        ],
    );
    c.args(["-c", "copy", "-movflags", "+faststart", "norange.mp4"])
        .current_dir(FOLDER);
    crate::run(c)?;

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    let live = Arc::new(Mutex::new(Instant::now()));
    let server = Server {
        folder: std::fs::canonicalize(FOLDER)?,
        live: live.clone(),
    };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let server = server.clone();
            std::thread::spawn(move || {
                if let Err(e) = server.handle(stream) {
                    eprintln!("loopback server: {e:#}");
                }
            });
        }
    });

    let mut c = cargo(&[
        "test",
        "--locked",
        "-p",
        "wgpu-video",
        "--test",
        "thumbnail",
        "thumbnail_network",
        "--",
        "--ignored",
    ]);
    c.env("VIDEO_TEST_THUMBNAIL", &base);
    run_timeout(c, TIMEOUT)?;
    for (name, case) in [
        ("master.m3u8", "hls"),
        ("norange.mp4", "no_range"),
        ("live.m3u8", "live_window"),
    ] {
        *live.lock().unwrap() = Instant::now();
        let mut c = cargo(&[
            "test",
            "--locked",
            "-p",
            "wgpu-video",
            "--test",
            "play",
            case,
            "--",
            "--ignored",
        ]);
        c.env("VIDEO_TEST_HLS", format!("{base}/{name}"));
        run_timeout(c, TIMEOUT)?;
    }
    Ok(())
}

#[derive(Clone)]
struct Server {
    folder: PathBuf,
    live: Arc<Mutex<Instant>>,
}

struct Response {
    status: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl Response {
    fn new(status: &'static str, kind: &str, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type", kind.into())],
            body,
        }
    }
    fn error(status: &'static str) -> Self {
        Self::new(status, "text/plain", status.as_bytes().to_vec())
    }
}

impl Server {
    fn handle(&self, stream: TcpStream) -> Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let mut parts = line.split_whitespace();
        let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
        let mut headers = Vec::new();
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h)? == 0 || h.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
            }
        }
        let header = |name: &str| {
            headers
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        let response = match method {
            "GET" | "HEAD" => self.respond(path, header)?,
            _ => Response::error("501 Not Implemented"),
        };
        write(stream, response, method == "HEAD")
    }

    fn respond<'a>(
        &self,
        path: &str,
        header: impl Fn(&str) -> Option<&'a str>,
    ) -> Result<Response> {
        let path = path.split('?').next().unwrap_or(path);
        if let Some(rest) = path.strip_prefix("/protected/") {
            if header("x-preview") != Some("allowed") {
                return Ok(Response::error("403 Forbidden"));
            }
            if rest == "movie.mp4" {
                return self.ranged(header("range"));
            }
            return self.file(rest);
        }
        let playlist = |text: String| {
            Response::new("200 OK", "application/vnd.apple.mpegurl", text.into_bytes())
        };
        Ok(match path {
            "/live.m3u8" => playlist(
                std::fs::read_to_string(self.folder.join("master.m3u8"))?
                    .replace("variant", "live"),
            ),
            "/live0.m3u8" | "/live1.m3u8" => {
                let variant = &path[5..6];
                let first = self.live.lock().unwrap().elapsed().as_secs().min(6);
                let mut text = format!(
                    "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n"
                );
                for i in first..first + 6 {
                    text += &format!("#EXTINF:1.0,\nvariant{variant}{i}.ts\n");
                }
                playlist(text)
            }
            _ => self.file(path.trim_start_matches('/'))?,
        })
    }

    /// A whole file with no range support.
    fn file(&self, name: &str) -> Result<Response> {
        if name.is_empty()
            || Path::new(name)
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Ok(Response::error("404 Not Found"));
        }
        let Ok(body) = std::fs::read(self.folder.join(name)) else {
            return Ok(Response::error("404 Not Found"));
        };
        let kind = match Path::new(name).extension().and_then(|e| e.to_str()) {
            Some("m3u8") => "application/vnd.apple.mpegurl",
            Some("ts") => "video/mp2t",
            Some("mp4") => "video/mp4",
            _ => "application/octet-stream",
        };
        Ok(Response::new("200 OK", kind, body))
    }

    /// `norange.mp4` served with byte ranges.
    fn ranged(&self, range: Option<&str>) -> Result<Response> {
        let data = std::fs::read(self.folder.join("norange.mp4"))?;
        let offset: usize = range
            .and_then(|r| r.strip_prefix("bytes="))
            .and_then(|r| r.split('-').next())
            .filter(|s| !s.is_empty())
            .map(str::parse)
            .transpose()
            .context("bad Range header")?
            .unwrap_or(0);
        if offset >= data.len() {
            return Ok(Response::error("416 Range Not Satisfiable"));
        }
        let total = data.len();
        let mut r = Response::new("206 Partial Content", "video/mp4", data[offset..].to_vec());
        r.headers.push(("Accept-Ranges", "bytes".into()));
        r.headers.push((
            "Content-Range",
            format!("bytes {offset}-{}/{total}", total - 1),
        ));
        Ok(r)
    }
}

fn write(mut stream: TcpStream, r: Response, head: bool) -> Result<()> {
    let mut out = format!(
        "HTTP/1.0 {}\r\nContent-Length: {}\r\n",
        r.status,
        r.body.len()
    );
    for (k, v) in &r.headers {
        out += &format!("{k}: {v}\r\n");
    }
    out += "Connection: close\r\n\r\n";
    stream.write_all(out.as_bytes())?;
    if !head {
        // Clients may close early after reading what they need.
        let _ = stream.write_all(&r.body);
    }
    Ok(())
}
