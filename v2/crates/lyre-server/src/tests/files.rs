//! A file server that misbehaves on request, which no mock library does.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug, Clone, Copy)]
pub enum Act {
    Serve,
    /// A few megabytes a second.
    Slow,
    /// Answers after this many milliseconds.
    Late(u64),
    /// Closes the connection after this many bytes of the body.
    DropAfter(usize),
    /// Goes silent after this many bytes of the body.
    StallAfter(usize),
    /// Sends the whole file, whatever part was asked for.
    IgnoreRange,
    IgnoreRangeAndDropAfter(usize),
    /// Announces the part that was asked for, and sends nothing.
    Empty,
    Fail(u16),
}

pub struct FileServer {
    pub url: String,
    state: Arc<Mutex<State>>,
}

struct State {
    content: Arc<Vec<u8>>,
    last_modified: String,
    script: VecDeque<Act>,
    otherwise: Act,
    seen: Vec<Seen>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub range: Option<Range<u64>>,
    pub accept_encoding: String,
}

/// Bytes that differ everywhere, so a piece in the wrong place shows.
pub fn content(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as u8
    };
    (0..len).map(|_| next()).collect()
}

impl FileServer {
    /// Follows `script` request by request, and `Serve`s after that.
    pub async fn start(content: Vec<u8>, script: &[Act]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State {
            content: Arc::new(content),
            last_modified: "Mon, 23 Feb 1998 19:43:10 GMT".into(),
            script: script.iter().copied().collect(),
            otherwise: Act::Serve,
            seen: Vec::new(),
        }));
        let shared = state.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(answer(stream, shared.clone()));
            }
        });
        Self { url, state }
    }

    pub fn replace(&self, content: Vec<u8>, last_modified: &str) {
        let mut state = self.state.lock();
        state.content = Arc::new(content);
        state.last_modified = last_modified.into();
    }

    pub fn always(&self, act: Act) {
        self.state.lock().otherwise = act;
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.state.lock().seen.clone()
    }

    pub fn ranges(&self) -> Vec<Option<Range<u64>>> {
        self.seen().into_iter().map(|s| s.range).collect()
    }
}

async fn answer(mut stream: TcpStream, state: Arc<Mutex<State>>) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read_u8().await {
            Ok(byte) => head.push(byte),
            Err(_) => return,
        }
    }
    let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
    let field = |name: &str| {
        let line = head.lines().find(|l| l.starts_with(name))?;
        Some(line[name.len()..].trim().to_owned())
    };
    let range = field("range: bytes=").map(|r| {
        let (first, last) = r.split_once('-').unwrap();
        first.parse::<u64>().unwrap()..last.parse::<u64>().unwrap() + 1
    });
    let (act, content, last_modified) = {
        let mut state = state.lock();
        state.seen.push(Seen {
            range: range.clone(),
            accept_encoding: field("accept-encoding:").unwrap_or_default(),
        });
        let act = state.script.pop_front().unwrap_or(state.otherwise);
        (act, state.content.clone(), state.last_modified.clone())
    };
    let size = content.len() as u64;
    let ignored = matches!(act, Act::IgnoreRange | Act::IgnoreRangeAndDropAfter(_));
    let (status, part) = match range {
        _ if matches!(act, Act::Fail(_)) => ("", 0..0),
        Some(range) if !ignored && range.start >= size => ("416 Range Not Satisfiable", 0..0),
        Some(range) if !ignored => ("206 Partial Content", range.start..range.end.min(size)),
        _ => ("200 OK", 0..size),
    };
    let mut reply = match act {
        Act::Fail(status) => format!("HTTP/1.1 {status} Failed\r\n"),
        _ => format!("HTTP/1.1 {status}\r\nLast-Modified: {last_modified}\r\n"),
    };
    if status.starts_with("206") {
        let last = part.end - 1;
        reply += &format!("Content-Range: bytes {}-{last}/{size}\r\n", part.start);
    }
    let body = match act {
        Act::Empty => &[][..],
        _ => &content[part.start as usize..part.end as usize],
    };
    reply += &format!(
        "Content-Type: audio/flac\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let sent = match act {
        Act::DropAfter(n) | Act::StallAfter(n) | Act::IgnoreRangeAndDropAfter(n) => {
            n.min(body.len())
        }
        _ => body.len(),
    };
    if let Act::Late(milliseconds) = act {
        tokio::time::sleep(Duration::from_millis(milliseconds)).await;
    }
    let _ = stream.write_all(reply.as_bytes()).await;
    for piece in body[..sent].chunks(16 * 1024) {
        if stream.write_all(piece).await.is_err() {
            return;
        }
        if matches!(act, Act::Slow) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
    let _ = stream.flush().await;
    if matches!(act, Act::StallAfter(_)) {
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}
