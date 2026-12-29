//! How names are compared: for sorting, and for search.

use std::collections::{BTreeSet, HashSet};

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::canonical_combining_class;

/// First byte of a sort key whose name doesn't start with A–Z, which puts all
/// of those names together, before the letters.
const OTHER: u8 = 1;

const ARTICLES: [&str; 3] = ["the ", "a ", "an "];

/// Lower case without accents, with runs of white space as one space.
pub(crate) fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    // NFKD turns this apostrophe into a space and an accent.
    let text = text.chars().map(|c| if c == '´' { '\'' } else { c });
    for c in text.nfkd() {
        if canonical_combining_class(c) != 0 {
            continue;
        }
        if c.is_whitespace() || c.is_control() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            continue;
        }
        // Letters Unicode doesn't take apart, and invisible characters.
        match c {
            'ß' | 'ẞ' => out.push_str("ss"),
            'æ' | 'Æ' => out.push_str("ae"),
            'œ' | 'Œ' => out.push_str("oe"),
            'þ' | 'Þ' => out.push_str("th"),
            'ø' | 'Ø' => out.push('o'),
            'đ' | 'Đ' | 'ð' | 'Ð' => out.push('d'),
            'ł' | 'Ł' => out.push('l'),
            'ħ' | 'Ħ' => out.push('h'),
            'ı' => out.push('i'),
            'ς' => out.push('σ'),
            '’' | '‘' => out.push('\''),
            '“' | '”' => out.push('"'),
            '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' => {}
            _ => out.extend(c.to_lowercase()),
        }
    }
    out.truncate(out.trim_end().len());
    out
}

/// Bytes that sort the way a listener expects the names to: without a leading
/// article, and with "Track 2" before "Track 10".
pub(crate) fn sort_key(name: &str) -> Vec<u8> {
    let folded = fold(name);
    let text = ARTICLES
        .iter()
        .find_map(|article| folded.strip_prefix(article))
        .unwrap_or(&folded);
    let mut rest = text.as_bytes();
    let mut key = Vec::with_capacity(rest.len() + 4);
    if !rest.first().is_some_and(u8::is_ascii_lowercase) {
        key.push(OTHER);
    }
    while let Some((&byte, tail)) = rest.split_first() {
        if !byte.is_ascii_digit() {
            key.push(byte);
            rest = tail;
            continue;
        }
        let end = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        let (number, tail) = rest.split_at(end);
        let zeros = number.iter().take_while(|&&b| b == b'0').count();
        let digits = &number[zeros.min(end - 1)..];
        // A longer number is a larger one, so its length goes first.
        key.push(b'0');
        key.push(u8::try_from(digits.len()).unwrap_or(u8::MAX));
        key.extend_from_slice(digits);
        rest = tail;
    }
    key
}

/// Scripts written without spaces between the words.
fn is_unspaced(c: char) -> bool {
    matches!(c, '\u{0e00}'..='\u{0eff}' | '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{20000}'..='\u{3ffff}')
}

/// "&" and "+" as `chunk` leaves them.
const AMPERSAND: &str = "\u{e026}";
const PLUS: &str = "\u{e02b}";

/// How far into an unspaced run one search term reaches.
const UNSPACED_TERM: usize = 8;

struct Part {
    text: String,
    unspaced: bool,
}

/// What lies between two spaces.
enum Chunk {
    /// Split where it has punctuation: "AC/DC" is "ac" and "dc".
    Words(Vec<Part>),
    /// Nothing but symbols, as in "!!!".
    Symbols(String),
}

fn chunks(text: &str) -> Vec<Chunk> {
    let folded = fold(text);
    let texts = folded.split(' ').filter(|c| !c.is_empty());
    texts.map(chunk).collect()
}

fn chunk(text: &str) -> Chunk {
    let mut parts: Vec<Part> = Vec::new();
    let mut open = false;
    for c in text.chars() {
        if !c.is_alphanumeric() {
            open = false;
            continue;
        }
        let unspaced = is_unspaced(c);
        match parts.last_mut() {
            Some(part) if open && part.unspaced == unspaced => part.text.push(c),
            _ => parts.push(Part {
                text: c.into(),
                unspaced,
            }),
        }
        open = true;
    }
    if !parts.is_empty() {
        return Chunk::Words(parts);
    }
    // The tokenizer drops ASCII punctuation, so it is moved to private use.
    let kept = text.chars().map(|c| {
        let moved = c.is_ascii().then(|| 0xe000 + u32::from(c));
        moved.and_then(char::from_u32).unwrap_or(c)
    });
    Chunk::Symbols(kept.collect())
}

fn joined(parts: &[Part]) -> String {
    parts.iter().map(|p| p.text.as_str()).collect()
}

/// Every search term of a row, separated by spaces.
pub(crate) fn search_terms<'a>(texts: impl IntoIterator<Item = &'a str>) -> String {
    let mut terms = BTreeSet::new();
    for chunk in texts.into_iter().flat_map(chunks) {
        let parts = match chunk {
            Chunk::Words(parts) => parts,
            Chunk::Symbols(symbols) => {
                if symbols == AMPERSAND || symbols == PLUS {
                    terms.insert("and".into());
                }
                terms.insert(symbols);
                continue;
            }
        };
        if parts.len() > 1 {
            terms.insert(joined(&parts));
        }
        for part in parts {
            if part.unspaced {
                let chars: Vec<char> = part.text.chars().collect();
                for start in 0..chars.len() {
                    terms.insert(chars[start..].iter().take(UNSPACED_TERM).collect());
                }
            } else {
                terms.insert(part.text);
            }
        }
    }
    let terms: Vec<String> = terms.into_iter().collect();
    terms.join(" ")
}

