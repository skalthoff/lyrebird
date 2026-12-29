use std::io::Write;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use lyre_model::{ArtistRef, AudioFormat, Codec, LyricLine, PlaylistEntry, Track, UserData};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{body_json, header_exists, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{TOKEN, USER, account, client, client_with_patience, credentials, id};
use crate::{Client, ListenReport, Page, PlaybackReport, ServerError};

const FIRST_PAGE: Page = Page {
    start: 0,
    limit: 50,
    changed_since: None,
};

fn page_of(items: Value) -> ResponseTemplate {
    let total = items.as_array().unwrap().len();
    ResponseTemplate::new(200).set_body_json(json!({ "Items": items, "TotalRecordCount": total }))
}

async fn answer_everything(answer: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(answer)
        .mount(&server)
        .await;
    server
}

async fn requests(server: &MockServer) -> Vec<Request> {
    server.received_requests().await.unwrap()
}

fn query(request: &Request, name: &str) -> Option<String> {
    let mut pairs = request.url.query_pairs();
    pairs.find(|(n, _)| n == name).map(|(_, v)| v.into_owned())
}

fn public_info() -> ResponseTemplate {
    ResponseTemplate::new(200)
        .set_body_json(json!({ "Id": "abc", "ServerName": "Home", "Version": "12.4.0" }))
}

fn listen_report() -> ListenReport {
    ListenReport {
        track: id(1),
        play_session: "s1".into(),
        started_at: 1_700_000_000_123,
        stopped_at: 1_700_000_100_000,
        position_ms: 99_000,
        listened_ms: 98_000,
    }
}

fn playback_report() -> PlaybackReport {
    PlaybackReport {
        track: id(1),
        play_session: "s1".into(),
        position_ms: 1_500,
        paused: true,
    }
}

fn flac_track() -> Value {
    json!({
        "Id": id(1), "Type": "Audio", "Name": "Payphone",
        "Album": "Overexposed", "AlbumId": id(2), "AlbumPrimaryImageTag": "cover",
        "AlbumArtist": "Various Artists",
        "AlbumArtists": [{ "Id": id(3), "Name": "Various Artists" }],
        "Artists": ["Maroon 5"], "ArtistItems": [{ "Id": id(4), "Name": "Maroon 5" }],
        "IndexNumber": 2, "ParentIndexNumber": 1, "ProductionYear": 2012,
        "Genres": ["Pop; Rock", "Pop"], "RunTimeTicks": 2_313_866_670_i64,
        "NormalizationGain": -10.3, "HasLyrics": true, "ImageTags": {},
        "DateCreated": "2026-04-24T17:54:45.6519570Z",
        "UserData": {
            "IsFavorite": true, "PlayCount": 7,
            "LastPlayedDate": "2026-12-01T00:00:00.0000000Z"
        },
        "MediaSources": [{
            "Container": "flac", "Size": 31_000_000, "Bitrate": 1_071_000,
            "MediaStreams": [
                { "Type": "EmbeddedImage", "Codec": "mjpeg" },
                {
                    "Type": "Audio", "Codec": "flac", "SampleRate": 96_000,
                    "BitDepth": 24, "Channels": 2
                }
            ]
        }]
    })
}

#[tokio::test]
async fn a_track_keeps_everything_playback_needs() {
    let server = answer_everything(page_of(json!([flac_track()]))).await;
    let page = client(&server.uri()).tracks(FIRST_PAGE).await.unwrap();
    let artist = |n, name: &str| ArtistRef {
        id: Some(id(n)),
        name: name.into(),
    };
    let expected = Track {
        id: id(1),
        title: "Payphone".into(),
        album_id: Some(id(2)),
        album: "Overexposed".into(),
        artists: vec![artist(4, "Maroon 5")],
        album_artists: vec![artist(3, "Various Artists")],
        disc: Some(1),
        number: Some(2),
        year: Some(2012),
        genres: vec!["Pop".into(), "Rock".into()],
        duration_ms: 231_386,
        format: Some(AudioFormat {
            codec: Codec::Flac,
            container: "flac".into(),
            sample_rate: 96_000,
            bits: Some(24),
            channels: 2,
            bitrate: Some(1_071_000),
        }),
        size: Some(31_000_000),
        gain_db: Some(-10.3),
        image_tag: Some("cover".into()),
        has_lyrics: true,
        added_at: 1_777_053_285,
        user: UserData {
            favorite: true,
            play_count: 7,
            last_played: Some(1_796_083_200),
        },
    };
    assert_eq!(page.items, [expected]);
    let sent = &requests(&server).await[0];
    let fields = query(sent, "Fields").unwrap();
    assert!(fields.contains("MediaSources"), "{fields}");
    assert_eq!(query(sent, "UserId").as_deref(), Some(USER));
}

#[tokio::test]
async fn missing_facts_are_unknown_instead_of_wrong() {
    let with_stream = |n: u8, container: &str, stream: Value| {
        json!({
            "Id": id(n), "Name": "x", "DateCreated": "0001-01-01T00:00:00.0000000Z",
            "MediaSources": [{ "Container": container, "MediaStreams": [stream] }]
        })
    };
    let stream = |codec: &str, rate: i64, bits: Value, channels: i64| {
        json!({
            "Type": "Audio", "Codec": codec, "SampleRate": rate,
            "BitDepth": bits, "Channels": channels
        })
    };
    let server = answer_everything(page_of(json!([
        with_stream(1, "flac", stream("flac", 0, json!(16), 2)),
        with_stream(2, "flac", stream("flac", 44_100, json!(16), 0)),
        with_stream(3, "mp3", stream("mp3", 44_100, json!(16), 2)),
        with_stream(4, "mov,mp4,m4a,3gp", stream("alac", 44_100, json!(24), 2)),
        with_stream(5, "aiff", stream("pcm_s24be", 48_000, json!(0), 2)),
        { "Id": id(6), "Name": "not probed", "AlbumId": "", "Artists": ["Someone"] },
    ])))
    .await;
    let page = client(&server.uri()).tracks(FIRST_PAGE).await.unwrap();
    let facts: Vec<_> = page
        .items
        .iter()
        .map(|t| {
            let f = t.format.as_ref()?;
            Some((f.codec, f.container.as_str(), f.bits))
        })
        .collect();
    let expected = [
        None,
        None,
        Some((Codec::Mp3, "mp3", None)),
        Some((Codec::Alac, "m4a", Some(24))),
        Some((Codec::Pcm, "aiff", None)),
        None,
    ];
    assert_eq!(facts, expected);
    let last = &page.items[5];
    assert_eq!((last.added_at, last.album_id, last.size), (0, None, None));
    assert_eq!(
        (last.artists[0].id, last.artists[0].name.as_str()),
        (None, "Someone")
    );
}

#[tokio::test]
async fn one_unreadable_item_doesnt_spoil_the_page() {
    let mut odd = flac_track();
    odd["RunTimeTicks"] = json!("three minutes");
    let items = json!([{ "Name": "no id" }, flac_track(), odd]);
    let answer = json!({ "Items": items, "TotalRecordCount": 40 });
    let server = answer_everything(ResponseTemplate::new(200).set_body_json(answer)).await;
    let page = client(&server.uri()).tracks(FIRST_PAGE).await.unwrap();
    assert_eq!((page.items.len(), page.returned, page.total), (1, 3, 40));
}

#[tokio::test]
async fn changes_are_asked_for_by_date() {
    let server = answer_everything(page_of(json!([]))).await;
    let page = Page {
        start: 100,
        limit: 50,
        changed_since: Some(1_766_188_800),
    };
    let client = client(&server.uri());
    client.albums(page).await.unwrap();
    client.artists(page).await.unwrap();
    client.user_data_since(1_766_188_800).await.unwrap();
    let sent = requests(&server).await;
    for request in &sent[..2] {
        let date = query(request, "MinDateLastSaved");
        assert_eq!(date.as_deref(), Some("2025-12-20T00:00:00Z"));
        assert_eq!(query(request, "StartIndex").as_deref(), Some("100"));
    }
    assert_eq!(
        query(&sent[1], "IncludeItemTypes").as_deref(),
        Some("MusicArtist")
    );
    let date = query(&sent[2], "MinDateLastSavedForUser");
    assert_eq!(date.as_deref(), Some("2025-12-20T00:00:00Z"));
}

#[tokio::test]
async fn playlists_and_their_entries() {
    let server = MockServer::start().await;
    Mock::given(path("/Items"))
        .respond_with(page_of(json!([
            {
                "Id": id(1), "Name": "Mix", "MediaType": "Audio",
                "DateLastMediaAdded": "2026-12-29T06:59:40.1080000Z"
            },
            { "Id": id(2), "Name": "Old", "MediaType": "Audio" },
            { "Id": id(3), "Name": "Films", "MediaType": "Video" },
        ])))
        .mount(&server)
        .await;
    Mock::given(path(format!("/Playlists/{}/Items", id(1))))
        .respond_with(page_of(json!([
            { "Id": id(8), "PlaylistItemId": "a" },
            { "Id": id(9), "PlaylistItemId": "b" },
            { "Id": id(8), "PlaylistItemId": "c" },
        ])))
        .mount(&server)
        .await;
    let client = client(&server.uri());
    let playlists = client.playlists().await.unwrap();
    let changed: Vec<_> = playlists.iter().map(|p| (p.id, p.changed_at)).collect();
    assert_eq!(changed, [(id(1), Some(1_798_527_580)), (id(2), None)]);
    let entry = |entry: &str, n| PlaylistEntry {
        entry_id: entry.into(),
        track_id: id(n),
    };
    assert_eq!(
        client.playlist_entries(id(1)).await.unwrap(),
        [entry("a", 8), entry("b", 9), entry("c", 8)]
    );
}

/// Answers request `n` from a list of the ids in `rows(n)`.
async fn id_server(rows: impl Fn(usize) -> Range<usize> + Send + Sync + 'static) -> MockServer {
    let server = MockServer::start().await;
    let asked = AtomicUsize::new(0);
    Mock::given(path("/Items"))
        .respond_with(move |request: &Request| {
            let number = |name| query(request, name).unwrap().parse::<usize>().unwrap();
            let rows = rows(asked.fetch_add(1, Ordering::SeqCst));
            let total = rows.len();
            let page = rows.skip(number("StartIndex")).take(number("Limit"));
            let items: Vec<_> = page.map(|n| json!({ "Id": format!("{n:032x}") })).collect();
            let body = json!({ "Items": items, "TotalRecordCount": total });
            ResponseTemplate::new(200).set_body_json(body)
        })
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn every_id_is_listed_across_pages() {
    let server = id_server(|_| 0..25_000).await;
    let ids = client(&server.uri()).ids("Audio").await.unwrap();
    assert_eq!(ids.len(), 25_000);
    assert_eq!(ids[24_999].to_string(), format!("{:032x}", 24_999));
    assert_eq!(requests(&server).await.len(), 3);
}

#[tokio::test]
async fn a_list_that_shifts_between_pages_is_read_again() {
    // Row 10,000 slips from the second page into the first and is never seen.
    // An addition at the end can make up for the missing row in the total.
    for end in [15_000, 15_001] {
        let server = id_server(move |n| if n == 0 { 0..15_000 } else { 1..end }).await;
        let ids = client(&server.uri()).ids("Audio").await.unwrap();
        assert_eq!(ids.len(), end - 1);
        assert!(ids.contains(&format!("{:032x}", 10_000).parse().unwrap()));
    }
}

#[tokio::test]
async fn a_list_that_grows_at_its_end_can_still_be_read() {
    let server = id_server(|n| 0..15_000 + n).await;
    let ids = client(&server.uri()).ids("Audio").await.unwrap();
    assert!(ids.len() >= 15_000, "{}", ids.len());
}

#[tokio::test]
async fn an_id_counts_even_when_the_rest_of_its_item_cant_be_read() {
    let items = json!([
        { "Id": id(1) }, { "Name": "no id" }, { "Id": id(2), "RunTimeTicks": "three minutes" },
    ]);
    let server = answer_everything(page_of(items)).await;
    let ids = client(&server.uri()).ids("Audio").await.unwrap();
    assert_eq!(ids, [id(1), id(2)]);
}

#[tokio::test]
async fn a_list_that_doesnt_add_up_is_an_error() {
    // Too short, and from a server that didn't count.
    for total in [5, 0] {
        let server = MockServer::start().await;
        Mock::given(path("/Items"))
            .respond_with(move |request: &Request| {
                let first = query(request, "StartIndex").as_deref() == Some("0");
                let items = if first {
                    json!([{ "Id": id(1) }])
                } else {
                    json!([])
                };
                let body = json!({ "Items": items, "TotalRecordCount": total });
                ResponseTemplate::new(200).set_body_json(body)
            })
            .mount(&server)
            .await;
        let result = client(&server.uri()).ids("Audio").await;
        assert!(result.is_err(), "{total}: {result:?}");
    }
}

#[tokio::test]
async fn reads_are_retried_but_changes_are_not() {
    let server = answer_everything(ResponseTemplate::new(503)).await;
    let client = client(&server.uri());
    let error = client.tracks(FIRST_PAGE).await.unwrap_err();
    assert!(error.is_transient(), "{error:?}");
    assert_eq!(requests(&server).await.len(), 4);

    server.reset().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    assert!(client.set_favorite(id(1), true).await.is_err());
    assert!(client.report_started(&playback_report()).await.is_err());
    assert!(client.report_listen(&listen_report()).await.is_err());
    assert!(client.sign_out().await.is_err());
    assert_eq!(requests(&server).await.len(), 4);
}

#[tokio::test]
async fn a_passing_failure_goes_unnoticed_and_a_lasting_one_ends_at_once() {
    let server = MockServer::start().await;
    Mock::given(path("/Items"))
        .respond_with(ResponseTemplate::new(502))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(path("/Items"))
        .respond_with(page_of(json!([flac_track()])))
        .mount(&server)
        .await;
    let client = client(&server.uri());
    assert_eq!(client.tracks(FIRST_PAGE).await.unwrap().items.len(), 1);

    server.reset().await;
    Mock::given(path("/Items"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let result = client.tracks(FIRST_PAGE).await;
    assert!(matches!(result, Err(ServerError::Unauthorized)));
    assert_eq!(requests(&server).await.len(), 1);
}

#[tokio::test]
async fn a_silent_server_counts_as_unreachable() {
    let slow = page_of(json!([])).set_delay(Duration::from_secs(30));
    let server = answer_everything(slow).await;
    let client = client_with_patience(&server.uri(), Duration::from_millis(100));
    let result = client.tracks(FIRST_PAGE).await;
    assert!(matches!(result, Err(ServerError::Unreachable(_))));
}

#[tokio::test]
async fn sign_in_returns_an_account_that_works() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/jellyfin/Users/AuthenticateByName"))
        .and(body_json(json!({ "Username": "listener", "Pw": "secret" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "User": { "Id": USER, "Name": "Listener" },
            "AccessToken": TOKEN,
            "ServerId": "abc",
        })))
        .mount(&server)
        .await;
    // Below a path, as behind a shared proxy, and with a slash too many.
    let url = format!("{}/jellyfin", server.uri());
    let account = Client::sign_in(&format!("{url}/"), "listener", "secret", &credentials())
        .await
        .unwrap();
    assert_eq!(account.server_url, url);
    assert_eq!(account.user_id.to_string(), USER);
    assert_eq!(account.token, TOKEN);
    let client = Client::new(account, credentials()).unwrap();
    assert_eq!(
        client.stream_url(id(1)),
        format!("{url}/Audio/{}/stream?static=true", id(1))
    );

    let sent = &requests(&server).await[0];
    let sent = sent.headers["authorization"].to_str().unwrap();
    assert!(!sent.contains("Token"), "{sent}");
    assert!(
        sent.contains(r#"Device="Simon%E2%80%99s%20%22big%22%20Mac""#),
        "{sent}"
    );
    assert!(sent.contains(r#"DeviceId="device-1""#), "{sent}");
}

#[tokio::test]
async fn a_wrong_password_differs_from_an_ended_sign_in() {
    let server = answer_everything(ResponseTemplate::new(401)).await;
    let result = Client::sign_in(&server.uri(), "a", "b", &credentials()).await;
    assert!(matches!(result, Err(ServerError::BadCredentials)));
    assert_eq!(requests(&server).await.len(), 1);
    // Signing out twice is fine.
    client(&server.uri()).sign_out().await.unwrap();
}

#[tokio::test]
async fn discovery_falls_back_to_http_for_a_bare_address() {
    let server = MockServer::start().await;
    Mock::given(path("/System/Info/Public"))
        .respond_with(public_info())
        .mount(&server)
        .await;
    let bare = server.uri().replace("http://", "");
    for typed in [format!(" {bare}/ "), server.uri()] {
        let (url, info) = Client::discover(&typed, &credentials()).await.unwrap();
        assert_eq!(url, server.uri(), "{typed:?}");
        assert_eq!((info.id.as_str(), info.name.as_str()), ("abc", "Home"));
    }
    // A scheme is taken at its word.
    let secure = format!("https://{bare}");
    let result = Client::discover(&secure, &credentials()).await;
    assert!(matches!(result, Err(ServerError::Unreachable(_))));
}

#[tokio::test]
async fn discovery_says_when_an_address_is_no_use() {
    let server = answer_everything(ResponseTemplate::new(200).set_body_string("<html>")).await;
    let result = Client::discover(&server.uri(), &credentials()).await;
    assert!(
        matches!(result, Err(ServerError::Malformed(_))),
        "{result:?}"
    );
    for bad in ["", "ftp://music.example", "https://me:pw@music.example"] {
        let result = Client::discover(bad, &credentials()).await;
        assert!(
            matches!(result, Err(ServerError::BadAddress(_))),
            "{bad:?}: {result:?}"
        );
    }
}

#[tokio::test]
async fn the_token_never_follows_a_redirect_to_another_host() {
    let other = answer_everything(page_of(json!([]))).await;
    let moved = ResponseTemplate::new(302).insert_header("location", other.uri().as_str());
    let server = answer_everything(moved).await;
    let client = client(&server.uri());
    let error = client.tracks(FIRST_PAGE).await.unwrap_err();
    assert!(
        matches!(error, ServerError::Status { status: 302, .. }),
        "{error:?}"
    );
    client.report_started(&playback_report()).await.unwrap_err();
    assert_eq!(requests(&other).await.len(), 0);
}

#[tokio::test]
async fn a_redirect_on_the_same_server_is_followed() {
    let server = MockServer::start().await;
    Mock::given(path("/Items"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", "/new/Items"))
        .mount(&server)
        .await;
    Mock::given(path("/new/Items"))
        .and(header_exists("authorization"))
        .respond_with(page_of(json!([flac_track()])))
        .mount(&server)
        .await;
    let page = client(&server.uri()).tracks(FIRST_PAGE).await.unwrap();
    assert_eq!(page.items.len(), 1);
}

/// Collects whatever this crate logs, at every level.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl tracing::field::Visit for Log {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        writeln!(self.0.lock(), "{field}={value:?}").unwrap();
    }
}

impl tracing::Subscriber for Log {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        attributes.record(&mut self.clone());
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut self.clone());
    }
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut self.clone());
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn the_token_is_only_ever_in_the_authorization_header() {
    let log = Log::default();
    let _logging = tracing::subscriber::set_default(log.clone());
    // The worst a server could do is to send the token back.
    let echo = ResponseTemplate::new(500).set_body_string(format!("bad token {TOKEN} for you"));
    let server = answer_everything(echo).await;
    let client = client(&server.uri());
    let mut texts = vec![
        format!("{:?}", account("http://x")),
        format!("{:?}", client.account()),
    ];
    let mut failed = |error: ServerError| texts.push(format!("{error} {error:?}"));
    failed(client.tracks(FIRST_PAGE).await.unwrap_err());
    failed(client.ids("Audio").await.unwrap_err());
    failed(client.lyrics(id(1)).await.unwrap_err());
    failed(client.set_favorite(id(1), true).await.unwrap_err());
    failed(client.report_started(&playback_report()).await.unwrap_err());
    let folder = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Handle::current();
    let cache = crate::AudioCache::open(folder.path(), 1000, runtime).unwrap();
    failed(cache.file(&client, id(1)).await.err().unwrap());
    server.reset().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "AccessToken": TOKEN })))
        .mount(&server)
        .await;
    failed(client.tracks(FIRST_PAGE).await.unwrap_err());
    let signed_in = Client::sign_in(&server.uri(), "a", "b", &credentials()).await;
    failed(signed_in.unwrap_err());
    let gone = super::client("http://127.0.0.1:9");
    failed(gone.tracks(FIRST_PAGE).await.unwrap_err());

    texts.push(client.stream_url(id(1)));
    texts.push(client.image_url(id(1), "tag", 300));
    texts.push(String::from_utf8(log.0.lock().clone()).unwrap());
    for text in &texts {
        assert!(!text.contains(TOKEN), "{text}");
    }
    assert!(texts[2].contains("bad token … for you"), "{}", texts[2]);
    for request in requests(&server).await {
        assert!(!request.url.as_str().contains(TOKEN));
    }
    let headers = client.authorization_headers();
    assert_eq!(headers.len(), 1);
    assert!(headers["authorization"].contains(TOKEN));
}

