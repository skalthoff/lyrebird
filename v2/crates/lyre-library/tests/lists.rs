//! What is in a list, and in which order.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::{BTreeSet, HashSet};

use common::*;
use lyre_library::{Batch, Filter, Kind, Library, Query, Section, Sort};
use lyre_model::{Album, Artist, ItemId, Track, UserData};

fn sorted(library: &Library, sort: Sort, descending: bool) -> Vec<String> {
    let query = Query {
        descending,
        ..by(sort)
    };
    let tracks = library.tracks(&query, 0, 100).unwrap();
    tracks.into_iter().map(|t| t.title).collect()
}

#[test]
fn artist_order_keeps_albums_whole_in_both_directions() {
    let (_folder, library) = open();
    let on = |n, title: &str, artist: &str, album: u64, year, disc, number| Track {
        album_id: Some(album_id(album)),
        album: format!("Album {album}"),
        year: Some(year),
        disc: Some(disc),
        number: Some(number),
        added_at: 1_700_000_000,
        ..track(n, title, artist)
    };
    let guest = Track {
        artists: vec![credit("Aaliyah")],
        ..on(5, "zeta 1999, 1-2", "Zeta", 2, 1999, 1, 2)
    };
    let tracks = vec![
        on(1, "zeta 1999, 2-1", "Zeta", 2, 1999, 2, 1),
        on(2, "beta 2001, 1-1", "The Beta", 3, 2001, 1, 1),
        on(3, "zeta 1999, 1-10", "Zeta", 2, 1999, 1, 10),
        on(4, "beta 1980 (tagged 2010)", "The Beta", 10, 2010, 1, 1),
        guest,
        on(6, "beta 2001, 1-2", "The Beta", 3, 2001, 1, 2),
    ];
    let albums = vec![Album {
        year: Some(1980),
        ..album(10, "Album 10", "The Beta")
    }];
    library.apply(&of_tracks(tracks)).unwrap();
    library
        .apply(&Batch {
            albums,
            ..Batch::default()
        })
        .unwrap();
    let beta = [
        "beta 1980 (tagged 2010)",
        "beta 2001, 1-1",
        "beta 2001, 1-2",
    ];
    let zeta = ["zeta 1999, 1-2", "zeta 1999, 1-10", "zeta 1999, 2-1"];
    assert_eq!(sorted(&library, Sort::Artist, false), [beta, zeta].concat());
    assert_eq!(sorted(&library, Sort::Artist, true), [zeta, beta].concat());

    let newest_first = sorted(&library, Sort::Year, true);
    assert_eq!(newest_first[1..3], beta[1..]);
    // Every row ties on these.
    for sort in [Sort::Added, Sort::PlayCount, Sort::LastPlayed] {
        for descending in [false, true] {
            let mut order = sorted(&library, sort, descending);
            order.retain(|t| t.starts_with("zeta"));
            assert_eq!(order, zeta, "{sort:?} {descending}");
        }
    }
}

#[test]
fn unknown_years_and_unplayed_tracks_sit_at_the_low_end() {
    let (_folder, library) = open();
    let played = |n, title: &str, year, play_count, last_played| Track {
        year,
        user: UserData {
            favorite: false,
            play_count,
            last_played,
        },
        ..track(n, title, "x")
    };
    let tracks = vec![
        played(1, "never", None, 0, None),
        played(2, "often", Some(1990), 12, Some(50)),
        played(3, "lately", Some(-5), 3, Some(90)),
    ];
    library.apply(&of_tracks(tracks)).unwrap();
    assert_eq!(
        sorted(&library, Sort::Year, false),
        ["never", "lately", "often"]
    );
    assert_eq!(
        sorted(&library, Sort::PlayCount, true),
        ["often", "lately", "never"]
    );
    assert_eq!(
        sorted(&library, Sort::LastPlayed, true),
        ["lately", "often", "never"]
    );
}

/// The filter as its documentation has it, applied to one track.
fn passes(track: &Track, filter: &Filter) -> bool {
    let format = track.format.as_ref();
    filter
        .genre
        .as_ref()
        .is_none_or(|g| track.genres.iter().any(|t| t.eq_ignore_ascii_case(g)))
        && filter
            .years
            .is_none_or(|(a, b)| track.year.is_some_and(|y| (a..=b).contains(&y)))
        && (!filter.lossless || format.is_some_and(|f| f.codec.is_lossless()))
        && (!filter.hi_res || format.is_some_and(|f| f.sample_rate > 48_000 || f.bits > Some(16)))
}

