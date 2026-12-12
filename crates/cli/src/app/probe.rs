//! Short-lived, loopback-only acceptance page. It has no access to the job
//! queue. A correct response demonstrates interaction, not tool attestation.
use anyhow::Result;
use qiao_protocol::crypto::random_hex;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

pub(super) struct Page {
    pub code: String,
    url: String,
    stop: Arc<AtomicBool>,
    clicked: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Page {
    pub fn start() -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let route = format!("/{}", random_hex(16)?);
        let url = format!("http://{addr}{route}");
        let code = random_hex(8)?;
        let stop = Arc::new(AtomicBool::new(false));
        let clicked = Arc::new(AtomicBool::new(false));
        let worker = {
            let code = code.clone();
            let stop = stop.clone();
            let clicked = clicked.clone();
            thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    if let Ok((mut stream, _)) = listener.accept() {
                        let _ = respond(&mut stream, &route, &code, &clicked);
                    } else {
                        thread::sleep(Duration::from_millis(40));
                    }
                }
            })
        };
        Ok(Self {
            code,
            url,
            stop,
            clicked,
            worker: Some(worker),
        })
    }
    pub fn clicked(&self) -> bool {
        self.clicked.load(Ordering::Acquire)
    }
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn respond(socket: &mut TcpStream, route: &str, code: &str, clicked: &AtomicBool) -> Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(1)))?;
    socket.set_write_timeout(Some(Duration::from_secs(1)))?;
    let mut input = BufReader::new((&*socket).take(8192));
    let mut line = String::new();
    input.read_line(&mut line)?;
    let request = line.trim_end().to_owned();
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line == "\r\n" {
            break;
        }
    }
    let body = if request == format!("GET {route} HTTP/1.1") {
        format!(
            r#"<h1>浏览器验收</h1><p>点击按钮，将下一页的验收码交回 Qiao。</p>
        <form method="post" action="{route}/reveal"><button type="submit">显示验收码</button></form>"#
        )
    } else if request == format!("POST {route}/reveal HTTP/1.1") {
        clicked.store(true, Ordering::Release);
        format!("<h1>验收码</h1><code>{code}</code><p>请在本次任务中交回此码。</p>")
    } else {
        socket.write_all(
            b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        )?;
        return Ok(());
    };
    let html = format!(
        r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
    <title>Qiao · 浏览器验收</title><style>body{{margin:12vh auto;padding:24px;max-width:420px;background:#f5f6fa;color:#233149;font:16px system-ui}}
    main{{padding:36px;border-radius:20px;background:white;box-shadow:0 8px 40px #16244610}}small{{color:#4557cc;font-weight:700;letter-spacing:2px}}
    h1{{margin:12px 0}}p{{line-height:1.8;color:#505b70}}button,code{{font-size:18px;display:block;border:0;border-radius:9px;padding:12px 20px}}
    button{{cursor:pointer;background:#354bc1;color:white}}code{{background:#eff3ff;font-size:20px}}</style>
    <main><small>QIAO</small>{body}</main></html>"#
    );
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{html}",
        html.len()
    )?;
    Ok(())
}
