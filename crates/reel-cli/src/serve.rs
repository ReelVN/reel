//! Loopback preview for compiled Web exports. Never expose the project tree.
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

pub(crate) fn run(directory: &Path, port: u16) -> io::Result<()> {
    let root = export_root(directory).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "cannot serve {}: {error}. Run reel export --release -t web first",
                directory.display()
            ),
        )
    })?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let address = listener.local_addr()?;
    let hosts = [address.to_string(), format!("localhost:{}", address.port())];
    println!("http://{address}/");
    io::stdout().flush()?;

    // Browsers can open idle connections ahead of actual script and WASM requests.
    // A fixed set of workers keeps those sockets from blocking the whole preview.
    let serve = || -> io::Result<()> {
        for client in listener.incoming() {
            let mut stream = client?;
            // Refreshing the page can cancel any individual transfer.
            let _ = respond(&mut stream, &root, &hosts);
        }
        Ok(())
    };
    thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(serve);
        }
        serve()
    })
}

fn export_root(directory: &Path) -> io::Result<PathBuf> {
    let root = directory.canonicalize()?;
    let mut index = Vec::new();
    open(&root, "index.html")?
        .take(4096)
        .read_to_end(&mut index)?;
    if directory.is_symlink()
        || !String::from_utf8_lossy(&index).contains(r#"<meta name="generator" content="Reel">"#)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a Reel Web export directory",
        ));
    }
    open(&root, "game.asb")?;
    Ok(root)
}

fn respond(stream: &mut TcpStream, root: &Path, hosts: &[String; 2]) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let mut reader = BufReader::new(stream.take(16 << 10));
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        if reader.read_line(&mut headers)? == 0 {
            return error(stream, "400 Bad Request");
        }
    }
    let (path, head) = match request(&headers, hosts) {
        Ok(request) => request,
        Err(status) => return error(stream, status),
    };
    let Some(mime) = content_type(path) else {
        return error(stream, "404 Not Found");
    };
    let Ok(file) = open(root, path) else {
        return error(stream, "404 Not Found");
    };
    let length = file.metadata()?.len();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {length}\r\n\
        Cache-Control: no-cache\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n"
    )?;
    if !head {
        io::copy(&mut file.take(length), stream)?;
    }
    Ok(())
}

fn error(stream: &mut TcpStream, status: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: 0\r\nCache-Control: no-cache\r\n\
        Allow: GET, HEAD\r\nConnection: close\r\n\r\n"
    )
}

fn request<'a>(headers: &'a str, hosts: &[String; 2]) -> Result<(&'a str, bool), &'static str> {
    const BAD_REQUEST: &str = "400 Bad Request";
    let mut lines = headers.lines();
    let mut words = lines.next().ok_or(BAD_REQUEST)?.split_ascii_whitespace();
    let method = words.next().ok_or(BAD_REQUEST)?;
    let target = words.next().ok_or(BAD_REQUEST)?;
    if !matches!(words.next(), Some("HTTP/1.0" | "HTTP/1.1")) || words.next().is_some() {
        return Err(BAD_REQUEST);
    }
    let mut host = None;
    for line in lines.take_while(|line| !line.is_empty()) {
        let (key, value) = line.split_once(':').ok_or(BAD_REQUEST)?;
        if key.eq_ignore_ascii_case("host") && host.replace(value.trim()).is_some() {
            return Err(BAD_REQUEST);
        }
    }
    let host = host.ok_or(BAD_REQUEST)?;
    if !hosts.iter().any(|allowed| {
        allowed.eq_ignore_ascii_case(host)
            || allowed
                .strip_suffix(":80")
                .is_some_and(|name| name.eq_ignore_ascii_case(host))
    }) {
        return Err("403 Forbidden");
    }
    if !matches!(method, "GET" | "HEAD") {
        return Err("405 Method Not Allowed");
    }
    let path = target
        .strip_prefix('/')
        .ok_or(BAD_REQUEST)?
        .split('?')
        .next()
        .unwrap();
    Ok((
        if path.is_empty() { "index.html" } else { path },
        method == "HEAD",
    ))
}

// Match literal URL segments before constructing a filesystem path. Encoded
// separators, parent directories and extra files are outside the export format.
fn content_type(path: &str) -> Option<&'static str> {
    const BINARY: &str = "application/octet-stream";
    match path {
        "index.html" => Some("text/html; charset=utf-8"),
        "game.asb" | "game.rtp" | "resources.rpk" => Some(BINARY),
        _ if path.starts_with("resources-") => {
            let number = path.strip_prefix("resources-")?.strip_suffix(".rpk")?;
            (number.len() >= 3 && number.bytes().all(|b| b.is_ascii_digit())).then_some(BINARY)
        }
        _ => {
            let (hash, file) = path.strip_prefix("player-")?.split_once('/')?;
            if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return None;
            }
            match file {
                "preview.js" | "reel_web.js" => Some("text/javascript; charset=utf-8"),
                "reel_web_bg.wasm" => Some("application/wasm"),
                _ => None,
            }
        }
    }
}

fn open(root: &Path, path: &str) -> io::Result<File> {
    let file = root.join(path);
    if file.canonicalize()? != file || !file.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    File::open(file)
}
