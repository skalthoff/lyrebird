use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::runtime::Handle;

use super::files::{Act, FileServer, content};
use super::{client, eventually, id};
use crate::cache::Tuning;
use crate::{AudioCache, RemoteFile, ServerError};

const SIZE: usize = 300_000;
const PLENTY: u64 = 1 << 30;

fn cache(folder: &Path, max_bytes: u64) -> Arc<AudioCache> {
    cache_with_patience(folder, max_bytes, Duration::from_secs(20))
}

fn cache_with_patience(folder: &Path, max_bytes: u64, stall: Duration) -> Arc<AudioCache> {
    let tuning = Tuning {
        stall,
        backoff: Duration::from_millis(5),
        retries: 3,
        near: 10_000,
    };
    AudioCache::with_tuning(folder, max_bytes, Handle::current(), tuning).unwrap()
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.unwrap()
}

/// Reads from `at` and hands the file back, still open.
async fn read_from(
    mut file: RemoteFile,
    at: u64,
    len: usize,
) -> (RemoteFile, std::io::Result<Vec<u8>>) {
    blocking(move || {
        let mut bytes = vec![0; len];
        let result = file
            .seek(SeekFrom::Start(at))
            .and_then(|_| file.read_exact(&mut bytes));
        (file, result.map(|()| bytes))
    })
    .await
}

async fn read_all(file: RemoteFile) -> std::io::Result<Vec<u8>> {
    let len = file.len() as usize;
    let (_file, result) = read_from(file, 0, len).await;
    result
}

fn has_record(folder: &Path) -> bool {
    let files = std::fs::read_dir(folder).unwrap();
    files
        .flatten()
        .any(|f| f.path().extension().is_some_and(|e| e == "json"))
}

fn files_in(folder: &Path) -> usize {
    std::fs::read_dir(folder).unwrap().count()
}