#[tokio::test]
async fn a_token_that_arrives_in_two_pieces_is_cut_too() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (first, second) = TOKEN.split_at(20);
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut [0; 4096]).await.unwrap();
        let head = "HTTP/1.1 400 Bad\r\nContent-Length: 36";
        let start = format!("{head}\r\n\r\nbad {first}");
        stream.write_all(start.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        stream.write_all(second.as_bytes()).await.unwrap();
    });
    let error = client(&url).tracks(FIRST_PAGE).await.unwrap_err();
    assert_eq!(error.to_string(), "the server answered 400: bad …");
}

#[tokio::test]
async fn reports_say_what_was_heard() {
    let server = answer_everything(ResponseTemplate::new(204)).await;
    let client = client(&server.uri());
    client.report_started(&playback_report()).await.unwrap();
    client.report_progress(&playback_report()).await.unwrap();
    client.report_stopped(&playback_report()).await.unwrap();
    client.report_listen(&listen_report()).await.unwrap();
    let sent = requests(&server).await;
    let paths: Vec<_> = sent.iter().map(|r| r.url.path()).collect();
    let wanted = [
        "/Sessions/Playing",
        "/Sessions/Playing/Progress",
        "/Sessions/Playing/Stopped",
        "/Sessions/Playing/Offline",
    ];
    assert_eq!(paths, wanted);
    let live: Value = sent[1].body_json().unwrap();
    assert_eq!(live["ItemId"], json!(id(1)));
    assert_eq!(live["PositionTicks"], 15_000_000);
    assert_eq!(live["IsPaused"], true);
    assert_eq!(live["PlaySessionId"], "s1");
    // The server refuses fields it doesn't know here.
    let listen: Value = sent[3].body_json().unwrap();
    let wanted = json!({
        "ItemId": id(1), "PlaySessionId": "s1",
        "StartedAt": "2023-11-14T22:13:20.123Z", "StoppedAt": "2023-11-14T22:15:00Z",
        "PositionTicks": 990_000_000, "ListenedTicks": 980_000_000,
    });
    assert_eq!(listen, wanted);
}

