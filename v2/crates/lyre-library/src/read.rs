//! Lists, single rows and search.

use std::collections::HashSet;
use std::iter;

use lyre_model::{ItemId, UserData};
use rusqlite::{Connection, OptionalExtension, Row as Columns, ToSql, params, params_from_iter};

use crate::order::Order;
use crate::text::{fold, match_expression, match_name, with_articles};
use crate::write::{Row, parse};
use crate::{Filter, Kind, Quality, Query, Section};

type Result<T> = rusqlite::Result<T>;

/// The rows left by a filter that the index of an order can't check, such as
/// the genre. A short list is looked up and sorted. A long one is checked
/// against while the index is read, which soon fills a page because there are
/// so many of them.
enum Members {
    All,
    /// Keys, as a JSON array.
    Few(String),
    Many(KeySet),
}

/// Where the two were equally fast in a library of 160,000 tracks.
const FEW: usize = 10_000;

struct KeySet {
    bits: Vec<u64>,
    len: usize,
}

impl KeySet {
    fn new(keys: &[i64]) -> Self {
        let mut bits = Vec::new();
        for &key in keys {
            let word = (key / 64) as usize;
            if word >= bits.len() {
                bits.resize(word + 1, 0);
            }
            bits[word] |= 1 << (key % 64);
        }
        Self {
            bits,
            len: keys.len(),
        }
    }

    fn has(&self, key: i64) -> bool {
        let word = self.bits.get((key / 64) as usize);
        word.is_some_and(|w| w >> (key % 64) & 1 == 1)
    }
}

/// One windowed list: what is in it, and how to read it.
pub(crate) struct List<'c> {
    conn: &'c Connection,
    kind: Kind,
    order: Order,
    members: Members,
    /// What the order's index can check by itself.
    conditions: Vec<String>,
}

impl<'c> List<'c> {
    pub(crate) fn new(conn: &'c Connection, kind: Kind, query: &Query) -> Result<Self> {
        let filter = &query.filter;
        let order = Order::new(kind, query.sort, query.descending, filter.favorites);
        let mut conditions = Vec::new();
        if filter.favorites && kind != Kind::Playlist {
            conditions.push("t.favorite = 1".into());
        }
        if matches!(kind, Kind::Track | Kind::Album) {
            conditions.extend(years(filter));
        }
        if kind == Kind::Track {
            conditions.extend(quality(filter));
        }
        Ok(Self {
            conn,
            kind,
            order,
            members: members(conn, kind, filter)?,
            conditions,
        })
    }

    /// `from` and `where` for this list. The key set still has to be checked
    /// for each row.
    fn source(&self) -> String {
        let table = self.kind.table();
        let from = match self.members {
            // CROSS JOIN keeps SQLite from turning the two around.
            Members::Few(_) => {
                format!("json_each(?1) m CROSS JOIN {table} t ON t.key = m.value")
            }
            _ => format!("{table} t INDEXED BY {}", self.order.index()),
        };
        if self.conditions.is_empty() {
            from
        } else {
            format!("{from} WHERE {}", self.conditions.join(" AND "))
        }
    }

    pub(crate) fn page(&self, offset: u64, limit: Option<u32>) -> Result<Vec<i64>> {
        let offset = i64::try_from(offset).unwrap_or(i64::MAX);
        let limit = limit.map_or(-1, i64::from);
        let sql = format!(
            "SELECT t.key FROM {} ORDER BY {}",
            self.source(),
            self.order.order_by()
        );
        match &self.members {
            Members::All => self
                .conn
                .prepare_cached(&format!("{sql} LIMIT ?1 OFFSET ?2"))?
                .query_map([limit, offset], |r| r.get(0))?
                .collect(),
            Members::Few(keys) => self
                .conn
                .prepare_cached(&format!("{sql} LIMIT ?2 OFFSET ?3"))?
                .query_map(params![keys, limit, offset], |r| r.get(0))?
                .collect(),
            Members::Many(set) => {
                let mut page = Vec::new();
                let mut skip = offset;
                let mut stmt = self.conn.prepare_cached(&sql)?;
                let mut rows = stmt.query([])?;
                while page.len() as i64 != limit
                    && let Some(row) = rows.next()?
                {
                    let key = row.get(0)?;
                    if !set.has(key) {
                        continue;
                    }
                    if skip > 0 {
                        skip -= 1;
                    } else {
                        page.push(key);
                    }
                }
                Ok(page)
            }
        }
    }

    pub(crate) fn count(&self) -> Result<u64> {
        match &self.members {
            Members::All => {
                let table = self.kind.table();
                let source = if self.conditions.is_empty() {
                    table.into()
                } else {
                    self.source()
                };
                self.conn
                    .prepare_cached(&format!("SELECT count(*) FROM {source}"))?
                    .query_row([], |r| r.get::<_, i64>(0))
                    .map(i64::unsigned_abs)
            }
            // An artist can be credited without being in the artist list.
            Members::Many(set) if self.conditions.is_empty() && self.kind != Kind::Artist => {
                Ok(set.len as u64)
            }
            _ => {
                let mut count = 0;
                self.each("0", |_| {
                    count += 1;
                    Ok(())
                })?;
                Ok(count)
            }
        }
    }

