use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use lyre_model::UserData;
use parking_lot::Mutex;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::{WebSocketStream, accept_hdr_async};

use super::{TOKEN, USER, client, eventually, id};
use crate::socket::Tuning;
use crate::{Socket, SocketEvent};

const SOON: Duration = Duration::from_secs(5);
const TUNING: Tuning = Tuning {
    backoff: Duration::from_millis(10),
    answer: Duration::from_millis(300),
};

struct Server {
    listener: TcpListener,
    url: String,
    /// The Authorization header and the target of every handshake.
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

type Connection = WebSocketStream<TcpStream>;

impl Server {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        Self {
            listener,
            url,
            seen: Arc::default(),
        }
    }

    async fn accept(&self) -> Connection {
        let (stream, _) = timeout(SOON, self.listener.accept())
            .await
            .unwrap()
            .unwrap();
        #[allow(clippy::result_large_err)]
        let note = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
            let header = request.headers()["authorization"].to_str().unwrap();
            let seen = (header.to_owned(), request.uri().to_string());
            self.seen.lock().push(seen);
            Ok(response)
        };
        accept_hdr_async(stream, note).await.unwrap()
    }
}

fn connect(server: &Server) -> (Socket, mpsc::UnboundedReceiver<SocketEvent>) {
    let (sender, events) = mpsc::unbounded_channel();
    let on_event = Box::new(move |event| drop(sender.send(event)));
    let socket = Socket::with_tuning(client(&server.url), on_event, TUNING);
    (socket, events)
}

async fn next(events: &mut mpsc::UnboundedReceiver<SocketEvent>) -> SocketEvent {
    timeout(SOON, events.recv()).await.unwrap().unwrap()
}

async fn push(connection: &mut Connection, text: &str) {
    connection.send(Message::text(text)).await.unwrap();
}

/// The next text message, answering pings on the way.
async fn next_text(connection: &mut Connection) -> String {
    loop {
        let message = timeout(SOON, connection.next()).await.unwrap();
        if let Message::Text(text) = message.unwrap().unwrap() {
            return text.to_string();
        }
    }
}

#[tokio::test]
async fn the_socket_signs_in_by_header_and_passes_changes_on() {
    let server = Server::start().await;
    let (_socket, mut events) = connect(&server);
    let mut connection = server.accept().await;
    assert_eq!(next(&mut events).await, SocketEvent::Connected);
    {
        let seen = server.seen.lock();
        let (header, target) = &seen[0];
        assert!(header.contains(&format!(r#"Token="{TOKEN}""#)), "{header}");
        assert_eq!(target, "/socket");
    }

    let (a, b, c) = (id(1), id(2), id(3));
    let library = format!(
        r#"{{"MessageType":"LibraryChanged","MessageId":"x","Data":{{"CollectionFolders":[],
        "ItemsAdded":["{a}"],"ItemsUpdated":["{b}","?"],"ItemsRemoved":["{c}"]}}}}"#
    );
    push(&mut connection, "not json").await;
    push(&mut connection, r#"{"MessageType":"Sessions","Data":[1]}"#).await;
    push(
        &mut connection,
        r#"{"MessageType":"LibraryChanged","Data":5}"#,
    )
    .await;
    push(&mut connection, &library).await;
    let expected = SocketEvent::LibraryChanged {
        added: vec![a],
        updated: vec![b],
        removed: vec![c],
    };
    assert_eq!(next(&mut events).await, expected);

    let user_data = |user: &str, plays: u32| {
        format!(
            r#"{{"MessageType":"UserDataChanged","Data":{{"UserId":"{user}","UserDataList":
            [{{"ItemId":"{a}","IsFavorite":true,"PlayCount":{plays}}}]}}}}"#
        )
    };
    push(&mut connection, &user_data(&id(9).to_string(), 1)).await;
    push(&mut connection, &user_data(USER, 2)).await;
    let expected = UserData {
        favorite: true,
        play_count: 2,
        last_played: None,
    };
    assert_eq!(
        next(&mut events).await,
        SocketEvent::UserDataChanged(vec![(a, expected)])
    );
}

#[tokio::test]
async fn keep_alive_follows_the_servers_rhythm() {
    let server = Server::start().await;
    let (_socket, _events) = connect(&server);
    let mut connection = server.accept().await;
    let started = tokio::time::Instant::now();
    push(
        &mut connection,
        r#"{"MessageType":"ForceKeepAlive","Data":1}"#,
    )
    .await;
    for _ in 0..3 {
        let text = next_text(&mut connection).await;
        assert_eq!(text, r#"{"MessageType":"KeepAlive"}"#);
    }
    // At once, then twice a second.
    let taken = started.elapsed();
    assert!(
        taken > Duration::from_millis(900) && taken < Duration::from_secs(3),
        "{taken:?}"
    );
}

/// As after the Mac slept: nothing closes the connection, it is just dead.
#[tokio::test]
async fn a_connection_that_stops_answering_is_replaced() {
    let server = Server::start().await;
    let (_socket, mut events) = connect(&server);
    let mut dead = server.accept().await;
    push(&mut dead, r#"{"MessageType":"ForceKeepAlive","Data":1}"#).await;
    assert_eq!(next(&mut events).await, SocketEvent::Connected);
    // Pings are only answered while the connection is read.
    assert_eq!(next(&mut events).await, SocketEvent::Disconnected);
    let _connection = server.accept().await;
    assert_eq!(next(&mut events).await, SocketEvent::Connected);
}

#[tokio::test]
async fn it_connects_again_and_says_so() {
    let server = Server::start().await;
    let (_socket, mut events) = connect(&server);
    let connection = server.accept().await;
    assert_eq!(next(&mut events).await, SocketEvent::Connected);
    drop(connection);
    assert_eq!(next(&mut events).await, SocketEvent::Disconnected);
    // One attempt that never becomes a socket brings no event.
    drop(server.listener.accept().await.unwrap());
    let mut connection = server.accept().await;
    assert_eq!(next(&mut events).await, SocketEvent::Connected);
    connection.close(None).await.unwrap();
    assert_eq!(next(&mut events).await, SocketEvent::Disconnected);
    let _connection = server.accept().await;
    assert_eq!(next(&mut events).await, SocketEvent::Connected);
}

#[tokio::test]
async fn dropping_it_ends_the_connection_and_the_task() {
    struct Alive(Arc<()>);
    let server = Server::start().await;
    let alive = Arc::new(());
    let held = Alive(alive.clone());
    let on_event = Box::new(move |_| {
        let _ = &held.0;
    });
    let socket = Socket::with_tuning(client(&server.url), on_event, TUNING);
    let mut connection = server.accept().await;
    drop(socket);
    let end = timeout(SOON, connection.next()).await.unwrap();
    assert!(!matches!(end, Some(Ok(_))), "{end:?}");
    eventually("the task has let go of its callback", || {
        Arc::strong_count(&alive) == 1
    })
    .await;
    let again = timeout(Duration::from_millis(200), server.listener.accept()).await;
    assert!(again.is_err(), "it connected again");
}
