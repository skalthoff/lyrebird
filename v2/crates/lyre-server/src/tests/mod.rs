mod api;
mod cache;
mod files;
mod socket;

use std::time::Duration;

use lyre_model::ItemId;

use crate::http::Pace;
use crate::{Account, Client, Credentials};

pub const TOKEN: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f0";
pub const USER: &str = "00000000000000000000000000000001";

pub fn id(n: u8) -> ItemId {
    ItemId([n; 16])
}

pub fn credentials() -> Credentials {
    Credentials {
        device_id: "device-1".into(),
        device_name: "Simon’s \"big\" Mac".into(),
        version: "2.0".into(),
    }
}

pub fn account(server_url: &str) -> Account {
    Account {
        server_url: server_url.into(),
        server_id: "server".into(),
        user_id: USER.parse().unwrap(),
        user_name: "listener".into(),
        token: TOKEN.into(),
    }
}

pub fn client(server_url: &str) -> Client {
    client_with_patience(server_url, Duration::from_secs(20))
}

pub fn client_with_patience(server_url: &str, stall: Duration) -> Client {
    let pace = Pace {
        connect: Duration::from_secs(5),
        stall,
        backoff: Duration::from_millis(5),
    };
    Client::with_pace(account(server_url), &credentials(), pace).unwrap()
}

/// Asks until it is true, or fails after some seconds.
pub async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..500 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never happened: {what}");
}