#[test]
fn a_remote_file_can_move_to_the_worker_thread() {
    fn media_source<T: Read + Seek + Send + Sync + 'static>() {}
    media_source::<RemoteFile>();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_whole_file_comes_from_the_server_once() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 1);
    let server = FileServer::start(bytes.clone(), &[]).await;
    let client = client(&server.url);
    {
        let cache = cache(folder.path(), PLENTY);
        assert!(!cache.contains(id(1)));
        let file = cache.file(&client, id(1)).await.unwrap();
        assert_eq!(file.len(), SIZE as u64);
        assert_eq!(read_all(file).await.unwrap(), bytes);
        assert!(cache.contains(id(1)));
        assert_eq!(cache.used_bytes(), SIZE as u64);
        eventually("the record is written", || has_record(folder.path())).await;
    }
    let cache = cache(folder.path(), PLENTY);
    assert!(cache.contains(id(1)));
    let file = cache.file(&client, id(1)).await.unwrap();
    assert_eq!(read_all(file).await.unwrap(), bytes);
    let seen = server.seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].accept_encoding, "identity");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_connection_is_resumed_where_it_broke() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 2);
    let script = [
        Act::DropAfter(100_000),
        Act::Fail(503),
        Act::DropAfter(50_000),
    ];
    let server = FileServer::start(bytes.clone(), &script).await;
    let cache = cache(folder.path(), PLENTY);
    let file = cache.file(&client(&server.url), id(1)).await.unwrap();
    assert_eq!(read_all(file).await.unwrap(), bytes);
    let end = SIZE as u64;
    let wanted = [
        None,
        Some(100_000..end),
        Some(100_000..end),
        Some(150_000..end),
    ];
    assert_eq!(server.ranges(), wanted);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_connection_is_replaced() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 3);
    let server = FileServer::start(bytes.clone(), &[Act::StallAfter(80_000)]).await;
    let cache = cache_with_patience(folder.path(), PLENTY, Duration::from_millis(300));
    let file = cache.file(&client(&server.url), id(1)).await.unwrap();
    assert_eq!(read_all(file).await.unwrap(), bytes);
    assert_eq!(server.ranges(), [None, Some(80_000..SIZE as u64)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_ignores_ranges_still_gives_the_whole_file() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 4);
    let script = [
        Act::DropAfter(100_000),
        Act::IgnoreRangeAndDropAfter(200_000),
    ];
    let server = FileServer::start(bytes.clone(), &script).await;
    server.always(Act::IgnoreRange);
    let cache = cache(folder.path(), PLENTY);
    let file = cache.file(&client(&server.url), id(1)).await.unwrap();
    // Far ahead, where only a server that knows ranges could start.
    let (file, tail) = read_from(file, 290_000, 10_000).await;
    assert_eq!(tail.unwrap(), bytes[290_000..]);
    assert_eq!(read_all(file).await.unwrap(), bytes);
    // One of them may be a request the seek overtook.
    assert!(server.seen().len() <= 4, "{:?}", server.ranges());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_seek_far_ahead_is_served_first_and_the_gap_is_filled_later() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 5);
    let server = FileServer::start(bytes.clone(), &[Act::StallAfter(20_000)]).await;
    let cache = cache(folder.path(), PLENTY);
    let file = cache.file(&client(&server.url), id(1)).await.unwrap();
    eventually("the first part is here", || cache.used_bytes() == 20_000).await;
    let started = Instant::now();
    let (file, middle) = read_from(file, 200_000, 1_000).await;
    assert_eq!(middle.unwrap(), bytes[200_000..201_000]);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "it sat out the stall"
    );
    eventually("the file is whole", || cache.contains(id(1))).await;
    let end = SIZE as u64;
    let wanted = [None, Some(200_000..end), Some(20_000..200_000)];
    assert_eq!(server.ranges(), wanted);
    assert_eq!(read_all(file).await.unwrap(), bytes);
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_seek_and_a_drop_the_rest_comes_before_the_gap() {
    let folder = tempfile::tempdir().unwrap();
    let script = [Act::StallAfter(20_000), Act::DropAfter(30_000)];
    let server = FileServer::start(content(SIZE, 27), &script).await;
    let cache = cache(folder.path(), PLENTY);
    let file = cache.file(&client(&server.url), id(1)).await.unwrap();
    eventually("the first part is here", || cache.used_bytes() == 20_000).await;
    let (_file, middle) = read_from(file, 200_000, 1_000).await;
    middle.unwrap();
    eventually("the file is whole", || cache.contains(id(1))).await;
    let end = SIZE as u64;
    let wanted = [
        None,
        Some(200_000..end),
        Some(230_000..end),
        Some(20_000..200_000),
    ];
    assert_eq!(server.ranges(), wanted);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_seek_just_ahead_waits_for_the_running_download() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 6);
    let server = FileServer::start(bytes.clone(), &[]).await;
    let cache = cache(folder.path(), PLENTY);
    let file = cache.file(&client(&server.url), id(1)).await.unwrap();
    let (_file, part) = read_from(file, 9_000, 1_000).await;
    assert_eq!(part.unwrap(), bytes[9_000..10_000]);
    eventually("the file is whole", || cache.contains(id(1))).await;
    assert_eq!(server.ranges(), [None]);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_readers_share_one_download() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 7);
    let server = FileServer::start(bytes.clone(), &[]).await;
    let cache = cache(folder.path(), PLENTY);
    let client = client(&server.url);
    let (one, two) = tokio::join!(cache.file(&client, id(1)), cache.file(&client, id(1)));
    let (one, two) = tokio::join!(read_all(one.unwrap()), read_all(two.unwrap()));
    assert_eq!(one.unwrap(), bytes);
    assert_eq!(two.unwrap(), bytes);
    assert_eq!(server.seen().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_readers_far_apart_both_get_there() {
    let folder = tempfile::tempdir().unwrap();
    let size = 3_000_000;
    let bytes = content(size, 8);
    let server = FileServer::start(bytes.clone(), &[]).await;
    server.always(Act::Slow);
    let cache = cache(folder.path(), PLENTY);
    let client = client(&server.url);
    let one = cache.file(&client, id(1)).await.unwrap();
    let two = cache.file(&client, id(1)).await.unwrap();
    let half = size / 2;
    let (one, two) = tokio::join!(read_from(one, 0, half), read_from(two, half as u64, half));
    assert_eq!(one.1.unwrap(), bytes[..half]);
    assert_eq!(two.1.unwrap(), bytes[half..]);
    // Not a new request for every few bytes.
    assert!(server.seen().len() < 20, "{:?}", server.ranges());
}

/// As when a track that hangs is started again.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_for_a_reader_that_left_holds_nobody_up() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 31);
    let script = [Act::StallAfter(20_000), Act::Late(8_000)];
    let server = FileServer::start(bytes.clone(), &script).await;
    let cache = cache(folder.path(), PLENTY);
    let client = client(&server.url);
    let one = cache.file(&client, id(1)).await.unwrap();
    let two = cache.file(&client, id(1)).await.unwrap();
    let canceller = one.canceller();
    let one = tokio::spawn(read_from(one, 100_000, 10));
    eventually("the first seek was asked for", || server.seen().len() == 2).await;
    let started = Instant::now();
    let two = tokio::spawn(read_from(two, 200_000, 10));
    canceller.cancel();
    drop(one.await.unwrap());
    let (_two, part) = two.await.unwrap();
    assert_eq!(part.unwrap(), bytes[200_000..200_010]);
    assert!(started.elapsed() < Duration::from_secs(5), "it was held up");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_partial_download_goes_on_after_a_restart() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 9);
    let server = FileServer::start(bytes.clone(), &[Act::StallAfter(120_000)]).await;
    let client = client(&server.url);
    {
        let cache = cache(folder.path(), PLENTY);
        let file = cache.file(&client, id(1)).await.unwrap();
        let (file, _) = read_from(file, 0, 120_000).await;
        drop(file);
        eventually("the record is written", || has_record(folder.path())).await;
    }
    let cache = cache(folder.path(), PLENTY);
    assert!(!cache.contains(id(1)));
    assert_eq!(cache.used_bytes(), 120_000);
    let file = cache.file(&client, id(1)).await.unwrap();
    assert_eq!(read_all(file).await.unwrap(), bytes);
    assert_eq!(server.ranges(), [None, Some(120_000..SIZE as u64)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_partial_download_of_a_changed_file_starts_over() {
    // The same size with another date, and the same date with another size.
    let same_date = "Mon, 23 Feb 1998 19:43:10 GMT";
    let new_date = "Tue, 24 Feb 1998 19:43:10 GMT";
    for (new_size, date) in [(SIZE, new_date), (SIZE + 5, same_date), (90_000, same_date)] {
        let folder = tempfile::tempdir().unwrap();
        let server = FileServer::start(content(SIZE, 10), &[Act::StallAfter(120_000)]).await;
        let client = client(&server.url);
        let before = cache(folder.path(), PLENTY);
        let file = before.file(&client, id(1)).await.unwrap();
        drop(read_from(file, 0, 120_000).await);
        eventually("the record is written", || has_record(folder.path())).await;
        let cache = cache(folder.path(), PLENTY);
        assert_eq!(cache.used_bytes(), 120_000);
        let new = content(new_size, 11);
        server.replace(new.clone(), date);
        let file = cache.file(&client, id(1)).await.unwrap();
        assert_eq!(file.len(), new_size as u64);
        assert_eq!(read_all(file).await.unwrap(), new, "{new_size} {date}");
        eventually("only the new file is left", || files_in(folder.path()) == 2).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_changes_while_it_plays_is_never_mixed() {
    let folder = tempfile::tempdir().unwrap();
    let old = content(SIZE, 12);
    let server = FileServer::start(old.clone(), &[Act::StallAfter(100_000)]).await;
    let client = client(&server.url);
    let cache = cache_with_patience(folder.path(), PLENTY, Duration::from_secs(1));
    let file = cache.file(&client, id(1)).await.unwrap();
    let (file, start) = read_from(file, 0, 100_000).await;
    assert_eq!(start.unwrap(), old[..100_000]);
    let new = content(SIZE, 13);
    server.replace(new.clone(), "Tue, 24 Feb 1998 19:43:10 GMT");
    let (file, rest) = read_from(file, 50_000, 60_000).await;
    let error = rest.unwrap_err();
    let cause = error.get_ref().unwrap().downcast_ref::<ServerError>();
    assert!(matches!(cause, Some(ServerError::Conflict)), "{error:?}");
    let (_file, start) = read_from(file, 0, 100_000).await;
    assert_eq!(start.unwrap(), old[..100_000]);
    let file = cache.file(&client, id(1)).await.unwrap();
    assert_eq!(read_all(file).await.unwrap(), new);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_ends_a_blocked_read_and_every_later_one() {
    let folder = tempfile::tempdir().unwrap();
    let server = FileServer::start(content(SIZE, 14), &[Act::StallAfter(1_000)]).await;
    let cache = cache(folder.path(), PLENTY);
    let client = client(&server.url);
    let file = cache.file(&client, id(1)).await.unwrap();
    let other = cache.file(&client, id(1)).await.unwrap();
    let canceller = file.canceller();
    let started = Instant::now();
    let reader = tokio::spawn(read_from(file, 0, 2_000));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!reader.is_finished());
    canceller.cancel();
    let (mut file, result) = reader.await.unwrap();
    let kind = result.unwrap_err().kind();
    assert_ne!(kind, ErrorKind::Interrupted, "callers would read again");
    file.seek(SeekFrom::Start(0)).unwrap();
    assert!(file.read(&mut [0; 10]).is_err());
    assert!(started.elapsed() < Duration::from_secs(5));
    // The other reader is not affected.
    let (_other, start) = read_from(other, 0, 1_000).await;
    start.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_arrived_plays_on_and_a_later_read_tries_again() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 15);
    let server = FileServer::start(bytes.clone(), &[Act::DropAfter(100_000)]).await;
    server.always(Act::Fail(503));
    let cache = cache(folder.path(), PLENTY);
    let file = cache.file(&client(&server.url), id(1)).await.unwrap();
    let (file, start) = read_from(file, 0, 100_000).await;
    assert_eq!(start.unwrap(), bytes[..100_000]);
    let (file, rest) = read_from(file, 100_000, 1_000).await;
    assert!(rest.is_err());
    server.always(Act::Serve);
    assert_eq!(read_all(file).await.unwrap(), bytes);
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_without_a_body_are_not_asked_for_forever() {
    let folder = tempfile::tempdir().unwrap();
    let server = FileServer::start(content(SIZE, 26), &[Act::DropAfter(100_000)]).await;
    server.always(Act::Empty);
    let cache = cache(folder.path(), PLENTY);
    let file = cache.file(&client(&server.url), id(1)).await.unwrap();
    assert!(read_all(file).await.is_err());
    assert!(server.seen().len() < 12, "{}", server.seen().len());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_track_is_reported_without_retries() {
    let folder = tempfile::tempdir().unwrap();
    let server = FileServer::start(Vec::new(), &[Act::Fail(404)]).await;
    let cache = cache(folder.path(), PLENTY);
    let result = cache.file(&client(&server.url), id(1)).await;
    assert!(matches!(result, Err(ServerError::NotFound)));
    assert_eq!(server.seen().len(), 1);
    assert_eq!(files_in(folder.path()), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_last_reader_stops_the_download() {
    let folder = tempfile::tempdir().unwrap();
    let server = FileServer::start(content(SIZE, 16), &[Act::StallAfter(50_000)]).await;
    let cache = cache_with_patience(folder.path(), PLENTY, Duration::from_secs(1));
    let file = cache.file(&client(&server.url), id(1)).await.unwrap();
    drop(read_from(file, 0, 50_000).await);
    // Long enough for a download that went on to have given up on the stall.
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert_eq!(server.seen().len(), 1);
    assert_eq!(cache.used_bytes(), 50_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_least_recently_played_goes_first() {
    let folder = tempfile::tempdir().unwrap();
    let server = FileServer::start(content(1_000, 17), &[]).await;
    let client = client(&server.url);
    let play = async |cache: &Arc<AudioCache>, n| {
        let file = cache.file(&client, id(n)).await.unwrap();
        read_all(file).await.unwrap();
        // Dates of files are what the order survives a restart by.
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    {
        let cache = cache(folder.path(), 3_000);
        for n in [1, 2, 3, 1] {
            play(&cache, n).await;
        }
        eventually("all is written", || files_in(folder.path()) == 6).await;
    }
    let cache = cache(folder.path(), 3_000);
    play(&cache, 4).await;
    assert_eq!(
        [1, 2, 3, 4].map(|n| cache.contains(id(n))),
        [true, false, true, true]
    );
    assert_eq!(cache.used_bytes(), 3_000);
    eventually("files are gone too", || files_in(folder.path()) == 6).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_download_doesnt_count_as_played_later() {
    let folder = tempfile::tempdir().unwrap();
    let server = FileServer::start(content(1_000, 25), &[Act::StallAfter(500)]).await;
    let client = client(&server.url);
    {
        let cache = cache_with_patience(folder.path(), 2_000, Duration::from_millis(500));
        let slow = cache.file(&client, id(1)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        read_all(cache.file(&client, id(2)).await.unwrap())
            .await
            .unwrap();
        read_all(slow).await.unwrap();
        eventually("all is written", || files_in(folder.path()) == 4).await;
    }
    let cache = cache(folder.path(), 2_000);
    read_all(cache.file(&client, id(3)).await.unwrap())
        .await
        .unwrap();
    assert_eq!(
        [1, 2, 3].map(|n| cache.contains(id(n))),
        [false, true, true]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_in_use_outlives_the_budget_and_clear() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 18);
    let server = FileServer::start(bytes.clone(), &[]).await;
    let client = client(&server.url);
    let cache = cache(folder.path(), 1_000);
    let one = cache.file(&client, id(1)).await.unwrap();
    let two = cache.file(&client, id(2)).await.unwrap();
    cache.clear().unwrap();
    let again = cache.file(&client, id(1)).await.unwrap();
    for file in [one, two, again] {
        assert_eq!(read_all(file).await.unwrap(), bytes);
    }
    assert_eq!(server.seen().len(), 2, "a file was fetched twice");
    // Neither fits the budget once nobody needs it.
    eventually("both are gone", || files_in(folder.path()) == 0).await;
    assert_eq!(cache.used_bytes(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn clear_empties_the_folder() {
    let folder = tempfile::tempdir().unwrap();
    let server = FileServer::start(content(1_000, 19), &[]).await;
    let client = client(&server.url);
    let cache = cache(folder.path(), PLENTY);
    let file = cache.file(&client, id(1)).await.unwrap();
    read_all(file).await.unwrap();
    eventually("the record is written", || has_record(folder.path())).await;
    eventually("the download has let go", || {
        cache.clear().unwrap();
        cache.used_bytes() == 0
    })
    .await;
    assert!(!cache.contains(id(1)));
    assert_eq!(files_in(folder.path()), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_file_can_be_read_to_its_end() {
    let folder = tempfile::tempdir().unwrap();
    let old = content(SIZE, 20);
    let server = FileServer::start(old.clone(), &[]).await;
    let client = client(&server.url);
    let cache = cache(folder.path(), PLENTY);
    let playing = cache.file(&client, id(1)).await.unwrap();
    eventually("the file is whole", || cache.contains(id(1))).await;
    cache.remove(id(1));
    let new = content(SIZE, 21);
    server.replace(new.clone(), "Tue, 24 Feb 1998 19:43:10 GMT");
    let next = cache.file(&client, id(1)).await.unwrap();
    assert_eq!(read_all(next).await.unwrap(), new);
    assert_eq!(read_all(playing).await.unwrap(), old);
    // The old reader's end must not take the new file with it.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(cache.contains(id(1)));
}

#[tokio::test(flavor = "multi_thread")]
async fn damaged_leftovers_are_cleaned_up() {
    let outside = tempfile::tempdir().unwrap();
    let folder = outside.path().join("audio");
    std::fs::create_dir(&folder).unwrap();
    let write = |name: &str, text: &str| std::fs::write(folder.join(name), text).unwrap();
    let record = |n: u8, data: &str, present: &str| {
        let text =
            format!(r#"{{"data":"{data}","size":100,"last_modified":null,"present":{present}}}"#);
        write(&format!("{}.json", id(n)), &text);
    };
    let ten = "0123456789";
    // Claims more than the data file holds.
    write("short.audio", ten);
    record(1, "short.audio", "[[0,50]]");
    // Out of order.
    write("odd.audio", ten);
    record(2, "odd.audio", "[[5,9],[0,3]]");
    write("../elsewhere.audio", ten);
    record(3, "../elsewhere.audio", "[[0,5]]");
    record(4, "gone.audio", "[[0,5]]");
    write("orphan.audio", ten);
    write(&format!("{}.tmp", id(5)), "{");
    write(&format!("{}.json", id(6)), "{");
    // This one is fine.
    write("good.audio", ten);
    record(7, "good.audio", "[[0,3],[5,10]]");
    write("notes.txt", "someone else's");
    let cache = cache(&folder, PLENTY);
    assert_eq!(cache.used_bytes(), 8);
    assert_eq!(files_in(&folder), 3);
    assert!(outside.path().join("elsewhere.audio").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_vanished_are_fetched_again() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 22);
    let server = FileServer::start(bytes.clone(), &[]).await;
    let client = client(&server.url);
    let inner = folder.path().join("audio");
    let cache = cache(&inner, PLENTY);
    read_all(cache.file(&client, id(1)).await.unwrap())
        .await
        .unwrap();
    eventually("the record is written", || has_record(&inner)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    std::fs::remove_dir_all(&inner).unwrap();
    assert!(!cache.contains(id(1)));
    let file = cache.file(&client, id(1)).await.unwrap();
    assert_eq!(read_all(file).await.unwrap(), bytes);
}

/// Writing to /dev/full fails the way a full disk does.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_full_disk_is_reported_as_one() {
    let folder = tempfile::tempdir().unwrap();
    let server = FileServer::start(content(100, 23), &[]).await;
    std::os::unix::fs::symlink("/dev/full", folder.path().join("full.audio")).unwrap();
    let record = format!(
        r#"{{"data":"full.audio","size":100,"last_modified":"{}","present":[]}}"#,
        "Mon, 23 Feb 1998 19:43:10 GMT"
    );
    std::fs::write(folder.path().join(format!("{}.json", id(1))), record).unwrap();
    let cache = cache(folder.path(), PLENTY);
    let file = cache.file(&client(&server.url), id(1)).await.unwrap();
    let error = read_all(file).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::StorageFull);
    assert_eq!(error.to_string(), "the disk is full");
    // One for the download that failed before the read, and one for the read.
    assert!(
        server.seen().len() <= 2,
        "it was retried like a network error"
    );
}

/// The engine's thread may still be reading when the app shuts down.
#[test]
fn readers_are_freed_when_the_runtime_ends() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let folder = tempfile::tempdir().unwrap();
    let mut file = runtime.block_on(async {
        let server = FileServer::start(content(SIZE, 24), &[Act::StallAfter(1_000)]).await;
        let cache = AudioCache::open(folder.path(), PLENTY, Handle::current()).unwrap();
        cache.file(&client(&server.url), id(1)).await.unwrap()
    });
    let reader = std::thread::spawn(move || {
        let blocked = file.read_exact(&mut [0; 2_000]).is_err();
        let later = file.seek(SeekFrom::Start(200_000)).is_ok() && file.read(&mut [0; 10]).is_err();
        (blocked, later)
    });
    std::thread::sleep(Duration::from_millis(100));
    drop(runtime);
    assert_eq!(reader.join().unwrap(), (true, true));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_being_opened_is_in_use() {
    let folder = tempfile::tempdir().unwrap();
    let bytes = content(SIZE, 28);
    let script = [Act::StallAfter(120_000), Act::Late(300)];
    let server = FileServer::start(bytes.clone(), &script).await;
    let client = client(&server.url);
    let cache = cache(folder.path(), SIZE as u64 + 50_000);
    drop(read_from(cache.file(&client, id(1)).await.unwrap(), 0, 120_000).await);
    eventually("the record is written", || has_record(folder.path())).await;
    let opening = tokio::spawn({
        let (cache, client) = (cache.clone(), client.clone());
        async move { cache.file(&client, id(1)).await }
    });
    eventually("the server was asked", || server.seen().len() == 2).await;
    // Needs the room that the first one's part takes.
    let other = cache.file(&client, id(2)).await.unwrap();
    let file = opening.await.unwrap().unwrap();
    assert_eq!(read_all(other).await.unwrap(), bytes);
    let (_file, all) = read_from(file, 0, SIZE).await;
    assert_eq!(all.unwrap(), bytes);
    assert!(cache.contains(id(1)), "it was removed while it was opened");
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_removed_for_a_download_that_cant_go_on() {
    let folder = tempfile::tempdir().unwrap();
    let server = FileServer::start(content(SIZE, 30), &[Act::StallAfter(120_000)]).await;
    let client = client(&server.url);
    let cache = cache(folder.path(), SIZE as u64 + 150_000);
    drop(read_from(cache.file(&client, id(1)).await.unwrap(), 0, 120_000).await);
    eventually("the record is written", || has_record(folder.path())).await;
    let whole = cache.file(&client, id(2)).await.unwrap();
    read_all(whole).await.unwrap();
    server.always(Act::Fail(503));
    assert!(cache.file(&client, id(1)).await.is_err());
    assert!(cache.contains(id(2)));
    assert_eq!(cache.used_bytes(), SIZE as u64 + 120_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_only_count_when_they_are_in_a_row() {
    let folder = tempfile::tempdir().unwrap();
    let fail = Act::Fail(503);
    let script = [Act::StallAfter(20_000), fail, fail, fail, Act::Serve, fail];
    let server = FileServer::start(content(SIZE, 29), &script).await;
    let cache = cache(folder.path(), PLENTY);
    let file = cache.file(&client(&server.url), id(1)).await.unwrap();
    eventually("the first part is here", || cache.used_bytes() == 20_000).await;
    let (_file, tail) = read_from(file, 200_000, 100_000).await;
    tail.unwrap();
    eventually("the gap is filled", || cache.contains(id(1))).await;
}
