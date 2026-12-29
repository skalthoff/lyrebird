//! The server's push channel. It only says that something changed; the sync
//! asks what.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use lyre_model::{ItemId, UserData};
use reqwest::{Method, StatusCode, Upgraded, header};
use serde::Deserialize;
use serde_json::value::RawValue;
use tokio::task::AbortHandle;
use tokio::time::{Instant, MissedTickBehavior, interval, interval_at, sleep, sleep_until};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

use crate::dto::UserRow;
use crate::http::{self, delay, unreachable};
use crate::{Client, Result, ServerError};

const LONGEST_BACKOFF: Duration = Duration::from_secs(30);
/// A connection that lasted this long was a good one.
const STEADY: Duration = Duration::from_secs(20);
const HANDSHAKE: Duration = Duration::from_secs(20);
/// Until the server says otherwise.
const KEEP_ALIVE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
pub enum SocketEvent {
    /// Connected, for the first time or again. Changes may have been missed.
    Connected,
    Disconnected,
    LibraryChanged {
        added: Vec<ItemId>,
        updated: Vec<ItemId>,
        removed: Vec<ItemId>,
    },
    UserDataChanged(Vec<(ItemId, UserData)>),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Tuning {
    pub backoff: Duration,
    /// How long a ping may go unanswered.
    pub answer: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            backoff: Duration::from_secs(1),
            answer: Duration::from_secs(10),
        }
    }
}

type OnEvent = Box<dyn Fn(SocketEvent) + Send + Sync>;

/// Reconnects by itself, with backoff, until dropped.
pub struct Socket {
    stopped: Arc<AtomicBool>,
    task: AbortHandle,
}

impl Socket {
    /// Call it inside a tokio runtime. One event may still be on its way when
    /// the socket is dropped.
    pub fn connect(client: Client, on_event: Box<dyn Fn(SocketEvent) + Send + Sync>) -> Self {
        Self::with_tuning(client, on_event, Tuning::default())
    }

    pub(crate) fn with_tuning(client: Client, on_event: OnEvent, tuning: Tuning) -> Self {
        let stopped = Arc::new(AtomicBool::new(false));
        let events = Events {
            stopped: stopped.clone(),
            on_event,
        };
        let task = tokio::spawn(run(client, events, tuning)).abort_handle();
        Self { stopped, task }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.task.abort();
    }
}

struct Events {
    stopped: Arc<AtomicBool>,
    on_event: OnEvent,
}

impl Events {
    fn send(&self, event: SocketEvent) {
        if !self.stopped.load(Ordering::SeqCst) {
            (self.on_event)(event);
        }
    }
}

async fn run(client: Client, events: Events, tuning: Tuning) {
    let mut failures = 0;
    loop {
        match tokio::time::timeout(HANDSHAKE, open(&client)).await {
            Ok(Ok(stream)) => {
                let since = Instant::now();
                events.send(SocketEvent::Connected);
                let why = listen(stream, &client, &events, tuning.answer).await;
                tracing::info!(why, "the push channel closed");
                events.send(SocketEvent::Disconnected);
                if since.elapsed() >= STEADY {
                    failures = 0;
                }
            }
            Ok(Err(error)) => tracing::info!(%error, "the push channel can't connect"),
            Err(_) => tracing::info!("the push channel got no answer"),
        }
        sleep(delay(tuning.backoff, failures, LONGEST_BACKOFF)).await;
        failures += 1;
    }
}

/// The handshake goes through the same HTTP library as everything else, so
/// that certificates, proxies and redirects are treated alike.
async fn open(client: &Client) -> Result<WebSocketStream<Upgraded>> {
    // Upgrades only exist in HTTP/1.1.
    let http = http::builder(client.pace())
        .http1_only()
        .build()
        .map_err(unreachable)?;
    let key = generate_key();
    let response = http
        .request(Method::GET, client.url("socket"))
        .header(header::AUTHORIZATION, client.authorization())
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, &key)
        .send()
        .await
        .map_err(unreachable)?;
    let accepted = response.status() == StatusCode::SWITCHING_PROTOCOLS
        && response
            .headers()
            .get(header::SEC_WEBSOCKET_ACCEPT)
            .is_some_and(|v| v.as_bytes() == derive_accept_key(key.as_bytes()).as_bytes());
    if !accepted {
        if response.status() != StatusCode::SWITCHING_PROTOCOLS {
            http::check(response, client.token()).await?;
        }
        return Err(ServerError::Malformed("it has no push channel".into()));
    }
    let stream = response.upgrade().await.map_err(unreachable)?;
    Ok(WebSocketStream::from_raw_socket(stream, Role::Client, None).await)
}

