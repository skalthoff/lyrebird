//! The queue: one list, one owner, pure.
//!
//! Every row has its own id, so the same track can be queued twice. Shuffle
//! really reorders what is still to come, and turning it off restores the
//! original order.
//!
//! A method that moves to another row returns it. When there is none it
//! returns None and stays where it is.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};

use lyre_engine::EntryId;
use lyre_model::ItemId;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub entry: EntryId,
    pub track: ItemId,
    /// Put there by "play next" or "add to queue", not by what it was played
    /// from.
    pub by_hand: bool,
}

#[derive(Debug, Clone)]
enum Place {
    At(usize),
    /// Just before `next`, with no current row in the list: the queue is
    /// empty, or the row that is playing was removed.
    Before {
        next: usize,
        playing: Option<Row>,
    },
}

/// Ids count up for the life of a queue. Start over with `replace`, not with a
/// new queue, so that they never repeat within a session.
#[derive(Debug, Clone)]
pub struct Queue {
    rows: Vec<Row>,
    place: Place,
    /// "Play next" rows whose turn hasn't come yet.
    waiting: HashSet<EntryId>,
    /// While shuffle is on, the order to restore. Ids of removed rows stay in
    /// it, which is how a removed row that still plays keeps its place.
    original: Option<Vec<EntryId>>,
    repeat: Repeat,
    last_id: u64,
    random: u64,
}

impl Default for Queue {
    /// Shuffles differently every time.
    fn default() -> Self {
        Self::with_seed(RandomState::new().hash_one(0))
    }
}

impl Queue {
    /// Shuffles the same way for the same seed.
    pub fn with_seed(seed: u64) -> Self {
        Self {
            rows: Vec::new(),
            place: Place::Before {
                next: 0,
                playing: None,
            },
            waiting: HashSet::new(),
            original: None,
            repeat: Repeat::Off,
            last_id: 0,
            random: seed,
        }
    }

    /// Starts over with these tracks at `start`. With shuffle on, the track at
    /// `start` plays first and the rest is shuffled behind it. Shuffle and
    /// repeat stay as they are. A `start` past the end means the last track.
    pub fn replace(&mut self, tracks: &[ItemId], start: usize) {
        self.rows = self.new_rows(tracks, false);
        self.waiting.clear();
        let Some(last) = self.rows.len().checked_sub(1) else {
            self.original = self.original.is_some().then(Vec::new);
            self.place = Place::Before {
                next: 0,
                playing: None,
            };
            return;
        };
        let start = start.min(last);
        self.place = Place::At(start);
        if self.original.is_some() {
            self.original = Some(self.rows.iter().map(|row| row.entry).collect());
            self.rows.swap(0, start);
            self.place = Place::At(0);
            self.shuffle_from(1);
        }
    }

    /// Starts over with what `rows` and `unshuffled` gave before a restart.
    /// Shuffle is on if there is an order to restore.
    pub fn restore(&mut self, tracks: &[ItemId], current: usize, unshuffled: Option<&[usize]>) {
        self.original = None;
        self.replace(tracks, current);
        let Some(order) = unshuffled else {
            return;
        };
        let mut original: Vec<EntryId> = Vec::with_capacity(self.rows.len());
        let mut left: Vec<Option<EntryId>> = self.rows.iter().map(|r| Some(r.entry)).collect();
        // A row that isn't named, or is named twice, must not get lost.
        let named = order.iter().filter_map(|i| left.get_mut(*i)?.take());
        original.extend(named);
        original.extend(left.into_iter().flatten());
        self.original = Some(original);
    }

    /// While shuffle is on, the order to restore, as indexes into `rows`,
    /// which is a stretch of the queue.
    pub fn unshuffled(&self, rows: &[Row]) -> Option<Vec<usize>> {
        let original = self.original.as_ref()?;
        let index: HashMap<EntryId, usize> =
            rows.iter().enumerate().map(|(i, r)| (r.entry, i)).collect();
        Some(
            original
                .iter()
                .filter_map(|id| index.get(id).copied())
                .collect(),
        )
    }