struct Expected {
    tracks: BTreeSet<ItemId>,
    albums: BTreeSet<ItemId>,
    artists: BTreeSet<ItemId>,
}

fn expected(rows: &Synthetic, filter: &Filter) -> Expected {
    let credits = |t: &Track, id| {
        t.artists
            .iter()
            .chain(&t.album_artists)
            .any(|a| a.id == Some(id))
    };
    let liked = |user: UserData| !filter.favorites || user.favorite;
    let tracks = rows.tracks.iter().filter(|t| {
        passes(t, filter) && liked(t.user) && filter.artist.is_none_or(|a| credits(t, a))
    });
    let format_only = Filter {
        lossless: filter.lossless,
        hi_res: filter.hi_res,
        ..Filter::default()
    };
    let good: HashSet<ItemId> = rows
        .tracks
        .iter()
        .filter(|t| passes(t, &format_only))
        .filter_map(|t| t.album_id)
        .collect();
    let albums = rows.albums.iter().filter(|a| {
        let own = Track {
            genres: a.genres.clone(),
            year: a.year,
            ..track(0, "", "")
        };
        let facts = Filter {
            lossless: false,
            hi_res: false,
            ..filter.clone()
        };
        passes(&own, &facts)
            && (format_only == Filter::default() || good.contains(&a.id))
            && liked(a.user)
            && filter
                .artist
                .is_none_or(|id| a.artists.iter().any(|c| c.id == Some(id)))
    });
    let credited: HashSet<ItemId> = rows
        .tracks
        .iter()
        .filter(|t| passes(t, filter))
        .flat_map(|t| t.artists.iter().chain(&t.album_artists))
        .filter_map(|a| a.id)
        .collect();
    let asks = filter.genre.is_some() || filter.years.is_some() || format_only != Filter::default();
    let artists = rows.artists.iter().filter(|a| {
        liked(a.user)
            && filter.artist.is_none_or(|id| a.id == id)
            && (!asks || credited.contains(&a.id))
    });
    Expected {
        tracks: tracks.map(|t| t.id).collect(),
        albums: albums.map(|a| a.id).collect(),
        artists: artists.map(|a| a.id).collect(),
    }
}

fn some_filters() -> Vec<Filter> {
    let mut filters = vec![Filter::default()];
    // Every combination of a few values for each field.
    let widen = |filters: &mut Vec<Filter>, change: &dyn Fn(&mut Filter)| {
        for mut filter in filters.clone() {
            change(&mut filter);
            filters.push(filter);
        }
    };
    widen(&mut filters, &|f| f.favorites = true);
    widen(&mut filters, &|f| f.lossless = true);
    widen(&mut filters, &|f| f.hi_res = true);
    widen(&mut filters, &|f| f.years = Some((1990, 2015)));
    widen(&mut filters, &|f| f.genre = Some("GENRE 1".into()));
    widen(&mut filters, &|f| {
        f.artist = Some(artist_id("Various Artists"))
    });
    filters.push(Filter {
        genre: Some("no such genre".into()),
        ..Filter::default()
    });
    filters.push(Filter {
        artist: Some(artist_id("nobody")),
        ..Filter::default()
    });
    filters
}

/// Reads a list in uneven pages.
fn whole<T>(mut page: impl FnMut(u64, u32) -> Vec<T>) -> Vec<T> {
    let mut all = Vec::new();
    for limit in [1, 7, 400].into_iter().chain(std::iter::repeat(3000)) {
        let next = page(all.len() as u64, limit);
        if next.is_empty() {
            return all;
        }
        all.extend(next);
    }
    all
}

