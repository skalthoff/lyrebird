//! The queue: one list, one owner, pure.
//!
//! Every row has its own id, so the same track can be queued twice. Shuffle
//! really reorders what is still to come, and turning it off restores the
//! original order.

use lyre_engine::EntryId;
use lyre_model::ItemId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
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

#[derive(Debug, Clone, Default)]
pub struct Queue {}

impl Queue {
    /// Starts over with these tracks at `start`. With shuffle on, the track at
    /// `start` plays first and the rest is shuffled behind it.
    pub fn replace(&mut self, _tracks: &[ItemId], _start: usize) {
        todo!()
    }

    /// Straight after the current track, behind any already added this way.
    pub fn play_next(&mut self, _tracks: &[ItemId]) {
        todo!()
    }

    pub fn append(&mut self, _tracks: &[ItemId]) {
        todo!()
    }

    pub fn current(&self) -> Option<&Row> {
        todo!()
    }

    /// What follows on its own when the current track ends.
    pub fn upcoming(&self) -> Option<&Row> {
        todo!()
    }

    /// The track ended by itself. Repeat-one stays on it.
    pub fn advance(&mut self) -> Option<&Row> {
        todo!()
    }

    /// The listener pressed next. Repeat-one moves on.
    pub fn skip_next(&mut self) -> Option<&Row> {
        todo!()
    }

    pub fn skip_previous(&mut self) -> Option<&Row> {
        todo!()
    }

    pub fn jump(&mut self, _entry: EntryId) -> Option<&Row> {
        todo!()
    }

    /// Removing the current row leaves it playing; the next one follows.
    pub fn remove(&mut self, _entries: &[EntryId]) {
        todo!()
    }

    /// Moves a row to just before `before`, or to the end.
    pub fn move_before(&mut self, _entry: EntryId, _before: Option<EntryId>) {
        todo!()
    }

    pub fn clear_upcoming(&mut self) {
        todo!()
    }

    pub fn set_shuffle(&mut self, _on: bool) {
        todo!()
    }

    pub fn shuffle(&self) -> bool {
        todo!()
    }

    pub fn set_repeat(&mut self, _repeat: Repeat) {
        todo!()
    }

    pub fn repeat(&self) -> Repeat {
        todo!()
    }

    /// Everything, in play order, with the index of the current row.
    pub fn rows(&self) -> (&[Row], Option<usize>) {
        todo!()
    }
}
