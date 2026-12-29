//! What a listener finds by typing.
#![allow(clippy::unwrap_used)]

mod common;

use common::*;
use lyre_library::{Batch, Library};
use lyre_model::{Track, UserData};

fn on(n: u64, title: &str, artist: &str, album: &str) -> Track {
    Track {
        album: album.into(),
        ..track(n, title, artist)
    }
}

fn liked(track: Track, favorite: bool, play_count: u32) -> Track {
    Track {
        user: UserData {
            favorite,
            play_count,
            last_played: None,
        },
        ..track
    }
}

fn found(library: &Library, text: &str) -> Vec<String> {
    let results = library.search(text, 50).unwrap();
    results.tracks.into_iter().map(|t| t.title).collect()
}

fn library(tracks: Vec<Track>) -> (tempfile::TempDir, Library) {
    let (folder, library) = open();
    library.apply(&of_tracks(tracks)).unwrap();
    (folder, library)
}

#[test]
fn every_word_has_to_match_somewhere() {
    let (_folder, library) = library(vec![
        on(1, "Jóga", "Björk", "Homogenic"),
        on(2, "Bachelorette", "Björk", "Homogenic"),
        on(3, "Hyperballad", "Björk", "Post"),
        on(4, "Homage", "Bjarke", "Post"),
    ]);
    assert_eq!(found(&library, "bjork homog"), ["Jóga", "Bachelorette"]);
    assert_eq!(found(&library, "HOMOG  björk jo"), ["Jóga"]);
    assert_eq!(found(&library, "post hyper"), ["Hyperballad"]);
    assert!(found(&library, "bjork homogenic x").is_empty());
    assert!(
        found(&library, "genic").is_empty(),
        "only the start of a word counts"
    );
}

#[test]
fn accents_and_punctuation_are_ignored_on_both_sides() {
    let (_folder, library) = library(vec![
        on(1, "Thunderstruck", "AC/DC", "The Razors Edge"),
        on(2, "Don’t Stop", "Fleetwood Mac", "Rumours"),
        on(3, "Beyonce Interlude", "Someone", "Live"),
        on(4, "Smørrebrød", "Straße", "Ænima"),
        on(5, "The Boxer", "Simon & Garfunkel", "Bridge"),
        on(6, "99 Problems", "Jay-Z", "The Black Album"),
        on(7, "Can´t Wait", "Someone", "Live"),
    ]);
    for (text, title) in [
        ("acdc", "Thunderstruck"),
        ("ac/dc", "Thunderstruck"),
        ("AC DC", "Thunderstruck"),
        ("dont stop", "Don’t Stop"),
        ("don't", "Don’t Stop"),
        ("beyoncé", "Beyonce Interlude"),
        ("smorrebrod strasse", "Smørrebrød"),
        ("smørrebrød aenima", "Smørrebrød"),
        ("simon and garfunkel", "The Boxer"),
        ("simon & garfunkel", "The Boxer"),
        ("jay z", "99 Problems"),
        ("jayz", "99 Problems"),
        ("cant wait", "Can´t Wait"),
        ("can´t", "Can´t Wait"),
    ] {
        assert_eq!(found(&library, text), [title], "{text}");
    }
}

#[test]
fn text_is_never_read_as_a_query_language() {
    let (_folder, library) = library(vec![
        on(1, "Near OR Far", "Not", "And"),
        on(2, "!!!", "x", "y"),
    ]);
    for text in [
        "\"",
        "near(",
        "* ^",
        "terms:near",
        "a AND",
        "NOT",
        "-",
        "'; drop",
        "{x}:",
        "\0",
        "\\",
    ] {
        library.search(text, 10).unwrap();
    }
    assert_eq!(found(&library, "OR near"), ["Near OR Far"]);
    assert_eq!(found(&library, "!!!"), ["!!!"]);
    assert!(found(&library, "").is_empty());
    assert!(found(&library, " \t ").is_empty());
    let long = "near ".repeat(5_000);
    assert_eq!(found(&library, &long), ["Near OR Far"]);
}

#[test]
fn names_come_before_other_matches_and_favourites_before_strangers() {
    let (_folder, library) = library(vec![
        liked(on(1, "Hurt Feelings", "x", "y"), false, 3),
        liked(on(2, "Something Else", "Hurt", "y"), true, 90),
        on(3, "The Hurt", "x", "y"),
        liked(on(4, "Hurtful", "x", "y"), true, 0),
        liked(on(5, "Hurt", "Johnny Cash", "y"), false, 1),
        liked(on(6, "So Hurt", "x", "y"), false, 0),
    ]);
    let expected = [
        "Hurt",
        "The Hurt",
        "Hurtful",
        "Hurt Feelings",
        "Something Else",
        "So Hurt",
    ];
    assert_eq!(found(&library, "hurt"), expected);
    let first = library.search("hurt", 3).unwrap().tracks;
    assert_eq!(titles(&first), expected[..3]);
}

#[test]
fn japanese_and_cyrillic_are_found_without_spaces_or_marks() {
    let (_folder, library) = library(vec![
        on(1, "進撃の巨人のテーマ", "澤野弘之", "サウンドトラック"),
        on(2, "群青日和", "東京事変", "教育"),
        on(3, "Ёлка", "Кино", "Чёрный альбом"),
    ]);
    assert_eq!(found(&library, "巨人"), ["進撃の巨人のテーマ"]);
    assert_eq!(
        found(&library, "進撃の巨人のテーマ 澤野"),
        ["進撃の巨人のテーマ"]
    );
    assert_eq!(found(&library, "とらっく").len(), 0);
    assert_eq!(found(&library, "トラック"), ["進撃の巨人のテーマ"]);
    assert_eq!(found(&library, "事変"), ["群青日和"]);
    assert!(found(&library, "変事").is_empty());
    assert_eq!(found(&library, "елка черный"), ["Ёлка"]);
}

#[test]
fn every_kind_is_searched_by_its_own_names() {
    let (_folder, library) = open();
    library
        .apply(&Batch {
            tracks: vec![on(1, "Teardrop", "Massive Attack", "Mezzanine")],
            albums: vec![album(1, "Mezzanine", "Massive Attack")],
            artists: vec![artist("Massive Attack"), artist("Mezzo")],
            playlists: vec![playlist(1, "Mezz and more"), playlist(2, "Other")],
        })
        .unwrap();
    let results = library.search("mezz", 10).unwrap();
    assert_eq!(titles(&results.tracks), ["Teardrop"]);
    assert_eq!(results.albums[0].title, "Mezzanine");
    assert_eq!((results.artists.len(), results.playlists.len()), (1, 1));
    let results = library.search("massive mezz", 10).unwrap();
    assert_eq!((results.albums.len(), results.artists.len()), (1, 0));
}

#[test]
fn search_follows_changes() {
    let (_folder, library) = library(vec![on(1, "Old Name", "x", "y"), on(2, "Other", "x", "y")]);
    library
        .apply(&of_tracks(vec![on(1, "New Name", "x", "y")]))
        .unwrap();
    assert!(found(&library, "old").is_empty());
    assert_eq!(found(&library, "new"), ["New Name"]);
    library.remove(&[track_id(1)]).unwrap();
    assert!(found(&library, "new").is_empty());
}