#[test]
fn every_filter_agrees_with_the_rows_it_describes() {
    let mut rows = synthetic(12_000, 1_500, 700);
    // Enough rows that they are no longer looked up one by one.
    for track in rows.tracks.iter_mut().skip(1_000) {
        track.genres.push("Everywhere".into());
    }
    let (_folder, library) = open();
    import(&library, &rows, 2_000);
    let mut filters = some_filters();
    for favorites in [false, true] {
        for artist in [None, Some(artist_id("Various Artists"))] {
            filters.push(Filter {
                favorites,
                artist,
                genre: Some("everywhere".into()),
                ..Filter::default()
            });
        }
    }
    filters.push(Filter {
        genre: Some("everywhere".into()),
        years: Some((1960, 2015)),
        lossless: true,
        ..Filter::default()
    });
    for filter in filters {
        let expected = expected(&rows, &filter);
        let query = Query {
            filter: filter.clone(),
            ..by(Sort::Name)
        };
        let tracks = whole(|at, n| library.tracks(&query, at, n).unwrap());
        let albums = whole(|at, n| library.albums(&query, at, n).unwrap());
        let artists = whole(|at, n| library.artists(&query, at, n).unwrap());
        for (kind, found, expected) in [
            (
                Kind::Track,
                tracks.iter().map(|t| t.id).collect::<Vec<_>>(),
                expected.tracks,
            ),
            (
                Kind::Album,
                albums.iter().map(|a| a.id).collect(),
                expected.albums,
            ),
            (
                Kind::Artist,
                artists.iter().map(|a| a.id).collect(),
                expected.artists,
            ),
        ] {
            let set: BTreeSet<ItemId> = found.iter().copied().collect();
            assert_eq!(
                set.len(),
                found.len(),
                "a page repeats a row: {kind:?} {filter:?}"
            );
            assert!(
                set == expected,
                "{kind:?} {filter:?}: {} of {}",
                set.len(),
                expected.len()
            );
            let count = library.count(kind, &filter).unwrap();
            assert_eq!(count, found.len() as u64, "{kind:?} {filter:?}");
        }
    }
}

/// What `sort` puts first, for the sorts that go by a number.
fn lead(sort: Sort, year: Option<i32>, added_at: i64, user: UserData) -> i64 {
    match sort {
        Sort::Year => year.map_or(i64::MIN, Into::into),
        Sort::Added => added_at,
        Sort::PlayCount => user.play_count.into(),
        _ => user.last_played.unwrap_or(i64::MIN),
    }
}

fn in_order(mut leads: Vec<i64>, descending: bool) -> bool {
    if descending {
        leads.reverse();
    }
    leads.is_sorted()
}

#[test]
fn every_order_holds_across_pages_and_filters() {
    let mut rows = synthetic(12_000, 1_500, 700);
    for track in rows.tracks.iter_mut().skip(1_000) {
        track.genres.push("Everywhere".into());
    }
    let (_folder, library) = open();
    import(&library, &rows, 2_000);
    for filter in [
        Filter::default(),
        Filter {
            favorites: true,
            ..Filter::default()
        },
        Filter {
            genre: Some("Everywhere".into()),
            ..Filter::default()
        },
    ] {
        for sort in [Sort::Year, Sort::Added, Sort::PlayCount, Sort::LastPlayed] {
            for descending in [false, true] {
                let query = Query {
                    sort,
                    descending,
                    filter: filter.clone(),
                };
                let tracks = whole(|at, n| library.tracks(&query, at, n).unwrap());
                let leads = tracks
                    .iter()
                    .map(|t| lead(sort, t.year, t.added_at, t.user));
                assert!(in_order(leads.collect(), descending), "tracks {query:?}");
                let ids: Vec<ItemId> = tracks.iter().map(|t| t.id).collect();
                assert!(ids == library.track_ids(&query).unwrap(), "{query:?}");

                let albums = whole(|at, n| library.albums(&query, at, n).unwrap());
                let leads = albums
                    .iter()
                    .map(|a| lead(sort, a.year, a.added_at, a.user));
                assert!(in_order(leads.collect(), descending), "albums {query:?}");

                if matches!(sort, Sort::PlayCount | Sort::LastPlayed) {
                    let artists = whole(|at, n| library.artists(&query, at, n).unwrap());
                    let leads = artists.iter().map(|a| lead(sort, None, 0, a.user));
                    assert!(in_order(leads.collect(), descending), "artists {query:?}");
                }
            }
        }

        let up = Query {
            filter: filter.clone(),
            ..by(Sort::Name)
        };
        let down = Query {
            descending: true,
            ..up.clone()
        };
        let reversed = |mut ids: Vec<ItemId>| {
            ids.reverse();
            ids
        };
        let tracks = |q: &Query| library.track_ids(q).unwrap();
        assert!(tracks(&down) == reversed(tracks(&up)), "{filter:?}");
        let artists = |q: &Query| -> Vec<ItemId> {
            let artists = library.artists(q, 0, u32::MAX).unwrap();
            artists.iter().map(|a| a.id).collect()
        };
        assert!(artists(&down) == reversed(artists(&up)), "{filter:?}");
    }
}

