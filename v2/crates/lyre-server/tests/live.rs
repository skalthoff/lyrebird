//! Runs against a real server and changes nothing on it:
//!
//! LYREBIRD_E2E_URL=… LYREBIRD_E2E_USER=… LYREBIRD_E2E_PASS=… \
//!     cargo test -p lyre-server --test live -- --ignored --nocapture

use std::io::Read;
use std::time::{Duration, Instant};

use lyre_model::Codec;
use lyre_server::{AudioCache, Client, Credentials, Page, ServerError, Socket, SocketEvent};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and an account"]
async fn sign_in_browse_download_and_sign_out() {
    let setting = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
    let credentials = Credentials {
        device_id: "lyrebird-live-test".into(),
        device_name: "Lyrebird live test".into(),
        version: env!("CARGO_PKG_VERSION").into(),
    };
    let address = setting("LYREBIRD_E2E_URL");
    let (url, info) = Client::discover(&address, &credentials).await.unwrap();
    println!("found {url}, version {}", info.version);
    let (user, password) = (setting("LYREBIRD_E2E_USER"), setting("LYREBIRD_E2E_PASS"));
    let account = Client::sign_in(&url, &user, &password, &credentials)
        .await
        .unwrap();
    let client = Client::new(account, credentials).unwrap();

    // Signs out even when a check fails.
    let checks = tokio::spawn(checks(client.clone())).await;
    client.sign_out().await.unwrap();
    if let Err(failed) = checks {
        std::panic::resume_unwind(failed.into_panic());
    }
    let page = Page {
        limit: 1,
        ..Page::default()
    };
    let after = client.tracks(page).await;
    assert!(matches!(after, Err(ServerError::Unauthorized)), "{after:?}");
}

#[allow(clippy::unwrap_used)]
async fn checks(client: Client) {
    let time = client.server_time().await.unwrap();
    let here = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
    println!("the server's clock is {} s ahead", time - here);

    let mut tracks = Vec::new();
    let mut total = 0;
    for _ in 0..2 {
        let page = Page {
            // The oldest files of a library are often all of one kind.
            start: total / 2 + tracks.len() as u32,
            limit: 200,
            changed_since: None,
        };
        let started = Instant::now();
        let page = client.tracks(page).await.unwrap();
        println!(
            "{} of {} tracks in {:?}",
            page.items.len(),
            page.total,
            started.elapsed()
        );
        assert_eq!(page.returned, 200);
        total = page.total;
        tracks.extend(page.items);
    }
    tracks.sort_by_key(|t| t.id);
    tracks.dedup_by_key(|t| t.id);
    assert!(tracks.len() > 390, "pages overlap: {}", tracks.len());
    let known = tracks.iter().filter(|t| t.format.is_some()).count();
    println!("{known} of {} have a known format", tracks.len());
    assert!(known * 10 > tracks.len() * 9);

    let first = Page {
        limit: 100,
        ..Page::default()
    };
    let albums = client.albums(first).await.unwrap();
    let artists = client.artists(first).await.unwrap();
    println!(
        "{total} tracks, {} albums, {} artists",
        albums.total, artists.total
    );
    assert_eq!((albums.items.len(), artists.items.len()), (100, 100));
    let changed = Page {
        changed_since: Some(time - 7 * 24 * 60 * 60),
        ..first
    };
    let changed = client.tracks(changed).await.unwrap();
    println!("{} tracks changed in a week", changed.total);
    assert!(changed.total < total);

    let ids = client.ids("MusicAlbum").await.unwrap();
    assert_eq!(ids.len(), albums.total as usize);
    let since = client.user_data_since(time - 7 * 24 * 60 * 60).await;
    println!("{} plays and favourites changed", since.unwrap().len());

    let playlists = client.playlists().await.unwrap();
    if let Some(playlist) = playlists.first() {
        let entries = client.playlist_entries(playlist.id).await.unwrap();
        println!(
            "{} playlists; the first has {} songs",
            playlists.len(),
            entries.len()
        );
    }

    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    let socket = Socket::connect(client.clone(), Box::new(move |e| drop(sender.send(e))));
    let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await;
    assert_eq!(event.unwrap(), Some(SocketEvent::Connected));
    drop(socket);

    let small = |size: Option<u64>| size.is_some_and(|s| s < 40_000_000);
    let track = tracks
        .iter()
        .filter(|t| t.format.as_ref().is_some_and(|f| f.codec == Codec::Flac))
        .find(|t| small(t.size))
        .unwrap();
    let folder = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Handle::current();
    let cache = AudioCache::open(folder.path(), 1 << 30, runtime.clone()).unwrap();
    let started = Instant::now();
    let mut file = cache.file(&client, track.id).await.unwrap();
    println!("the file opened after {:?}", started.elapsed());
    let bytes = tokio::task::spawn_blocking(move || {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map(|_| bytes)
    });
    let bytes = bytes.await.unwrap().unwrap();
    println!("{} bytes of FLAC in {:?}", bytes.len(), started.elapsed());
    assert_eq!(Some(bytes.len() as u64), track.size);
    assert_eq!(&bytes[..4], b"fLaC");
    assert!(cache.contains(track.id));

    let mut request = reqwest::Client::new().get(client.stream_url(track.id));
    for (name, value) in client.authorization_headers() {
        request = request.header(name, value);
    }
    let direct = request.send().await.unwrap().bytes().await.unwrap();
    assert!(direct == bytes, "the cache and a plain download differ");
}
