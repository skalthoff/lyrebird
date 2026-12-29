//! One index for every order a list can have, so that no list is ever sorted.

use crate::{Kind, Sort};

/// An order, and with it the index that serves it. The index holds the
/// columns that filters look at too, so a list is read from it alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Order {
    kind: Kind,
    lead: &'static str,
    descending: bool,
    favorites: bool,
}

impl Order {
    pub(crate) fn new(kind: Kind, sort: Sort, descending: bool, favorites: bool) -> Self {
        let lead = match (kind, sort) {
            (Kind::Playlist, _) | (_, Sort::Name) => "name_key",
            (_, Sort::PlayCount) => "play_count",
            (_, Sort::LastPlayed) => "last_played",
            (Kind::Artist, _) => "name_key",
            (_, Sort::Artist) => "artist_key",
            (_, Sort::Year) => "year",
            (_, Sort::Added) => "added_at",
        };
        Self {
            kind,
            lead,
            descending,
            favorites: favorites && kind != Kind::Playlist,
        }
    }

    pub(crate) fn all(kind: Kind) -> Vec<Self> {
        let mut orders = Vec::new();
        for sort in [
            Sort::Name,
            Sort::Artist,
            Sort::Year,
            Sort::Added,
            Sort::PlayCount,
            Sort::LastPlayed,
        ] {
            for descending in [false, true] {
                for favorites in [false, true] {
                    let order = Self::new(kind, sort, descending, favorites);
                    if !orders.iter().any(|o: &Self| o.index() == order.index()) {
                        orders.push(order);
                    }
                }
            }
        }
        orders
    }

    /// What decides between rows that tie. An album's tracks stay together
    /// and in playing order. For the sorts where most of a library ties,
    /// that is all, because `place` makes for a small index that a growing
    /// library only appends to.
    fn ties(self) -> &'static [&'static str] {
        match (self.kind, self.lead) {
            (Kind::Track, "name_key") => &["artist_key", "place"],
            (Kind::Track, "artist_key") => &["album_year", "album_key", "place"],
            (Kind::Track, "year") => &["artist_key", "album_year", "album_key", "place"],
            (Kind::Track, _) => &["place"],
            (Kind::Album, "name_key") => &["artist_key", "year"],
            (Kind::Album, "artist_key") => &["year", "name_key"],
            (Kind::Album, "year") => &["artist_key", "name_key"],
            (Kind::Album, _) => &["artist_key", "year", "name_key"],
            (Kind::Artist | Kind::Playlist, "name_key") => &[],
            (Kind::Artist | Kind::Playlist, _) => &["name_key"],
        }
    }

    /// Names hardly ever tie, so their index is read backwards. The others
    /// need one for each direction, or the latest year first would play every
    /// album from its last track to its first.
    fn is_reversed(self) -> bool {
        self.descending && self.lead == "name_key"
    }

    /// Whether the index itself runs from the highest value to the lowest.
    fn is_descending_index(self) -> bool {
        self.descending && !self.is_reversed()
    }

    fn columns(self) -> Vec<&'static str> {
        let mut columns = vec![self.lead];
        columns.extend(self.ties());
        let filtered: &[_] = match self.kind {
            Kind::Track => &["year", "quality"],
            Kind::Album => &["year"],
            Kind::Artist | Kind::Playlist => &[],
        };
        for column in filtered {
            if !columns.contains(column) {
                columns.push(column);
            }
        }
        columns
    }

    pub(crate) fn index(self) -> String {
        let direction = if self.is_descending_index() {
            "_desc"
        } else {
            ""
        };
        let part = if self.favorites { "_favorites" } else { "" };
        format!("{}_by_{}{direction}{part}", self.kind.table(), self.lead)
    }

    pub(crate) fn create_index(self) -> String {
        let columns = self.columns();
        let (lead, rest) = (columns[0], &columns[1..]);
        let direction = if self.is_descending_index() {
            " DESC"
        } else {
            ""
        };
        let rest: String = rest.iter().map(|c| format!(", {c}")).collect();
        let part = if self.favorites {
            " WHERE favorite = 1"
        } else {
            ""
        };
        let (index, table) = (self.index(), self.kind.table());
        format!("CREATE INDEX {index} ON {table}({lead}{direction}{rest}){part}")
    }

    /// Complete, so that a page never repeats a row of the one before.
    pub(crate) fn order_by(self) -> String {
        let mut columns = self.columns();
        columns.push("key");
        let terms = columns.iter().enumerate().map(|(n, column)| {
            let down = self.descending && (n == 0 || self.is_reversed());
            format!("t.{column}{}", if down { " DESC" } else { "" })
        });
        terms.collect::<Vec<_>>().join(", ")
    }
}
