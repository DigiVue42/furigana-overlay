//! Just enough of a web server for the phone app: one request for each
//! connection. Browsers often try `https` first. They only go on to the real
//! link once that has failed, so such a try is turned down at once.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// How long a browser may take to send or fetch something.
const PATIENCE: Duration = Duration::from_secs(15);
const LARGEST_HEAD: usize = 16 << 10;
/// Connections that are served at the same time. Browsers keep a few open
/// without using them.
const BUSY: usize = 64;
/// First byte of an attempt at a secure connection, and the answer to it: a
/// fatal alert that says that none can be agreed on.
const SECURE: u8 = 0x16;
const NOT_SECURE: [u8; 7] = [0x15, 3, 1, 0, 2, 2, 40];

pub struct Request {
    pub from: IpAddr,
    pub method: String,
    /// Without what follows a question mark.
    pub path: String,
    headers: Vec<(String, String)>,
    stream: TcpStream,
    /// The part of the body that came along with the headers.
    early: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    /// Reads the body, or returns nothing if it is too large or incomplete.
    pub fn body(&mut self, limit: usize) -> Option<Vec<u8>> {
        let length: usize = self.header("Content-Length").map_or(Some(0), |l| l.parse().ok())?;
        if length > limit || self.header("Transfer-Encoding").is_some() {
            return None;
        }
        if self.header("Expect").is_some() {
            self.stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").ok()?;
        }
        let mut body = std::mem::take(&mut self.early);
        body.truncate(length);
        let missing = (length - body.len()) as u64;
        (&self.stream).take(missing).read_to_end(&mut body).ok()?;
        (body.len() == length).then_some(body)
    }

    pub fn respond(mut self, status: u16, headers: &[(&str, &str)], body: &[u8]) -> io::Result<()> {
        let reason = if status < 400 { "OK" } else { "Refused" };
        let mut head = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
        for (name, value) in headers {
            // A line break would let a value add headers of its own.
            let value: String = value.chars().filter(|c| !c.is_control()).collect();
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        self.stream.write_all(head.as_bytes())?;
        if self.method != "HEAD" {
            self.stream.write_all(body)?;
        }
        finish(&self.stream);
        Ok(())
    }
}

/// Closes a connection so that the other side still gets the answer, even if
/// it was not done sending.
fn finish(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = io::copy(&mut stream.take(1 << 20), &mut io::sink());
}

fn read(mut stream: TcpStream, from: IpAddr) -> Option<Request> {
    stream.set_nodelay(true).ok()?;
    stream.set_read_timeout(Some(PATIENCE)).ok()?;
    stream.set_write_timeout(Some(PATIENCE)).ok()?;
    let mut head = Vec::new();
    let mut part = [0; 4096];
    let end = loop {
        let count = stream.read(&mut part).ok().filter(|&count| count > 0)?;
        head.extend_from_slice(&part[..count]);
        if head[0] == SECURE {
            let _ = stream.write_all(&NOT_SECURE);
            finish(&stream);
            return None;
        }
        if let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if head.len() > LARGEST_HEAD {
            return None;
        }
    };
    let early = head.split_off(end + 4);
    let head = String::from_utf8_lossy(&head[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, address) = (first.next()?.to_string(), first.next()?);
    let path = address.split('?').next()?.to_string();
    let headers = lines.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.trim().to_string(), v.trim().to_string())).collect();
    Some(Request { from, method, path, headers, stream, early })
}

pub struct Server {
    pub port: u16,
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// Listens on the first of these ports that is free.
    pub fn start(mut ports: impl Iterator<Item = u16>, answer: impl Fn(Request) + Send + Sync + 'static) -> Option<Server> {
        let (listener, port) = ports.find_map(|port| Some((TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).ok()?, port)))?;
        let stopped = Arc::new(AtomicBool::new(false));
        let (stop, answer, busy) = (stopped.clone(), Arc::new(answer), Arc::new(AtomicUsize::new(0)));
        let thread = thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let Ok((stream, from)) = listener.accept() else {
                    // Such as when too many files are open; that passes.
                    thread::sleep(Duration::from_millis(50));
                    continue;
                };
                let place = Place(busy.clone());
                if place.0.fetch_add(1, Ordering::Relaxed) >= BUSY {
                    continue;
                }
                let answer = answer.clone();
                thread::spawn(move || {
                    let _place = place;
                    if let Some(request) = read(stream, from.ip()) {
                        answer(request);
                    }
                });
            }
        });
        Some(Server { port, stopped, thread: Some(thread) })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        // The listener sees that it should stop when one more visitor knocks.
        let here = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let knocked = TcpStream::connect_timeout(&here, Duration::from_millis(500)).is_ok();
        if let Some(thread) = self.thread.take().filter(|_| knocked) {
            let _ = thread.join();
        }
    }
}

struct Place(Arc<AtomicUsize>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}