    /// Visits every row, in no particular order.
    fn each(&self, column: &str, mut visit: impl FnMut(&Columns) -> Result<()>) -> Result<()> {
        let sql = format!("SELECT t.key, {column} FROM {}", self.source());
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = match &self.members {
            Members::Few(keys) => stmt.query([keys])?,
            _ => stmt.query([])?,
        };
        while let Some(row) = rows.next()? {
            match &self.members {
                Members::Many(set) if !set.has(row.get(0)?) => {}
                _ => visit(row)?,
            }
        }
        Ok(())
    }

    /// Where each letter starts, when the list is in name order. A sort key
    /// starts with its letter, and all the keys that don't come first, so
    /// counting first bytes gives the offsets.
    pub(crate) fn sections(&self) -> Result<Vec<Section>> {
        let mut counts = [0u64; 27];
        self.each("t.name_key", |row| {
            let slot = match row.get_ref(1)?.as_blob()?.first() {
                Some(&letter @ b'a'..=b'z') => usize::from(letter - b'a') + 1,
                _ => 0,
            };
            counts[slot] += 1;
            Ok(())
        })?;
        let mut sections = Vec::new();
        let mut offset = 0;
        for (letter, count) in iter::once('#').chain('A'..='Z').zip(counts) {
            if count > 0 {
                sections.push(Section { letter, offset });
                offset += count;
            }
        }
        Ok(sections)
    }
}

fn years(filter: &Filter) -> Option<String> {
    let (from, to) = filter.years?;
    Some(format!("t.year BETWEEN {from} AND {to}"))
}

fn quality(filter: &Filter) -> Option<String> {
    let Quality(wanted) = Quality::wanted(filter)?;
    Some(format!("t.quality & {wanted}"))
}

fn members(conn: &Connection, kind: Kind, filter: &Filter) -> Result<Members> {
    if kind == Kind::Playlist {
        return Ok(Members::All);
    }
    let nobody = || Ok(Members::Few("[]".into()));
    let table = kind.table();
    let mut sets = Vec::new();
    if let Some(id) = filter.artist {
        let Some(artist) = key(conn, Kind::Artist, id)? else {
            return nobody();
        };
        sets.push(if kind == Kind::Artist {
            vec![artist]
        } else {
            let sql = format!("SELECT key FROM {table}_artist WHERE artist = ?1");
            keys(conn, &sql, artist)?
        });
    }
    let mut genre = 0;
    if let Some(name) = &filter.genre {
        let known = conn
            .prepare_cached("SELECT key FROM genre WHERE folded = ?1")?
            .query_row([fold(name)], |r| r.get(0))
            .optional()?;
        let Some(known) = known else {
            return nobody();
        };
        genre = known;
    }
    if kind == Kind::Artist {
        let facts: Vec<String> = years(filter).into_iter().chain(quality(filter)).collect();
        if genre != 0 || !facts.is_empty() {
            let facts: String = facts.iter().map(|f| format!(" AND {f}")).collect();
            let sql = format!("SELECT DISTINCT artist FROM artist_facet t WHERE genre = ?1{facts}");
            sets.push(keys(conn, &sql, genre)?);
        }
    } else if genre != 0 {
        let sql = format!("SELECT key FROM {table}_genre WHERE genre = ?1");
        sets.push(keys(conn, &sql, genre)?);
    }
    if kind == Kind::Album
        && let Some(Quality(wanted)) = Quality::wanted(filter)
    {
        // Not in the indexes, because it changes with every page of tracks.
        sets.push(keys(
            conn,
            "SELECT key FROM album WHERE quality & ?1",
            wanted,
        )?);
    }

    let mut sets = sets.into_iter();
    let Some(mut left) = sets.next() else {
        return Ok(Members::All);
    };
    for set in sets {
        let set = KeySet::new(&set);
        left.retain(|&key| set.has(key));
    }
    Ok(if left.len() > FEW {
        Members::Many(KeySet::new(&left))
    } else {
        let keys: Vec<String> = left.iter().map(i64::to_string).collect();
        Members::Few(format!("[{}]", keys.join(",")))
    })
}

fn keys(conn: &Connection, sql: &str, of: i64) -> Result<Vec<i64>> {
    conn.prepare_cached(sql)?
        .query_map([of], |r| r.get(0))?
        .collect()
}

pub(crate) fn key(conn: &Connection, kind: Kind, id: ItemId) -> Result<Option<i64>> {
    conn.prepare_cached("SELECT key FROM item WHERE kind = ?1 AND id = ?2")?
        .query_row(params![kind.code(), id.0], |r| r.get(0))
        .optional()
}