    /// Straight after the current track, behind any already added this way.
    /// If there is no current track, the next one to come becomes it.
    pub fn play_next(&mut self, tracks: &[ItemId]) {
        let rows = self.new_rows(tracks, true);
        let ids = rows.iter().map(|row| row.entry);
        let at = self.after_waiting();
        let row_above = at.checked_sub(1).map(|i| &self.rows[i]);
        let row_above = if at == self.following() {
            self.current().or(row_above)
        } else {
            row_above
        };
        let above = row_above.map(|row| row.entry);
        if let Some(original) = &mut self.original {
            let position = original.iter().position(|id| Some(*id) == above);
            let to = position.map_or(0, |i| i + 1);
            original.splice(to..to, ids.clone());
        }
        self.waiting.extend(ids);
        self.rows.splice(at..at, rows);
        self.settle();
    }

    /// Behind everything else, whether shuffle is on or not. If there is no
    /// current track, the next one to come becomes it.
    pub fn append(&mut self, tracks: &[ItemId]) {
        let rows = self.new_rows(tracks, true);
        if let Some(original) = &mut self.original {
            original.extend(rows.iter().map(|row| row.entry));
        }
        self.rows.extend(rows);
        self.settle();
    }

    /// The row that is playing, even if it was removed from the list since.
    pub fn current(&self) -> Option<&Row> {
        match &self.place {
            Place::At(i) => self.rows.get(*i),
            Place::Before { playing, .. } => playing.as_ref(),
        }
    }

    /// What follows on its own when the current track ends.
    pub fn upcoming(&self) -> Option<&Row> {
        self.upcoming_index().map(|i| &self.rows[i])
    }

    /// The track ended by itself. Repeat-one stays on it. When a removed row
    /// ends and nothing follows, there is no current row any more.
    pub fn advance(&mut self) -> Option<&Row> {
        if let Some(next) = self.upcoming_index() {
            return self.go_to(next);
        }
        if let Place::Before { playing, .. } = &mut self.place {
            *playing = None;
        }
        None
    }

    /// The listener pressed next. Repeat-one moves on.
    pub fn skip_next(&mut self) -> Option<&Row> {
        self.next_index().and_then(|next| self.go_to(next))
    }

    /// The row above. At the top, the last row if everything repeats.
    pub fn skip_previous(&mut self) -> Option<&Row> {
        let (Place::At(i) | Place::Before { next: i, .. }) = self.place;
        let wrapped = if self.repeat == Repeat::All {
            self.rows.len()
        } else {
            0
        };
        let below = if i > 0 { i } else { wrapped };
        below.checked_sub(1).and_then(|i| self.go_to(i))
    }

    pub fn jump(&mut self, entry: EntryId) -> Option<&Row> {
        self.index_of(entry).and_then(|i| self.go_to(i))
    }

    /// Removing the current row leaves it playing; the next one follows, even
    /// with repeat-one.
    pub fn remove(&mut self, entries: &[EntryId]) {
        let entries: HashSet<EntryId> = entries.iter().copied().collect();
        let stays = |row: &Row| !entries.contains(&row.entry);
        let kept_above = |i: usize| self.rows[..i].iter().filter(|row| stays(row)).count();
        self.place = match &self.place {
            Place::At(i) if stays(&self.rows[*i]) => Place::At(kept_above(*i)),
            Place::At(i) => Place::Before {
                next: kept_above(*i),
                playing: Some(self.rows[*i].clone()),
            },
            Place::Before { next, playing } => Place::Before {
                next: kept_above(*next),
                playing: playing.clone(),
            },
        };
        self.rows.retain(stays);
        self.waiting.retain(|entry| !entries.contains(entry));
    }

    /// Moves a row to just before `before`, or to the end. The current row
    /// stays current. With shuffle on, this changes the shuffled order only.
    pub fn move_before(&mut self, entry: EntryId, before: Option<EntryId>) {
        let target = match before {
            Some(before) => self.index_of(before),
            None => Some(self.rows.len()),
        };
        let (Some(from), Some(target)) = (self.index_of(entry), target) else {
            return;
        };
        if from == target {
            return;
        }
        let row = self.rows.remove(from);
        let to = target - usize::from(from < target);
        self.rows.insert(to, row);
        match &mut self.place {
            Place::At(i) if *i == from => *i = to,
            Place::At(i) => {
                *i -= usize::from(from < *i);
                *i += usize::from(to <= *i);
            }
            // A row moved to exactly this place is one that is still to come.
            Place::Before { next, .. } => {
                *next -= usize::from(from < *next);
                *next += usize::from(to < *next);
            }
        }
    }