#[test]
fn albums_go_by_artist_and_then_by_year() {
    let (_folder, library) = open();
    let of = |n, title: &str, artist: &str, year| Album {
        year,
        ..album(n, title, artist)
    };
    let albums = vec![
        of(1, "a 1999", "Zeta", Some(1999)),
        of(2, "z 1980", "Zeta", Some(1980)),
        of(3, "m 1990", "The Beta", Some(1990)),
        of(4, "b no year", "Zeta", None),
        of(5, "a 1980", "Zeta", Some(1980)),
    ];
    library
        .apply(&Batch {
            albums,
            ..Batch::default()
        })
        .unwrap();
    let titles = |descending| -> Vec<String> {
        let query = Query {
            descending,
            ..by(Sort::Artist)
        };
        let albums = library.albums(&query, 0, 9).unwrap();
        albums.into_iter().map(|a| a.title).collect()
    };
    let zeta = ["b no year", "a 1980", "z 1980", "a 1999"];
    assert_eq!(titles(false), [&["m 1990"][..], &zeta].concat());
    assert_eq!(titles(true), [&zeta[..], &["m 1990"]].concat());
}

#[test]
fn an_album_stays_whole_when_the_tags_of_its_tracks_differ() {
    let (_folder, library) = open();
    let on = |n, title: &str| Track {
        album_id: Some(album_id(1)),
        album: "Album".into(),
        year: Some(2010),
        ..track(n, title, "Zeta")
    };
    let mut tracks = vec![
        on(1, "one"),
        Track {
            artists: vec![credit("Aaliyah")],
            album_artists: Vec::new(),
            ..on(2, "no album artist")
        },
        Track {
            album: "Album (Deluxe)".into(),
            year: Some(1970),
            ..on(3, "another title and year")
        },
        on(4, "four"),
        Track {
            album: "Middle".into(),
            year: Some(2000),
            ..track(5, "between", "Zeta")
        },
    ];
    let whole = ["one", "no album artist", "another title and year", "four"];
    let order = || sorted(&library, Sort::Artist, false);
    let put = |title: &str, year| {
        let album = Album {
            year: Some(year),
            ..album(1, title, "Zeta")
        };
        let albums = vec![album];
        library
            .apply(&Batch {
                albums,
                ..Batch::default()
            })
            .unwrap();
    };

    library.apply(&of_tracks(tracks.clone())).unwrap();
    let apart = order();
    for (title, year, is_first) in [
        ("Album", 1980, true),
        ("Album", 2020, false),
        ("Album", 2000, true),
        ("Zoo", 2000, false),
    ] {
        put(title, year);
        let expected = if is_first {
            [&whole[..], &["between"]].concat()
        } else {
            [&["between"][..], &whole].concat()
        };
        assert_eq!(order(), expected, "{title} {year}");
        // The tracks' own rows arriving afterwards don't change that.
        for track in &mut tracks {
            track.duration_ms += 1;
        }
        library.apply(&of_tracks(tracks.clone())).unwrap();
        assert_eq!(order(), expected, "{title} {year}");
    }
    library.remove(&[album_id(1)]).unwrap();
    assert_eq!(order(), apart);
}

/// The rail as a listener would work it out by reading the list.
fn read_off<'a>(names: impl Iterator<Item = &'a str>) -> Vec<Section> {
    let mut sections: Vec<Section> = Vec::new();
    for (offset, name) in names.enumerate() {
        let name = name.to_lowercase();
        let short = ["the ", "a ", "an "]
            .iter()
            .find_map(|a| name.strip_prefix(a));
        let letter = match short.unwrap_or(&name).chars().next() {
            Some('é' | 'ë') => 'E',
            Some('ó' | 'ö' | 'ø') => 'O',
            Some('á') => 'A',
            Some(c) if c.is_ascii_lowercase() => c.to_ascii_uppercase(),
            _ => '#',
        };
        if sections.last().is_none_or(|s| s.letter != letter) {
            let offset = offset as u64;
            sections.push(Section { letter, offset });
        }
    }
    sections
}