/// A name without its punctuation, for telling an exact match and a match at
/// the start from the others.
pub(crate) fn match_name(name: &str) -> String {
    let mut words = Vec::new();
    let mut symbols = Vec::new();
    for chunk in chunks(name) {
        match chunk {
            Chunk::Words(parts) => words.push(joined(&parts)),
            Chunk::Symbols(text) => symbols.push(text),
        }
    }
    if words.is_empty() { symbols } else { words }.join(" ")
}

/// The names that count as equal to a search for `name`: a listener who types
/// "wall" may mean "The Wall".
pub(crate) fn with_articles(name: &str) -> [String; 4] {
    let [the, a, an] = ARTICLES;
    ["", the, a, an].map(|article| format!("{article}{name}"))
}

/// Words past this many are ignored, because each costs time and somebody may
/// paste a whole page.
const MOST_WORDS: usize = 32;

/// An FTS5 expression that wants every word, each as a prefix. None when
/// there is nothing to look for. Terms hold only letters, digits and
/// non-ASCII characters, so none of the text can act as syntax.
pub(crate) fn match_expression(text: &str) -> Option<String> {
    let mut words = Vec::new();
    let mut symbols = Vec::new();
    for chunk in chunks(text) {
        match chunk {
            Chunk::Words(parts) => words.push(wanted(&parts)),
            Chunk::Symbols(text) => symbols.push(prefix(&text)),
        }
    }
    let all = if words.is_empty() { symbols } else { words };
    (!all.is_empty()).then(|| all_of(all))
}

fn all_of(mut terms: Vec<String>) -> String {
    let mut seen = HashSet::new();
    terms.retain(|term| seen.insert(term.clone()));
    terms.truncate(MOST_WORDS);
    terms.join(" AND ")
}

fn wanted(parts: &[Part]) -> String {
    let mut terms = Vec::new();
    for part in parts {
        if part.unspaced {
            let chars: Vec<char> = part.text.chars().collect();
            let pieces = chars.chunks(UNSPACED_TERM);
            terms.extend(pieces.map(|p| prefix(&p.iter().collect::<String>())));
        } else {
            terms.push(prefix(&part.text));
        }
    }
    let apart = all_of(terms);
    if parts.len() > 1 {
        format!("({} OR ({apart}))", prefix(&joined(parts)))
    } else {
        apart
    }
}

fn prefix(term: &str) -> String {
    format!("\"{term}\"*")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_sort_the_way_a_listener_reads_them() {
        let mut names = [
            "Zebra",
            "The Beatles",
            "Track 10",
            "Ágætis byrjun",
            "Кино",
            "Track 2",
            "A-ha",
            "2Pac",
            "10cc",
            "Björk",
            "a perfect circle",
            "bjork b",
            "An Horse",
            "!!!",
            "東京事変",
            "Track 02b",
            "The The",
            "A",
            "Øresund",
            "Édith Piaf",
            "",
        ];
        names.sort_by_cached_key(|n| sort_key(n));
        assert_eq!(
            names,
            [
                "",
                "!!!",
                "2Pac",
                "10cc",
                "Кино",
                "東京事変",
                "A",
                "A-ha",
                "Ágætis byrjun",
                "The Beatles",
                "Björk",
                "bjork b",
                "Édith Piaf",
                "An Horse",
                "Øresund",
                "a perfect circle",
                "The The",
                "Track 2",
                "Track 02b",
                "Track 10",
                "Zebra",
            ]
        );
    }

    #[test]
    fn numbers_of_any_length_have_a_place() {
        let long = |n: usize| sort_key(&format!("Track {}", "9".repeat(n)));
        assert!(long(3) < long(20));
        assert!(long(20) < long(254));
        assert_eq!(sort_key("Track 0"), sort_key("Track 000"));
        assert_eq!(long(400), long(400));
    }

    #[test]
    fn match_names_drop_punctuation_but_not_words() {
        assert_eq!(match_name("AC/DC"), "acdc");
        assert_eq!(match_name("Don’t Stop!"), match_name("dont stop"));
        assert_eq!(match_name("Simon & Garfunkel"), "simon garfunkel");
        assert_eq!(match_name("!!!"), match_name(" !!! "));
        assert!(!match_name("!!!").is_empty());
        assert_ne!(match_name("!!!"), match_name("???"));
    }

    #[test]
    fn a_search_never_becomes_syntax() {
        assert_eq!(
            match_expression("  \" * ^ "),
            Some(["\"\u{e022}\"*", "\"\u{e02a}\"*", "\"\u{e05e}\"*"].join(" AND "))
        );
        assert_eq!(
            match_expression("a\"b OR"),
            Some("(\"ab\"* OR (\"a\"* AND \"b\"*)) AND \"or\"*".into())
        );
        assert_eq!(match_expression(" \t"), None);
    }

    #[test]
    fn a_pasted_text_makes_a_short_search() {
        assert_eq!(match_expression("la La lá"), match_expression("la"));
        let page: String = (0..5_000).map(|n| format!("{n} ")).collect();
        for text in [page.clone(), page.replace(' ', "-")] {
            let terms = match_expression(&text).unwrap().matches(" AND ").count();
            assert_eq!(terms + 1, MOST_WORDS);
        }
    }
}
