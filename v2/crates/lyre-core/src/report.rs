//! Tells the server what was listened to.
//!
//! A listen that starts while connected is reported live. One that starts
//! without a connection is kept whole and sent later, never both ways, so the
//! server counts it once.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lyre_library::Library;
use lyre_model::ItemId;
use lyre_server::{Client, ListenReport, PlaybackReport};
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;

use crate::outbox::{self, Pending};

/// How often a running listen is confirmed. Servers close a session they
/// haven't heard from for five minutes.
const EVERY: Duration = Duration::from_secs(60);

/// One listen, from its first frame to its last, across any reload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ListenId(pub u64);

#[derive(Debug, Clone, PartialEq)]
pub enum Moment {
    Started { track: ItemId, position: Duration },
    Paused { position: Duration },
    Resumed { position: Duration },
    Seeked { from: Duration, to: Duration },
    Stopped { position: Duration },
}

#[derive(Debug, Clone)]
pub struct Report {
    pub listen: ListenId,
    pub moment: Moment,
    /// Unix milliseconds, taken when it happened rather than when it is sent.
    pub at: i64,
}

impl Report {
    pub fn now(listen: ListenId, moment: Moment) -> Self {
        let at = unix_now();
        Self { listen, moment, at }
    }
}

/// In milliseconds.
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

struct Listen {
    id: ListenId,
    track: ItemId,
    session: String,
    started_at: i64,
    /// Where the running stretch began; None while paused.
    since: Option<Duration>,
    listened: Duration,
    position: Duration,
    live: bool,
}

impl Listen {
    /// Ends the running stretch at `position`.
    fn close(&mut self, position: Duration) {
        if let Some(since) = self.since.take() {
            self.listened += position.saturating_sub(since);
        }
        self.position = position;
    }

    fn playback(&self) -> PlaybackReport {
        PlaybackReport {
            track: self.track,
            play_session: self.session.clone(),
            position_ms: millis(self.position),
            paused: self.since.is_none(),
        }
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Runs until the sender is dropped.
pub async fn run(
    mut reports: mpsc::UnboundedReceiver<Report>,
    client: Client,
    library: Arc<Library>,
    wake_outbox: Arc<Notify>,
    position: impl Fn() -> Option<Duration>,
) {
    let mut current: Option<Listen> = None;
    let mut next = Instant::now() + EVERY;
    loop {
        // Only a running, live listen needs a timer.
        let ticking = current
            .as_ref()
            .is_some_and(|l| l.live && l.since.is_some());
        let report = tokio::select! {
            report = reports.recv() => report,
            () = tokio::time::sleep_until(next), if ticking => {
                next = Instant::now() + EVERY;
                if let Some(listen) = &mut current {
                    listen.position = position().unwrap_or(listen.position);
                    progress(&client, listen).await;
                }
                continue;
            }
        };
        let Some(Report {
            listen: id,
            moment,
            at,
        }) = report
        else {
            if let Some(last) = current {
                let now = unix_now();
                finish(&client, &library, &wake_outbox, last, now).await;
            }
            return;
        };
        if let Moment::Started { track, position } = moment {
            if let Some(last) = current.take() {
                finish(&client, &library, &wake_outbox, last, at).await;
            }
            let mut listen = Listen {
                id,
                track,
                session: uuid::Uuid::new_v4().simple().to_string(),
                started_at: at,
                since: Some(position),
                listened: Duration::ZERO,
                position,
                live: true,
            };
            if let Err(error) = client.report_started(&listen.playback()).await {
                tracing::info!(%error, "keeping this listen for later");
                listen.live = false;
            }
            next = Instant::now() + EVERY;
            current = Some(listen);
            continue;
        }
        let Some(listen) = current.as_mut().filter(|l| l.id == id) else {
            continue;
        };
        match moment {
            Moment::Started { .. } => unreachable!("handled above"),
            Moment::Paused { position } => listen.close(position),
            Moment::Resumed { position } => {
                listen.since = Some(position);
                listen.position = position;
            }
            Moment::Seeked { from, to } => {
                let running = listen.since.is_some();
                listen.close(from);
                listen.position = to;
                listen.since = running.then_some(to);
            }
            Moment::Stopped { position } => {
                listen.close(position);
                if let Some(done) = current.take() {
                    finish(&client, &library, &wake_outbox, done, at).await;
                }
                continue;
            }
        }
        progress(&client, listen).await;
        next = Instant::now() + EVERY;
    }
}

async fn progress(client: &Client, listen: &Listen) {
    if !listen.live {
        return;
    }
    if let Err(error) = client.report_progress(&listen.playback()).await {
        tracing::debug!(%error, "progress not reported");
    }
}

async fn finish(
    client: &Client,
    library: &Arc<Library>,
    wake: &Arc<Notify>,
    mut listen: Listen,
    at: i64,
) {
    let position = listen.position;
    listen.close(position);
    if listen.live {
        // The server counted the play when it started. If this is lost, only
        // the exact time listened is.
        if let Err(error) = client.report_stopped(&listen.playback()).await {
            tracing::info!(%error, "the end of a listen was not reported");
        }
        return;
    }
    if listen.listened.is_zero() {
        return;
    }
    let stopped_at = at.max(listen.started_at);
    // The device's clock runs a little differently, and servers refuse a
    // listen that is longer than the time it took.
    let elapsed = (stopped_at - listen.started_at).unsigned_abs();
    let pending = Pending::Listen(ListenReport {
        track: listen.track,
        play_session: listen.session,
        started_at: listen.started_at,
        stopped_at,
        position_ms: millis(listen.position),
        listened_ms: millis(listen.listened).min(elapsed),
    });
    let wake = wake.clone();
    outbox::read(library, move |l| outbox::push(l, &wake, &pending)).await;
}