/// The rows of these keys, in the same order. Keys without a row are left out.
pub(crate) fn rows<T: Row>(
    conn: &Connection,
    keys: impl IntoIterator<Item = i64>,
) -> Result<Vec<T>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT i.body, t.favorite, t.play_count, t.last_played
         FROM {} t JOIN item i ON i.key = t.key WHERE t.key = ?1",
        T::KIND.table()
    ))?;
    let mut out = Vec::new();
    for key in keys {
        let row = stmt.query_row([key], |r| {
            let mut row: T = parse(r.get_ref(0)?.as_str()?)?;
            row.set_user(UserData {
                favorite: r.get(1)?,
                play_count: r.get(2)?,
                last_played: r.get(3)?,
            });
            Ok(row)
        });
        out.extend(row.optional()?);
    }
    Ok(out)
}

/// How much a listener cares about a row: a favourite counts for as much as
/// this many plays.
const SCORE: &str = "play_count + 20 * favorite";

/// The best matches first: the name itself, then names that start with the
/// text, then the rest, and within each of these by plays and favourites.
pub(crate) fn search(conn: &Connection, kind: Kind, text: &str, limit: u32) -> Result<Vec<i64>> {
    let Some(expression) = match_expression(text) else {
        return Ok(Vec::new());
    };
    let table = kind.table();
    let limit = i64::from(limit);
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let names = with_articles(&match_name(text));

    let exact = format!(
        "SELECT key FROM {table} WHERE match_name IN (?1, ?2, ?3, ?4)
         ORDER BY {SCORE} DESC, key LIMIT ?5"
    );
    let starts: Vec<String> = (1..=names.len())
        .map(|n| {
            format!(
                "SELECT key, match_name, {SCORE} AS score FROM {table}
                 WHERE match_name >= ?{n} AND match_name < ?{n} || '{}'",
                char::MAX
            )
        })
        .collect();
    let starts = format!(
        "SELECT key FROM ({}) ORDER BY score DESC, match_name, key LIMIT ?5",
        starts.join(" UNION ")
    );
    let rest = format!(
        "SELECT t.key FROM {table}_search CROSS JOIN {table} t ON t.key = {table}_search.rowid
         WHERE {table}_search MATCH ?1 ORDER BY {SCORE} DESC, t.key LIMIT ?2"
    );
    let words = [expression];
    for (sql, texts) in [(exact, &names[..]), (starts, &names), (rest, &words)] {
        // Each round finds the rows of the rounds before it again.
        let most = limit + found.len() as i64;
        let texts = texts.iter().map(|t| t as &dyn ToSql);
        let mut stmt = conn.prepare_cached(&sql)?;
        let params = params_from_iter(texts.chain([&most as &dyn ToSql]));
        for key in stmt.query_map(params, |r| r.get(0))? {
            let key = key?;
            if seen.insert(key) {
                found.push(key);
            }
        }
        if found.len() as i64 >= limit {
            break;
        }
    }
    found.truncate(limit as usize);
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Library, Sort};

    /// A list that SQLite sorts looks right in a small test and takes far too
    /// long in a large library.
    #[test]
    fn every_order_is_read_from_its_index() {
        let folder = tempfile::tempdir().unwrap();
        let library = Library::open(&folder.path().join("library.db")).unwrap();
        let sorts = [
            Sort::Name,
            Sort::Artist,
            Sort::Year,
            Sort::Added,
            Sort::PlayCount,
            Sort::LastPlayed,
        ];
        let narrow = Filter {
            years: Some((1990, 2000)),
            lossless: true,
            ..Filter::default()
        };
        for kind in [Kind::Track, Kind::Album, Kind::Artist, Kind::Playlist] {
            for sort in sorts {
                for descending in [false, true] {
                    for favorites in [false, true] {
                        for filter in [&Filter::default(), &narrow] {
                            let filter = Filter {
                                favorites,
                                ..filter.clone()
                            };
                            let query = Query {
                                sort,
                                descending,
                                filter,
                            };
                            let plan = library.read(|conn| plan(conn, kind, &query)).unwrap();
                            let good = plan.contains("COVERING INDEX") && !plan.contains("TEMP");
                            assert!(good, "{kind:?} {query:?}: {plan}");
                        }
                    }
                }
            }
        }
    }

    fn plan(conn: &Connection, kind: Kind, query: &Query) -> Result<String> {
        let mut list = List::new(conn, kind, query)?;
        list.members = Members::All;
        let sql = format!(
            "EXPLAIN QUERY PLAN SELECT t.key FROM {} ORDER BY {}",
            list.source(),
            list.order.order_by()
        );
        let mut stmt = conn.prepare(&sql)?;
        let steps = stmt.query_map([], |r| r.get::<_, String>("detail"))?;
        Ok(steps.collect::<Result<Vec<_>>>()?.join("; "))
    }
}