#[tokio::test]
async fn an_offline_listen_tells_missing_support_from_a_conflict() {
    let server = answer_everything(ResponseTemplate::new(404)).await;
    let client = client(&server.uri());
    let result = client.report_listen(&listen_report()).await;
    assert!(matches!(result, Err(ServerError::NotFound)));
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(409))
        .mount(&server)
        .await;
    let result = client.report_listen(&listen_report()).await;
    assert!(matches!(result, Err(ServerError::Conflict)));
}

/// As behind a hotspot's sign-in page. The change has to be sent again later.
#[tokio::test]
async fn a_web_page_doesnt_count_as_a_change_made() {
    let page = ResponseTemplate::new(200).set_body_raw("<html>", "text/html; charset=utf-8");
    let server = answer_everything(page).await;
    let client = client(&server.uri());
    let results = [
        client.report_listen(&listen_report()).await,
        client.report_stopped(&playback_report()).await,
        client.set_favorite(id(1), true).await.map(drop),
        client.sign_out().await,
    ];
    for result in results {
        assert!(
            result.as_ref().is_err_and(ServerError::is_transient),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn favorites_are_set_and_cleared() {
    let server = MockServer::start().await;
    let route = format!("/UserFavoriteItems/{}", id(1));
    for (verb, favorite) in [("POST", true), ("DELETE", false)] {
        let body = json!({ "IsFavorite": favorite, "PlayCount": 3 });
        Mock::given(method(verb))
            .and(path(&route))
            .and(query_param("UserId", USER))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    let client = client(&server.uri());
    for favorite in [true, false] {
        let user = client.set_favorite(id(1), favorite).await.unwrap();
        assert_eq!((user.favorite, user.play_count), (favorite, 3));
    }
}

#[tokio::test]
async fn lyrics_wait_for_a_lookup_that_is_under_way() {
    let server = MockServer::start().await;
    Mock::given(path(format!("/Audio/{}/Lyrics", id(1))))
        .respond_with(ResponseTemplate::new(404).insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(path(format!("/Audio/{}/Lyrics", id(1))))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Metadata": { "IsSynced": true },
            "Lyrics": [{ "Text": "One", "Start": 45_400_000 }, { "Text": "Two", "Start": null }],
        })))
        .mount(&server)
        .await;
    Mock::given(path(format!("/Audio/{}/Lyrics", id(2))))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    let client = client(&server.uri());
    let line = |start_ms, text: &str| LyricLine {
        start_ms,
        text: text.into(),
    };
    let found = client.lyrics(id(1)).await.unwrap();
    assert_eq!(
        found,
        Some(vec![line(Some(4_540), "One"), line(None, "Two")])
    );
    assert_eq!(client.lyrics(id(2)).await.unwrap(), None);
}

#[tokio::test]
async fn the_servers_clock_comes_from_its_date_header() {
    let date = "Tue, 29 Dec 2026 09:28:40 GMT";
    let server = answer_everything(ResponseTemplate::new(200).insert_header("date", date)).await;
    let time = client(&server.uri()).server_time().await.unwrap();
    assert_eq!(time, 1_798_536_520);
}

#[tokio::test]
async fn a_tracks_picture_is_its_albums() {
    let mut single = flac_track();
    single["AlbumId"] = Value::Null;
    single["ImageTags"] = json!({ "Primary": "own" });
    let server = answer_everything(page_of(json!([flac_track(), single]))).await;
    let client = client("http://music.example");
    let page = super::client(&server.uri())
        .tracks(FIRST_PAGE)
        .await
        .unwrap();
    let urls: Vec<_> = page
        .items
        .iter()
        .map(|t| client.track_image_url(t, 600).unwrap())
        .collect();
    let url = |n, tag: &str| {
        let size = "maxWidth=600&maxHeight=600&quality=90";
        format!(
            "http://music.example/Items/{}/Images/Primary?tag={tag}&{size}",
            id(n)
        )
    };
    assert_eq!(urls, [url(2, "cover"), url(1, "own")]);
}