    pub fn clear_upcoming(&mut self) {
        for row in self.rows.drain(self.following()..) {
            self.waiting.remove(&row.entry);
        }
    }

    /// Turning it on reorders what is still to come, except "play next" rows
    /// straight after the current one, which keep their promise. Turning it
    /// off puts every row back and carries on from the current one.
    pub fn set_shuffle(&mut self, on: bool) {
        if on == self.shuffle() {
            return;
        }
        if let Some(original) = self.original.take() {
            self.put_back(&original);
            return;
        }
        let mut original: Vec<EntryId> = self.rows.iter().map(|row| row.entry).collect();
        if let Place::Before {
            next,
            playing: Some(row),
        } = &self.place
        {
            original.insert(*next, row.entry);
        }
        self.original = Some(original);
        self.shuffle_from(self.after_waiting());
    }

    pub fn shuffle(&self) -> bool {
        self.original.is_some()
    }

    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.repeat = repeat;
    }

    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    /// Everything, in play order, with the index of the current row. No index
    /// when the queue is empty or the current row was removed.
    pub fn rows(&self) -> (&[Row], Option<usize>) {
        let index = match self.place {
            Place::At(i) => Some(i),
            Place::Before { .. } => None,
        };
        (&self.rows, index)
    }

    fn new_rows(&mut self, tracks: &[ItemId], by_hand: bool) -> Vec<Row> {
        let row = |track: &ItemId| {
            self.last_id += 1;
            Row {
                entry: EntryId(self.last_id),
                track: *track,
                by_hand,
            }
        };
        tracks.iter().map(row).collect()
    }

    fn index_of(&self, entry: EntryId) -> Option<usize> {
        self.rows.iter().position(|row| row.entry == entry)
    }

    fn go_to(&mut self, index: usize) -> Option<&Row> {
        let row = self.rows.get(index)?;
        self.place = Place::At(index);
        self.waiting.remove(&row.entry);
        Some(row)
    }

    /// Makes the following row current if none is, without starting anything.
    fn settle(&mut self) {
        if self.current().is_none() {
            self.go_to(self.following());
        }
    }

    /// The first index below the current row; past the end if it is the last.
    fn following(&self) -> usize {
        match self.place {
            Place::At(i) => i + 1,
            Place::Before { next, .. } => next,
        }
    }

    /// Below the "play next" rows that directly follow the current one.
    fn after_waiting(&self) -> usize {
        let from = self.following();
        let waits = |row: &&Row| self.waiting.contains(&row.entry);
        from + self.rows[from..].iter().take_while(waits).count()
    }

    fn next_index(&self) -> Option<usize> {
        let next = self.following();
        if next < self.rows.len() {
            Some(next)
        } else if self.repeat == Repeat::All && !self.rows.is_empty() {
            Some(0)
        } else {
            None
        }
    }

    fn upcoming_index(&self) -> Option<usize> {
        match (self.repeat, &self.place) {
            (Repeat::One, Place::At(i)) => Some(*i),
            _ => self.next_index(),
        }
    }

    fn put_back(&mut self, original: &[EntryId]) {
        let anchor = match &self.place {
            Place::Before {
                next,
                playing: None,
            } => self.rows.get(*next),
            _ => self.current(),
        };
        let anchor = anchor.map(|row| row.entry);
        let drained = self.rows.drain(..).map(|row| (row.entry, row));
        let mut rows: HashMap<EntryId, Row> = drained.collect();
        let mut index = None;
        for entry in original {
            if Some(*entry) == anchor {
                index = Some(self.rows.len());
            }
            self.rows.extend(rows.remove(entry));
        }
        let (Place::At(i) | Place::Before { next: i, .. }) = &mut self.place;
        *i = index.unwrap_or(self.rows.len());
    }

    /// Fisher-Yates.
    fn shuffle_from(&mut self, from: usize) {
        for last in (from + 1..self.rows.len()).rev() {
            let count = (last - from + 1) as u128;
            let pick = (u128::from(self.next_random()) * count) >> 64;
            self.rows.swap(last, from + pick as usize);
        }
    }

    /// SplitMix64.
    fn next_random(&mut self) -> u64 {
        self.random = self.random.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.random;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(n: u8) -> ItemId {
        ItemId([n; 16])
    }

    fn tracks(numbers: impl IntoIterator<Item = u8>) -> Vec<ItemId> {
        numbers.into_iter().map(track).collect()
    }

    fn playing(numbers: impl IntoIterator<Item = u8>, start: usize) -> Queue {
        let mut queue = Queue::with_seed(1);
        queue.replace(&tracks(numbers), start);
        queue
    }

    fn order(queue: &Queue) -> Vec<u8> {
        queue.rows().0.iter().map(|row| row.track.0[0]).collect()
    }

    fn number(row: Option<&Row>) -> Option<u8> {
        row.map(|row| row.track.0[0])
    }

    /// The id of the first row with this track.
    fn entry(queue: &Queue, n: u8) -> EntryId {
        let rows = queue.rows().0;
        let row = rows.iter().find(|row| row.track == track(n));
        row.expect("the track is in the queue").entry
    }

    #[test]
    fn plays_through_and_stops_at_the_end() {
        let mut queue = playing([1, 2, 3], 1);
        assert_eq!(number(queue.current()), Some(2));
        assert_eq!(number(queue.upcoming()), Some(3));
        assert_eq!(number(queue.advance()), Some(3));
        assert_eq!(queue.upcoming(), None);
        assert_eq!(queue.advance(), None);
        assert_eq!(queue.skip_next(), None);
        assert_eq!(number(queue.current()), Some(3));

        queue.append(&tracks([4]));
        assert_eq!(number(queue.advance()), Some(4));
        assert_eq!(number(queue.skip_previous()), Some(3));
    }

    #[test]
    fn repeat_modes() {
        let mut queue = playing([1, 2], 1);
        queue.set_repeat(Repeat::All);
        assert_eq!(number(queue.upcoming()), Some(1));
        assert_eq!(number(queue.advance()), Some(1));
        assert_eq!(number(queue.skip_previous()), Some(2));
        assert_eq!(number(queue.skip_next()), Some(1));

        queue.set_repeat(Repeat::One);
        assert_eq!(number(queue.upcoming()), Some(1));
        assert_eq!(number(queue.advance()), Some(1));
        assert_eq!(number(queue.skip_next()), Some(2));
        assert_eq!(queue.skip_next(), None);
        assert_eq!(number(queue.advance()), Some(2));
    }

    #[test]
    fn play_next_keeps_the_order_it_was_asked_in() {
        let mut queue = playing([1, 2, 3], 0);
        queue.append(&tracks([9]));
        queue.play_next(&tracks([4, 5]));
        queue.play_next(&tracks([6]));
        assert_eq!(order(&queue), [1, 4, 5, 6, 2, 3, 9]);
        let by_hand: Vec<bool> = queue.rows().0.iter().map(|row| row.by_hand).collect();
        assert_eq!(by_hand, [false, true, true, true, false, false, true]);

        queue.advance();
        queue.play_next(&tracks([7]));
        assert_eq!(order(&queue), [1, 4, 5, 6, 7, 2, 3, 9]);
    }

    #[test]
    fn play_next_goes_before_rows_added_to_the_end() {
        let mut queue = playing([1], 0);
        queue.append(&tracks([2]));
        queue.play_next(&tracks([3]));
        assert_eq!(order(&queue), [1, 3, 2]);
    }

    #[test]
    fn rows_added_to_an_empty_queue_are_ready_to_play() {
        for add in [Queue::append, Queue::play_next] {
            let mut queue = Queue::default();
            add(&mut queue, &[]);
            assert_eq!(queue.advance(), None);
            assert_eq!(queue.current(), None);
            add(&mut queue, &tracks([1, 2]));
            assert_eq!(number(queue.current()), Some(1));
            assert_eq!(number(queue.advance()), Some(2));

            queue.remove(&[entry(&queue, 2)]);
            add(&mut queue, &tracks([3]));
            assert_eq!(number(queue.current()), Some(2));
            assert_eq!(number(queue.advance()), Some(3));

            queue.remove(&[entry(&queue, 3)]);
            assert_eq!(queue.advance(), None);
            add(&mut queue, &tracks([4]));
            assert_eq!(number(queue.current()), Some(4));

            queue.replace(&[], 3);
            assert_eq!(queue.rows(), (&[][..], None));
            assert_eq!(queue.current(), None);
        }
    }

    #[test]
    fn a_removed_current_row_plays_on_and_the_next_one_follows() {
        let mut queue = playing([1, 2, 3, 4], 1);
        queue.set_repeat(Repeat::One);
        queue.remove(&[entry(&queue, 1), entry(&queue, 2)]);
        assert_eq!(order(&queue), [3, 4]);
        assert_eq!(queue.rows().1, None);
        assert_eq!(number(queue.current()), Some(2));
        assert_eq!(number(queue.advance()), Some(3));

        queue.remove(&[entry(&queue, 3), entry(&queue, 4)]);
        assert_eq!(number(queue.current()), Some(3));
        assert_eq!(queue.advance(), None);
        assert_eq!(queue.current(), None);
    }

    #[test]
    fn moving_rows_never_changes_what_plays() {
        let mut queue = playing([1, 2, 3, 4], 1);
        let [one, two, four] = [1, 2, 4].map(|n| entry(&queue, n));
        queue.move_before(four, Some(one));
        assert_eq!(order(&queue), [4, 1, 2, 3]);
        queue.move_before(one, None);
        assert_eq!(order(&queue), [4, 2, 3, 1]);
        queue.move_before(two, Some(one));
        assert_eq!(order(&queue), [4, 3, 2, 1]);
        assert_eq!(queue.rows().1, Some(2));
        assert_eq!(number(queue.upcoming()), Some(1));
        queue.move_before(two, Some(EntryId(999)));
        queue.move_before(two, Some(two));
        assert_eq!(order(&queue), [4, 3, 2, 1]);
    }

    #[test]
    fn shuffle_starts_with_the_chosen_track_and_keeps_the_rest() {
        let mut queue = Queue::with_seed(5);
        queue.set_shuffle(true);
        queue.replace(&tracks(0..50), 20);
        assert_eq!(queue.rows().1, Some(0));
        let shuffled = order(&queue);
        assert_eq!(shuffled[0], 20);
        assert!(!shuffled[1..].is_sorted());
        let mut sorted = shuffled;
        sorted.sort();
        assert!(sorted.into_iter().eq(0..50));

        queue.set_shuffle(false);
        assert!(order(&queue).into_iter().eq(0..50));
        assert_eq!(queue.rows().1, Some(20));
    }

    #[test]
    fn turning_shuffle_on_leaves_the_past_and_play_next_alone() {
        let mut queue = playing(0..50, 10);
        queue.play_next(&tracks([100, 101]));
        queue.set_shuffle(true);
        let shuffled = order(&queue);
        assert!(shuffled[..11].iter().copied().eq(0..11));
        assert_eq!(shuffled[11..13], [100, 101]);
        assert!(!shuffled[13..].is_sorted());

        queue.play_next(&tracks([102]));
        queue.append(&tracks([103]));
        assert_eq!(order(&queue)[11..14], [100, 101, 102]);
        assert_eq!(order(&queue).last(), Some(&103));

        queue.set_shuffle(false);
        let expected = (0..11).chain([100, 101, 102]).chain(11..50).chain([103]);
        assert!(order(&queue).into_iter().eq(expected));
    }

    #[test]
    fn a_removed_row_that_still_plays_keeps_its_place_through_shuffle() {
        let mut queue = playing(0..50, 10);
        queue.set_shuffle(true);
        queue.remove(&[entry(&queue, 10)]);
        queue.set_shuffle(false);
        assert_eq!(number(queue.current()), Some(10));
        assert_eq!(number(queue.advance()), Some(11));

        queue.remove(&[entry(&queue, 11)]);
        queue.set_shuffle(true);
        queue.set_shuffle(false);
        assert_eq!(number(queue.advance()), Some(12));
    }

    #[test]
    fn what_was_to_come_still_comes_when_nothing_is_current() {
        let mut queue = playing([1, 2, 3], 2);
        queue.set_shuffle(true);
        queue.remove(&[entry(&queue, 3)]);
        assert_eq!(queue.advance(), None);
        queue.move_before(entry(&queue, 1), None);
        assert_eq!(number(queue.upcoming()), Some(1));
        queue.set_shuffle(false);
        assert_eq!(order(&queue), [1, 2]);
        assert_eq!(number(queue.upcoming()), Some(1));
    }

    #[test]
    fn every_order_is_equally_likely() {
        const ROUNDS: usize = 12_000;
        let mut queue = Queue::with_seed(3);
        queue.set_shuffle(true);
        let mut seen: HashMap<Vec<u8>, usize> = HashMap::new();
        for _ in 0..ROUNDS {
            queue.replace(&tracks(0..5), 0);
            *seen.entry(order(&queue)).or_default() += 1;
        }
        assert_eq!(seen.len(), 24);
        for (order, count) in seen {
            assert!((400..600).contains(&count), "{order:?}: {count}");
        }
    }

    #[test]
    fn two_queues_shuffle_differently() {
        let [a, b] = [(); 2].map(|()| {
            let mut queue = Queue::default();
            queue.set_shuffle(true);
            queue.replace(&tracks(0..100), 0);
            order(&queue)
        });
        assert_ne!(a, b);
    }

    /// The same rules written the slow, obvious way: what has played, what
    /// plays and what is to come are three lists.
    #[derive(Default)]
    struct Model {
        past: Vec<Item>,
        now: Option<Now>,
        future: Vec<Item>,
        original: Option<Vec<EntryId>>,
        repeat: Repeat,
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Item {
        row: Row,
        waiting: bool,
    }

    #[derive(Clone)]
    struct Now {
        item: Item,
        listed: bool,
    }

    enum Slot {
        Row(Item),
        Now(Option<Now>),
    }

    impl Model {
        fn listed(&self) -> Vec<Item> {
            let now = self.now.iter().filter(|now| now.listed);
            let now = now.map(|now| now.item.clone());
            let past = self.past.iter().cloned();
            past.chain(now).chain(self.future.iter().cloned()).collect()
        }

        fn play(&mut self, mut item: Item) -> Option<EntryId> {
            item.waiting = false;
            let entry = item.row.entry;
            self.now = Some(Now { item, listed: true });
            Some(entry)
        }

        fn next(&mut self, ended: bool) -> Option<EntryId> {
            let stays = ended && self.repeat == Repeat::One;
            if let Some(now) = self.now.as_ref().filter(|now| stays && now.listed) {
                return Some(now.item.row.entry);
            }
            if self.future.is_empty() {
                if self.repeat != Repeat::All || self.listed().is_empty() {
                    if ended && self.now.as_ref().is_some_and(|now| !now.listed) {
                        self.now = None;
                    }
                    return None;
                }
                self.future = self.listed();
                self.past.clear();
            } else if let Some(now) = self.now.take().filter(|now| now.listed) {
                self.past.push(now.item);
            }
            let item = self.future.remove(0);
            self.play(item)
        }

        fn previous(&mut self) -> Option<EntryId> {
            if self.past.is_empty() {
                if self.repeat != Repeat::All || self.listed().is_empty() {
                    return None;
                }
                self.past = self.listed();
                self.future.clear();
            } else if let Some(now) = self.now.take().filter(|now| now.listed) {
                self.future.insert(0, now.item);
            }
            let item = self.past.pop()?;
            self.play(item)
        }

        fn jump(&mut self, entry: EntryId) -> Option<EntryId> {
            let mut all = self.listed();
            let at = all.iter().position(|item| item.row.entry == entry)?;
            self.future = all.split_off(at + 1);
            let item = all.pop()?;
            self.past = all;
            self.play(item)
        }

        fn remove(&mut self, entries: &[EntryId]) {
            let stays = |item: &Item| !entries.contains(&item.row.entry);
            self.past.retain(stays);
            self.future.retain(stays);
            if let Some(now) = &mut self.now {
                now.listed &= stays(&now.item);
            }
        }

        fn move_before(&mut self, entry: EntryId, before: Option<EntryId>) {
            let listed = self.listed();
            let known = |id| listed.iter().any(|item| item.row.entry == id);
            if !known(entry) || !before.is_none_or(known) || before == Some(entry) {
                return;
            }
            let mut slots: Vec<Slot> = self.past.drain(..).map(Slot::Row).collect();
            slots.push(Slot::Now(self.now.take()));
            slots.extend(self.future.drain(..).map(Slot::Row));
            let find = |slots: &[Slot], entry: EntryId| {
                slots.iter().position(|slot| match slot {
                    Slot::Row(item) => item.row.entry == entry,
                    Slot::Now(now) => now
                        .as_ref()
                        .is_some_and(|now| now.listed && now.item.row.entry == entry),
                })
            };
            let from = find(&slots, entry).expect("known");
            let slot = slots.remove(from);
            let to = before.map_or(slots.len(), |id| find(&slots, id).expect("known"));
            slots.insert(to, slot);
            let mut passed = false;
            for slot in slots {
                match slot {
                    Slot::Now(now) => {
                        self.now = now;
                        passed = true;
                    }
                    Slot::Row(item) if passed => self.future.push(item),
                    Slot::Row(item) => self.past.push(item),
                }
            }
        }

        fn waiting(&self) -> usize {
            self.future.iter().take_while(|item| item.waiting).count()
        }

        fn play_next(&mut self, new: Vec<Item>) {
            let at = self.waiting();
            let now = self.now.as_ref().map(|now| &now.item);
            let above = match at {
                0 => now.or(self.past.last()),
                _ => self.future.get(at - 1),
            };
            let above = above.map(|item| item.row.entry);
            if let Some(original) = &mut self.original {
                let split = original.iter().position(|id| Some(*id) == above);
                let tail = original.split_off(split.map_or(0, |i| i + 1));
                original.extend(new.iter().map(|item| item.row.entry));
                original.extend(tail);
            }
            let tail = self.future.split_off(at);
            self.future.extend(new);
            self.future.extend(tail);
            self.settle();
        }

        fn append(&mut self, new: Vec<Item>) {
            if let Some(original) = &mut self.original {
                original.extend(new.iter().map(|item| item.row.entry));
            }
            self.future.extend(new);
            self.settle();
        }

        fn settle(&mut self) {
            if self.now.is_none() && !self.future.is_empty() {
                let item = self.future.remove(0);
                self.play(item);
            }
        }

        /// Takes over the order the queue chose for the rows from `from` on,
        /// once it has proved to hold the same rows.
        fn adopt(&mut self, from: usize, rows: &[Row]) {
            let chosen = &rows[rows.len() - (self.future.len() - from)..];
            let mut loose = self.future.split_off(from);
            for row in chosen {
                let found = loose.iter().position(|item| item.row == *row);
                let found = found.expect("shuffle keeps every row");
                self.future.push(loose.remove(found));
            }
        }

        fn shuffle_on(&mut self, rows: &[Row]) {
            let past = self.past.iter().map(|item| item.row.entry);
            let now = self.now.iter().map(|now| now.item.row.entry);
            let future = self.future.iter().map(|item| item.row.entry);
            self.original = Some(past.chain(now).chain(future).collect());
            self.adopt(self.waiting(), rows);
        }

        fn shuffle_off(&mut self, original: Vec<EntryId>) {
            let place = |id: EntryId| original.iter().position(|other| *other == id);
            let first = self.future.first().map(|item| item.row.entry);
            let here = match &self.now {
                Some(now) => Some(now.item.row.entry),
                None => first,
            };
            let here = here.and_then(place).unwrap_or(usize::MAX);
            let mut items = self.listed();
            items.sort_by_key(|item| place(item.row.entry));
            let entry_now = self.now.as_ref().map(|now| now.item.row.entry);
            items.retain(|item| Some(item.row.entry) != entry_now);
            (self.past, self.future) = items
                .into_iter()
                .partition(|item| place(item.row.entry).is_some_and(|at| at < here));
        }
    }

    #[test]
    fn random_operations_match_the_model() {
        for seed in 0..200 {
            compare_with_model(seed);
        }
    }

    fn compare_with_model(seed: u64) {
        let mut dice = Queue::with_seed(seed ^ 0xdead_beef);
        let mut roll = |sides: usize| (dice.next_random() % sides as u64) as usize;
        let mut queue = Queue::with_seed(seed);
        let mut model = Model::default();
        let mut used: HashSet<EntryId> = HashSet::new();

        for step in 0..1_000 {
            let context = format!("seed {seed}, step {step}");
            let new: Vec<ItemId> = (0..roll(5)).map(|_| track(roll(9) as u8)).collect();
            let rows = queue.rows().0;
            // Now and then an id that isn't in the list: one already gone, or
            // one that never was.
            let mut pick = || match roll(rows.len() + 1) {
                i if i < rows.len() => rows[i].entry,
                _ => EntryId(roll(2 * used.len() + 1) as u64),
            };
            let (first, second) = (pick(), pick());
            // The rows just added, as the model needs them.
            let added = |queue: &Queue, by_hand: bool| -> Vec<Item> {
                let mut rows = queue.rows().0.to_vec();
                rows.retain(|row| !used.contains(&row.entry));
                rows.sort_by_key(|row| row.entry.0);
                let found: Vec<ItemId> = rows.iter().map(|row| row.track).collect();
                assert_eq!(found, new, "{context}");
                assert!(rows.iter().all(|row| row.by_hand == by_hand), "{context}");
                let item = |row| Item {
                    row,
                    waiting: false,
                };
                rows.into_iter().map(item).collect()
            };

            let mut results = None;
            match roll(16) {
                0 => {
                    let start = roll(7);
                    queue.replace(&new, start);
                    let mut items = added(&queue, false);
                    let ids = items.iter().map(|item| item.row.entry).collect();
                    let shuffle = model.original.is_some();
                    model = Model {
                        original: shuffle.then_some(ids),
                        repeat: model.repeat,
                        ..Model::default()
                    };
                    if !items.is_empty() {
                        let mut future = items.split_off(start.min(items.len() - 1) + 1);
                        let now = items.pop().expect("not empty");
                        if shuffle {
                            items.append(&mut future);
                            model.future = items;
                            model.adopt(0, queue.rows().0);
                        } else {
                            (model.past, model.future) = (items, future);
                        }
                        model.play(now);
                    }
                }
                1 | 2 => {
                    queue.play_next(&new);
                    let mut items = added(&queue, true);
                    items.iter_mut().for_each(|item| item.waiting = true);
                    model.play_next(items);
                }
                3 => {
                    queue.append(&new);
                    let items = added(&queue, true);
                    model.append(items);
                }
                4 | 5 => {
                    let expected = queue.upcoming().cloned();
                    let row = queue.advance().cloned();
                    assert_eq!(row, expected, "{context}");
                    results = Some((row, model.next(true)));
                }
                6 => results = Some((queue.skip_next().cloned(), model.next(false))),
                7 | 8 => results = Some((queue.skip_previous().cloned(), model.previous())),
                9 => results = Some((queue.jump(first).cloned(), model.jump(first))),
                10 => {
                    queue.remove(&[first, second]);
                    model.remove(&[first, second]);
                }
                11 | 12 => {
                    let before = (roll(5) > 0).then_some(second);
                    queue.move_before(first, before);
                    model.move_before(first, before);
                }
                13 if roll(4) == 0 => {
                    queue.clear_upcoming();
                    model.future.clear();
                }
                14 => {
                    let on = roll(2) == 0;
                    queue.set_shuffle(on);
                    match model.original.take() {
                        Some(original) if !on => model.shuffle_off(original),
                        None if on => model.shuffle_on(queue.rows().0),
                        unchanged => model.original = unchanged,
                    }
                }
                15 => {
                    let repeat = [Repeat::Off, Repeat::All, Repeat::One][roll(3)];
                    queue.set_repeat(repeat);
                    model.repeat = repeat;
                }
                _ => {}
            }

            if let Some((row, entry)) = results {
                assert_eq!(row.as_ref().map(|row| row.entry), entry, "{context}");
                if row.is_some() {
                    assert_eq!(row.as_ref(), queue.current(), "{context}");
                }
            }
            let (rows, index) = queue.rows();
            let expected = model.listed();
            assert!(
                rows.iter().eq(expected.iter().map(|item| &item.row)),
                "{context}"
            );
            let now = model.now.as_ref();
            let listed = now.is_some_and(|now| now.listed);
            assert_eq!(index, listed.then_some(model.past.len()), "{context}");
            assert_eq!(queue.current(), now.map(|now| &now.item.row), "{context}");
            assert_eq!(queue.shuffle(), model.original.is_some(), "{context}");
            assert_eq!(queue.repeat(), model.repeat, "{context}");
            used.extend(rows.iter().map(|row| row.entry));
        }
        assert!(
            used.len() > 200,
            "the run added too little to mean anything"
        );
    }
}
