//! One bounded HTTP/1.1 message per connection. Ignore neither duplicate framing nor
//! transfer encodings; the same parser is used on the client and the server.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
};

const HEAD_LIMIT: usize = 8192;
pub const BODY_LIMIT: usize = 128 * 1024;

pub struct Message {
    pub line: String,
    #[cfg(unix)]
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub fn read(stream: impl Read) -> Result<Message> {
    let mut reader = BufReader::new(stream);
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let remaining = HEAD_LIMIT - head.len();
        ensure!(
            remaining > 0
                && (&mut reader)
                    .take(remaining as u64)
                    .read_until(b'\n', &mut head)?
                    != 0,
            "incomplete or oversized HTTP headers"
        );
    }
    let mut lines = std::str::from_utf8(&head[..head.len() - 4])?.split("\r\n");
    let line = lines
        .next()
        .context("missing HTTP request/status line")?
        .to_owned();
    let mut headers = BTreeMap::new();
    for h in lines {
        let (name, value) = h.split_once(':').context("invalid HTTP header")?;
        ensure!(
            !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !value.chars().any(char::is_control),
            "invalid HTTP header"
        );
        ensure!(
            headers
                .insert(name.to_ascii_lowercase(), value.trim().to_owned())
                .is_none(),
            "duplicate HTTP header"
        );
    }
    ensure!(
        !headers.contains_key("transfer-encoding"),
        "unsupported HTTP transfer encoding"
    );
    let len = headers
        .get("content-length")
        .map(|l| l.parse::<usize>())
        .transpose()?
        .unwrap_or(0);
    ensure!(len <= BODY_LIMIT, "HTTP body too large");
    let mut body = vec![0; len];
    reader.read_exact(&mut body)?;
    Ok(Message {
        line,
        #[cfg(unix)]
        headers,
        body,
    })
}

pub fn request(
    mut stream: impl Read + Write,
    addr: &str,
    path: &str,
    bearer: Option<&str>,
    value: &Value,
) -> Result<Value> {
    let body = serde_json::to_vec(value)?;
    ensure!(body.len() <= BODY_LIMIT, "HTTP body too large");
    let method = if path == "/v1/nodes" { "GET" } else { "POST" };
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n"
    )?;
    if let Some(token) = bearer {
        write!(stream, "Authorization: Bearer {token}\r\n")?;
    }
    write!(
        stream,
        "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)?;
    stream.flush()?;
    let msg = read(stream)?;
    let status = msg
        .line
        .split(' ')
        .nth(1)
        .context("invalid HTTP response")?;
    let reply: Value = serde_json::from_slice(&msg.body)?;
    ensure!(
        status == "200",
        "Hub HTTP {status}: {}",
        reply
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("request rejected")
    );
    Ok(reply)
}

#[cfg(unix)]
pub fn response(mut stream: impl Write, status: &str, value: &Value) -> Result<()> {
    let data = serde_json::to_vec(value)?;
    ensure!(data.len() <= BODY_LIMIT, "response too large");
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        data.len()
    )?;
    stream.write_all(&data)?;
    stream.flush()?;
    Ok(())
}