/// Returns why it ended.
async fn listen(
    mut stream: WebSocketStream<Upgraded>,
    client: &Client,
    events: &Events,
    patience: Duration,
) -> &'static str {
    let half = KEEP_ALIVE / 2;
    let mut beat = interval_at(Instant::now() + half, half);
    beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // When the oldest unanswered ping counts as lost.
    let mut answer_due: Option<Instant> = None;
    loop {
        let due = answer_due.unwrap_or_else(Instant::now);
        tokio::select! {
            message = stream.next() => {
                answer_due = None;
                let text = match message {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Close(_))) | None => return "the server closed it",
                    Some(Err(_)) => return "the connection broke",
                    Some(Ok(_)) => continue,
                };
                match read(&text, client.account().user_id) {
                    Push::KeepAlive(period) => {
                        beat = interval(period / 2);
                        beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
                    }
                    Push::Event(event) => events.send(event),
                    Push::Other => {}
                }
            }
            _ = beat.tick() => {
                // Servers needn't answer the text, but every one answers a ping.
                let text = Message::text(r#"{"MessageType":"KeepAlive"}"#);
                let sent = async {
                    stream.feed(text).await?;
                    stream.send(Message::Ping(Vec::new().into())).await
                };
                if !matches!(tokio::time::timeout(patience, sent).await, Ok(Ok(()))) {
                    return "a ping couldn't be sent";
                }
                answer_due.get_or_insert(Instant::now() + patience);
            }
            () = sleep_until(due), if answer_due.is_some() => return "a ping wasn't answered",
        }
    }
}

enum Push {
    /// The server wants to hear from us at least this often.
    KeepAlive(Duration),
    Event(SocketEvent),
    Other,
}

fn read(text: &str, user: ItemId) -> Push {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Envelope<'a> {
        message_type: String,
        #[serde(borrow)]
        data: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Library {
        #[serde(default)]
        items_added: Vec<String>,
        #[serde(default)]
        items_updated: Vec<String>,
        #[serde(default)]
        items_removed: Vec<String>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct UserChange {
        user_id: String,
        user_data_list: Vec<UserRow>,
    }

    let read = || -> serde_json::Result<Push> {
        let envelope: Envelope = serde_json::from_str(text)?;
        let data = envelope.data.map_or("null", RawValue::get);
        Ok(match envelope.message_type.as_str() {
            "ForceKeepAlive" => {
                let seconds: u32 = serde_json::from_str(data)?;
                Push::KeepAlive(Duration::from_secs(seconds.clamp(1, 3600).into()))
            }
            "LibraryChanged" => {
                let change: Library = serde_json::from_str(data)?;
                let (added, updated, removed) = (
                    ids(change.items_added),
                    ids(change.items_updated),
                    ids(change.items_removed),
                );
                if added.is_empty() && updated.is_empty() && removed.is_empty() {
                    return Ok(Push::Other);
                }
                Push::Event(SocketEvent::LibraryChanged {
                    added,
                    updated,
                    removed,
                })
            }
            "UserDataChanged" => {
                let change: UserChange = serde_json::from_str(data)?;
                if change.user_id.parse() != Ok(user) {
                    return Ok(Push::Other);
                }
                let rows = change.user_data_list.into_iter();
                let rows = rows.filter_map(|row| Some((row.item_id?, row.into())));
                Push::Event(SocketEvent::UserDataChanged(rows.collect()))
            }
            _ => Push::Other,
        })
    };
    read().unwrap_or_else(|error| {
        tracing::warn!(%error, "a pushed message can't be read");
        Push::Other
    })
}

fn ids(texts: Vec<String>) -> Vec<ItemId> {
    texts.iter().filter_map(|t| t.parse().ok()).collect()
}
