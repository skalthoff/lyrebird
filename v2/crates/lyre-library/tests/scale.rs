//! The speed the app is built around, on a library the size of the real one.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::{Synthetic, artist_id, import, open, synthetic};
use lyre_library::{Filter, Kind, Library, Query, Sort};

const SORTS: [Sort; 6] = [
    Sort::Name,
    Sort::Artist,
    Sort::Year,
    Sort::Added,
    Sort::PlayCount,
    Sort::LastPlayed,
];

const FIRST_PAGE: Duration = Duration::from_millis(10);
const FAR_PAGE: Duration = Duration::from_millis(30);
const SEARCH: Duration = Duration::from_millis(30);
const IMPORT: Duration = Duration::from_secs(30);

/// The best of five runs, because the machine does other things too, or of up
/// to a hundred on a machine too busy to stay below `limit` once in five.
fn best(limit: Duration, mut call: impl FnMut()) -> Duration {
    let mut best = Duration::MAX;
    for run in 0..100 {
        if run >= 5 && best < limit {
            break;
        }
        let start = Instant::now();
        call();
        best = best.min(start.elapsed());
    }
    best
}

fn filters() -> Vec<(&'static str, Filter)> {
    let all = Filter::default();
    vec![
        ("all", all.clone()),
        (
            "favourites",
            Filter {
                favorites: true,
                ..all.clone()
            },
        ),
        (
            "lossless",
            Filter {
                lossless: true,
                ..all.clone()
            },
        ),
        (
            "hi-res",
            Filter {
                hi_res: true,
                ..all.clone()
            },
        ),
        (
            "rare year",
            Filter {
                years: Some((1955, 1957)),
                ..all.clone()
            },
        ),
        (
            "large genre",
            Filter {
                genre: Some("Genre 0".into()),
                ..all.clone()
            },
        ),
        (
            "small genre",
            Filter {
                genre: Some("genre 240".into()),
                ..all.clone()
            },
        ),
        (
            "one artist",
            Filter {
                artist: Some(artist_id("Sigur Rós")),
                ..all.clone()
            },
        ),
        (
            "compilations",
            Filter {
                artist: Some(artist_id("Various Artists")),
                ..all.clone()
            },
        ),
        (
            "genre, years, hi-res, favourites",
            Filter {
                favorites: true,
                genre: Some("Genre 1".into()),
                years: Some((1990, 2010)),
                hi_res: true,
                ..all
            },
        ),
    ]
}

const SEARCHES: [&str; 14] = [
    "a",
    "th",
    "the",
    "love",
    "the b",
    "a b c",
    "t t l",
    "love you",
    "sigur",
    "sigur ros lo",
    "acdc",
    "moon river genre",
    "night of the",
    "zzzz",
];

fn measure(library: &Library, scale: &str) {
    let mut worst_first = (Duration::ZERO, String::new());
    let mut worst_far = worst_first.clone();
    let mut worst_count = worst_first.clone();
    for kind in [Kind::Track, Kind::Album, Kind::Artist] {
        for (name, filter) in filters() {
            let count = library.count(kind, &filter).unwrap();
            let time = best(Duration::MAX, || drop(library.count(kind, &filter)));
            worst_count = worst_count.max((time, format!("{kind:?} {name}")));
            for sort in SORTS {
                for descending in [false, true] {
                    let query = Query {
                        sort,
                        descending,
                        filter: filter.clone(),
                    };
                    let page = |offset| match kind {
                        Kind::Track => library.tracks(&query, offset, 100).unwrap().len(),
                        Kind::Album => library.albums(&query, offset, 100).unwrap().len(),
                        _ => library.artists(&query, offset, 100).unwrap().len(),
                    };
                    let far = count.saturating_sub(100);
                    assert_eq!(page(far) as u64, count - far, "{kind:?} {name} {sort:?}");
                    let label = format!("{kind:?} {name}, {sort:?} {descending}");
                    let first = best(FIRST_PAGE, || _ = page(0));
                    assert!(first < FIRST_PAGE, "first page: {label} {first:?}");
                    worst_first = worst_first.max((first, label.clone()));
                    let last = best(FAR_PAGE, || _ = page(far));
                    assert!(last < FAR_PAGE, "far page: {label} {last:?}");
                    worst_far = worst_far.max((last, label));
                }
            }
        }
    }
    let mut worst_search = (Duration::ZERO, String::new());
    for text in SEARCHES {
        let time = best(SEARCH, || drop(library.search(text, 50).unwrap()));
        assert!(time < SEARCH, "search: {text} {time:?}");
        worst_search = worst_search.max((time, text.into()));
    }
    let everything = Filter::default();
    let sections = best(Duration::MAX, || {
        drop(library.sections(Kind::Track, &everything).unwrap());
    });
    let genres = best(Duration::MAX, || drop(library.genres().unwrap()));
    let ids = best(Duration::MAX, || {
        let query = Query {
            sort: Sort::Artist,
            descending: false,
            filter: everything.clone(),
        };
        drop(library.track_ids(&query).unwrap());
    });

    println!("{scale}: slowest first page {worst_first:?}");
    println!("{scale}: slowest far page {worst_far:?}");
    println!("{scale}: slowest count {worst_count:?}");
    println!("{scale}: slowest search {worst_search:?}");
    println!("{scale}: sections {sections:?}, genres {genres:?}, all track ids {ids:?}");
}

fn run(from: &Synthetic, scale: &str) {
    let (folder, library) = open();
    let start = Instant::now();
    import(&library, from, 1000);
    let took = start.elapsed();
    let size = std::fs::metadata(folder.path().join("library.db"))
        .unwrap()
        .len();
    println!("{scale}: import {took:?}, {} MB", size / 1_000_000);

    let start = Instant::now();
    import(&library, from, 1000);
    println!("{scale}: the same import again {:?}", start.elapsed());

    measure(&library, scale);
    assert!(took < IMPORT, "import: {took:?}");
}

#[test]
fn a_medium_library_meets_the_targets_without_optimisation() {
    run(&synthetic(20_000, 2_500, 1_500), "20,000 tracks");
}

/// `cargo test --release -p lyre-library --test scale -- --ignored --nocapture`
#[test]
#[ignore = "slow, and only means something in release mode"]
fn the_full_library_meets_the_targets() {
    run(&synthetic(160_000, 20_000, 6_000), "160,000 tracks");
}
