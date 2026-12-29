//! The server's push channel. It only says that something changed; the sync
//! asks what.

use lyre_model::{ItemId, UserData};

use crate::Client;

#[derive(Debug, Clone, PartialEq)]
pub enum SocketEvent {
    /// Connected, for the first time or again. Changes may have been missed.
    Connected,
    Disconnected,
    LibraryChanged {
        added: Vec<ItemId>,
        updated: Vec<ItemId>,
        removed: Vec<ItemId>,
    },
    UserDataChanged(Vec<(ItemId, UserData)>),
}

/// Reconnects by itself, with backoff, until dropped.
pub struct Socket {}

impl Socket {
    pub fn connect(_client: Client, _on_event: Box<dyn Fn(SocketEvent) + Send + Sync>) -> Self {
        todo!()
    }
}