#[test]
fn sections_point_at_the_first_name_of_each_letter() {
    let mut rows = synthetic(11_000, 1_300, 600);
    let odd = [
        "!!!",
        "(What’s the Story)",
        "10cc",
        "2Pac",
        "The 1975",
        "",
        " ",
        "…And You Will Know Us",
        "Ágætis byrjun",
        "Øresund",
        "éclair",
        "Кино",
        "Ёлка",
        "東京事変",
        "ゆらゆら帝国",
        "{braces}",
        "~tilde",
        "🎵",
        "The",
        "A",
        "the the",
        "An",
        "\u{200b}Hidden",
        "ＦＵＬＬ ＷＩＤＴＨ",
    ];
    for (n, name) in odd.iter().enumerate() {
        let n = n as u64 + 100_000;
        rows.tracks.push(track(n, name, "x"));
        rows.albums.push(album(n, name, "x"));
        rows.artists.push(artist(name));
    }
    let (_folder, library) = open();
    import(&library, &rows, 5_000);
    let genre = |name: &str| Filter {
        genre: Some(name.into()),
        ..Filter::default()
    };
    let favorites = Filter {
        favorites: true,
        ..Filter::default()
    };
    for filter in [
        Filter::default(),
        favorites,
        genre("Genre 0"),
        genre("Genre 9"),
        genre("none"),
    ] {
        let query = Query {
            filter: filter.clone(),
            ..by(Sort::Name)
        };
        let normal = |name: &str| match name {
            "\u{200b}Hidden" => "Hidden".to_owned(),
            "ＦＵＬＬ ＷＩＤＴＨ" => "FULL WIDTH".to_owned(),
            name => name.trim().to_owned(),
        };
        let tracks: Vec<Track> = library.tracks(&query, 0, u32::MAX).unwrap();
        let albums: Vec<Album> = library.albums(&query, 0, u32::MAX).unwrap();
        let artists: Vec<Artist> = library.artists(&query, 0, u32::MAX).unwrap();
        for (kind, names) in [
            (
                Kind::Track,
                tracks.iter().map(|t| normal(&t.title)).collect::<Vec<_>>(),
            ),
            (
                Kind::Album,
                albums.iter().map(|a| normal(&a.title)).collect(),
            ),
            (
                Kind::Artist,
                artists.iter().map(|a| normal(&a.name)).collect(),
            ),
        ] {
            let sections = library.sections(kind, &filter).unwrap();
            assert_eq!(
                sections,
                read_off(names.iter().map(String::as_str)),
                "{kind:?} {filter:?}"
            );
        }
    }
}

#[test]
fn genres_differ_by_more_than_their_spelling() {
    let (_folder, library) = open();
    let with = |n, genres: &[&str]| Track {
        genres: genres.iter().map(|g| (*g).into()).collect(),
        ..track(n, "t", "x")
    };
    let tracks = vec![
        with(1, &["Électro", "Rock"]),
        with(2, &["rock", "ROCK"]),
        with(3, &["electro"]),
        with(4, &["Ambient"]),
    ];
    library.apply(&of_tracks(tracks)).unwrap();
    let genres = library.genres().unwrap();
    let expected = [("Ambient", 1), ("Électro", 2), ("Rock", 2)];
    assert_eq!(genres, expected.map(|(name, n)| (name.to_owned(), n)));
    for (name, tracks) in genres {
        let filter = Filter {
            genre: Some(name),
            ..Filter::default()
        };
        assert_eq!(library.count(Kind::Track, &filter).unwrap(), tracks);
    }
    let kept = library.track(track_id(2)).unwrap().unwrap();
    assert_eq!(
        kept.genres,
        ["rock", "ROCK"],
        "a row comes back as it was given"
    );
}

#[test]
fn an_artists_albums_are_only_their_own() {
    let (_folder, library) = open();
    let of = |n, year| Album {
        year,
        ..album(n, &format!("album {n}"), "Main")
    };
    let guest_spot = Track {
        artists: vec![credit("Main"), credit("Guest")],
        album_id: Some(album_id(2)),
        ..track(1, "duet", "Main")
    };
    library
        .apply(&Batch {
            albums: vec![of(1, Some(1990)), of(2, Some(2020)), of(3, None)],
            tracks: vec![guest_spot],
            ..Batch::default()
        })
        .unwrap();
    let albums = library.artist_albums(artist_id("Main")).unwrap();
    let ids: Vec<ItemId> = albums.iter().map(|a| a.id).collect();
    assert_eq!(ids, [album_id(2), album_id(1), album_id(3)]);
    assert!(
        library
            .artist_albums(artist_id("Guest"))
            .unwrap()
            .is_empty()
    );
    let guest = Filter {
        artist: Some(artist_id("Guest")),
        ..Filter::default()
    };
    assert_eq!(library.count(Kind::Track, &guest).unwrap(), 1);
}
