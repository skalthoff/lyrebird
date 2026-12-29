//! The BTD 700's vendor HID reports: which codec and rate its radio link is
//! really using. Read-only; nothing here changes a setting.
//!
//! The protocol is not published by Sennheiser. It was worked out by the
//! authors of hatemosphere/hdb630-control-macos (MIT) and sobalap/btd700ctl,
//! and checked by them on dongle firmware 3.11.0.
//!
//! Every report is 64 bytes: `34`, a marker, an id, the payload's length, the
//! payload, then zeros. The marker is `FE` for a question from the host, `FF`
//! for its answer, which repeats the question's id, and `FC` for an event the
//! dongle sends unasked, which has ids of its own.
//!
//! | Question | Event | Payload |
//! |---|---|---|
//! | `01` mode | `02` | mode, then transport; firmware 3.11.0 adds a third byte |
//! | `05` codec in use | `04` | one bit per codec, 16 bits, low byte first |
//! | `08` link format | `11` | depth code, rate code |
//! | | `0F` connection | state code |

use std::collections::VecDeque;

pub const VENDOR_ID: u16 = 0x3542;
pub const PRODUCT_ID: u16 = 0x3001;
pub const USAGE_PAGE: u16 = 0xFFA2;
pub const USAGE: u16 = 0x0001;
pub const REPORT_ID: u8 = 0x34;
pub const REPORT_LEN: usize = 64;

const QUESTION: u8 = 0xFE;
const ANSWER: u8 = 0xFF;
const EVENT: u8 = 0xFC;

/// The only things this player ever sends to the dongle. None of them changes
/// anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Query {
    Mode,
    Codec,
    LinkFormat,
}

impl Query {
    pub const ALL: [Self; 3] = [Self::Mode, Self::Codec, Self::LinkFormat];

    pub fn encode(self) -> [u8; REPORT_LEN] {
        let mut report = [0; REPORT_LEN];
        report[0] = REPORT_ID;
        report[1] = QUESTION;
        report[2] = self.id();
        report
    }

    fn id(self) -> u8 {
        match self {
            Self::Mode => 0x01,
            Self::Codec => 0x05,
            Self::LinkFormat => 0x08,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    HighQuality,
    /// Low latency, at 48 kHz.
    Gaming,
    /// Auracast.
    Broadcast,
    Unknown(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    /// Nothing is connected to the dongle.
    None,
    Sbc,
    AptX,
    AptXAdaptive,
    AptXLossless,
    AptXLite,
    Lc3,
    /// A bit nobody has named, or several at once.
    Unknown(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkRate {
    Hz(u32),
    Unknown(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkDepth {
    Bits(u8),
    Unknown(u8),
}

/// What the dongle sends over the air, which can be less than what the Mac
/// sends to the dongle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkFormat {
    pub rate: LinkRate,
    pub depth: LinkDepth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    Disconnected,
    Connected,
    StreamingAudio,
    /// The headphones' microphone is in use, so playback is at call quality.
    StreamingVoice,
    Unknown(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    Mode(Mode),
    Codec(Codec),
    LinkFormat(LinkFormat),
    Connection(Connection),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    Answer(Reading),
    /// An answer to something this player never asks, such as a question from
    /// Sennheiser's own app, which shares the device.
    UnknownAnswer(u8),
    Event(Reading),
    UnknownEvent(u8),
}

/// None for anything that isn't a complete report in this format.
pub fn decode(report: &[u8]) -> Option<Message> {
    let [REPORT_ID, marker, id, length, rest @ ..] = report else {
        return None;
    };
    let payload = rest.get(..usize::from(*length))?;
    match *marker {
        ANSWER => Some(match *id {
            0x01 => Message::Answer(Reading::Mode(mode(payload)?)),
            0x05 => Message::Answer(Reading::Codec(codec(payload)?)),
            0x08 => Message::Answer(Reading::LinkFormat(link_format(payload)?)),
            other => Message::UnknownAnswer(other),
        }),
        EVENT => Some(match *id {
            0x02 => Message::Event(Reading::Mode(mode(payload)?)),
            0x04 => Message::Event(Reading::Codec(codec(payload)?)),
            0x11 => Message::Event(Reading::LinkFormat(link_format(payload)?)),
            0x0F => Message::Event(Reading::Connection(connection(payload)?)),
            other => Message::UnknownEvent(other),
        }),
        _ => None,
    }
}

fn mode(payload: &[u8]) -> Option<Mode> {
    Some(match *payload.first()? {
        0 => Mode::HighQuality,
        1 => Mode::Gaming,
        2 => Mode::Broadcast,
        other => Mode::Unknown(other),
    })
}

fn codec(payload: &[u8]) -> Option<Codec> {
    let low = *payload.first()?;
    let high = payload.get(1).copied().unwrap_or(0);
    Some(match u16::from_le_bytes([low, high]) {
        0 => Codec::None,
        0x01 => Codec::Sbc,
        0x02 => Codec::AptX,
        0x04 => Codec::AptXAdaptive,
        0x08 => Codec::AptXLossless,
        0x10 => Codec::AptXLite,
        0x20 => Codec::Lc3,
        other => Codec::Unknown(other),
    })
}

fn link_format(payload: &[u8]) -> Option<LinkFormat> {
    let [depth, rate, ..] = *payload else {
        return None;
    };
    Some(LinkFormat {
        depth: match depth {
            1 => LinkDepth::Bits(16),
            2 => LinkDepth::Bits(24),
            other => LinkDepth::Unknown(other),
        },
        rate: match rate {
            1 => LinkRate::Hz(44_100),
            2 => LinkRate::Hz(48_000),
            3 => LinkRate::Hz(96_000),
            other => LinkRate::Unknown(other),
        },
    })
}

fn connection(payload: &[u8]) -> Option<Connection> {
    Some(match *payload.first()? {
        0 | 1 => Connection::Disconnected,
        2 => Connection::Connected,
        3 => Connection::StreamingAudio,
        4 => Connection::StreamingVoice,
        other => Connection::Unknown(other),
    })
}

/// What the dongle has said so far. A field is None until it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DongleStatus {
    pub mode: Option<Mode>,
    pub codec: Option<Codec>,
    pub link: Option<LinkFormat>,
    /// Only ever learnt from an event, so None until the connection changes.
    pub connection: Option<Connection>,
}

/// The conversation with one dongle: what to ask next, and what is known.
/// Does no I/O. The transport sends each query it is handed and feeds back
/// whatever arrives.
#[derive(Debug, Default)]
pub struct Exchange {
    status: DongleStatus,
    told: Option<DongleStatus>,
    waiting: Option<Query>,
    queue: VecDeque<Query>,
}

impl Exchange {
    /// Starts over with a dongle that was just plugged in.
    pub fn begin(&mut self) -> Option<Query> {
        *self = Self::default();
        self.queue.extend(Query::ALL);
        self.ask_next()
    }

    /// Takes in one report. Returns the next query, if it is time for one.
    pub fn receive(&mut self, report: &[u8]) -> Option<Query> {
        match decode(report)? {
            Message::Answer(reading) => {
                self.apply(reading);
                if self.waiting.is_some_and(|query| answers(query, reading)) {
                    return self.ask_next();
                }
            }
            Message::Event(reading) => {
                self.apply(reading);
                if let Reading::Connection(connection) = reading {
                    self.recheck(connection);
                }
            }
            Message::UnknownAnswer(_) | Message::UnknownEvent(_) => {}
        }
        if self.waiting.is_none() {
            self.ask_next()
        } else {
            None
        }
    }

    /// Gives up on the query in progress, because it couldn't be sent or got
    /// no answer in time.
    pub fn give_up(&mut self) -> Option<Query> {
        self.ask_next()
    }

    pub fn is_waiting(&self) -> bool {
        self.waiting.is_some()
    }

    /// The status, once each time it has changed and no query is under way.
    pub fn news(&mut self) -> Option<DongleStatus> {
        if self.is_waiting() || self.told == Some(self.status) {
            return None;
        }
        self.told = Some(self.status);
        self.told
    }

    fn ask_next(&mut self) -> Option<Query> {
        self.waiting = self.queue.pop_front();
        self.waiting
    }

    fn apply(&mut self, reading: Reading) {
        match reading {
            Reading::Mode(mode) => self.status.mode = Some(mode),
            Reading::Codec(codec) => self.status.codec = Some(codec),
            Reading::LinkFormat(link) => self.status.link = Some(link),
            Reading::Connection(connection) => self.status.connection = Some(connection),
        }
    }

    /// The dongle sends no codec event when the link drops, so a change of
    /// connection makes the codec and format it reported earlier stale.
    fn recheck(&mut self, connection: Connection) {
        let mut stale = vec![Query::Codec];
        if connection == Connection::Disconnected {
            self.status.link = None;
            self.queue.retain(|query| *query != Query::LinkFormat);
        } else {
            stale.push(Query::LinkFormat);
        }
        for query in stale {
            if !self.queue.contains(&query) {
                self.queue.push_back(query);
            }
        }
    }
}

fn answers(query: Query, reading: Reading) -> bool {
    matches!(
        (query, reading),
        (Query::Mode, Reading::Mode(_))
            | (Query::Codec, Reading::Codec(_))
            | (Query::LinkFormat, Reading::LinkFormat(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(start: &[u8]) -> [u8; REPORT_LEN] {
        let mut report = [0; REPORT_LEN];
        report[..start.len()].copy_from_slice(start);
        report
    }

    /// The documented layout, filled in with what the protocol's authors saw a
    /// dongle on firmware 3.11.0 report: gaming mode over classic Bluetooth,
    /// aptX Adaptive, 24-bit at 48 kHz.
    const MODE: &[u8] = &[0x34, 0xFF, 0x01, 3, 1, 1, 1];
    const CODEC: &[u8] = &[0x34, 0xFF, 0x05, 2, 0x04, 0x00];
    const LINK: &[u8] = &[0x34, 0xFF, 0x08, 2, 2, 2];

    #[test]
    fn asks_in_the_documented_layout() {
        assert_eq!(Query::Mode.encode(), report(&[0x34, 0xFE, 0x01, 0]));
        assert_eq!(Query::Codec.encode(), report(&[0x34, 0xFE, 0x05, 0]));
        assert_eq!(Query::LinkFormat.encode(), report(&[0x34, 0xFE, 0x08, 0]));
    }

    #[test]
    fn decodes_documented_answers() {
        assert_eq!(
            decode(&report(MODE)),
            Some(Message::Answer(Reading::Mode(Mode::Gaming)))
        );
        assert_eq!(
            decode(&report(CODEC)),
            Some(Message::Answer(Reading::Codec(Codec::AptXAdaptive)))
        );
        assert_eq!(
            decode(&report(LINK)),
            Some(Message::Answer(Reading::LinkFormat(LinkFormat {
                rate: LinkRate::Hz(48_000),
                depth: LinkDepth::Bits(24),
            })))
        );
    }

    #[test]
    fn events_use_their_own_ids_for_the_same_payloads() {
        // As an answer's id, 04 would be the reply to a command that switches
        // the codec, and 02 to one that switches the mode.
        assert_eq!(
            decode(&report(&[0x34, 0xFC, 0x04, 2, 0x02, 0x00])),
            Some(Message::Event(Reading::Codec(Codec::AptX)))
        );
        assert_eq!(
            decode(&report(&[0x34, 0xFF, 0x04, 1, 0x00])),
            Some(Message::UnknownAnswer(0x04))
        );
        assert_eq!(
            decode(&report(&[0x34, 0xFC, 0x02, 3, 0, 1, 1])),
            Some(Message::Event(Reading::Mode(Mode::HighQuality)))
        );
        assert_eq!(
            decode(&report(&[0x34, 0xFC, 0x11, 2, 2, 3])),
            Some(Message::Event(Reading::LinkFormat(LinkFormat {
                rate: LinkRate::Hz(96_000),
                depth: LinkDepth::Bits(24),
            })))
        );
        assert_eq!(
            decode(&report(&[0x34, 0xFC, 0x0F, 1, 1])),
            Some(Message::Event(Reading::Connection(
                Connection::Disconnected
            )))
        );
    }

    #[test]
    fn unknown_codes_keep_their_raw_value() {
        let answer = |id, payload: &[u8]| {
            let mut start = vec![0x34, 0xFF, id, payload.len() as u8];
            start.extend(payload);
            decode(&report(&start))
        };
        assert_eq!(
            answer(0x01, &[9]),
            Some(Message::Answer(Reading::Mode(Mode::Unknown(9))))
        );
        // The high byte counts, and two codecs at once is not one of them.
        assert_eq!(
            answer(0x05, &[0x04, 0x01]),
            Some(Message::Answer(Reading::Codec(Codec::Unknown(0x0104))))
        );
        assert_eq!(
            answer(0x05, &[0x06, 0x00]),
            Some(Message::Answer(Reading::Codec(Codec::Unknown(0x0006))))
        );
        assert_eq!(
            answer(0x08, &[7, 8]),
            Some(Message::Answer(Reading::LinkFormat(LinkFormat {
                rate: LinkRate::Unknown(8),
                depth: LinkDepth::Unknown(7),
            })))
        );
        assert_eq!(
            decode(&report(&[0x34, 0xFC, 0x7E, 1, 1])),
            Some(Message::UnknownEvent(0x7E))
        );
    }

    #[test]
    fn rejects_reports_that_are_not_complete() {
        for bad in [
            &[][..],
            &[0x34, 0xFF, 0x05],
            &[0x33, 0xFF, 0x05, 2, 4, 0],
            &[0x34, 0xAA, 0x05, 2, 4, 0],
            // The payload is cut short of the length it states.
            &[0x34, 0xFF, 0x05, 2, 4],
            &[0x34, 0xFF, 0x05, 0],
            &[0x34, 0xFF, 0x08, 1, 2],
            &[0x34, 0xFF, 0x01, 0xFF, 1],
        ] {
            assert_eq!(decode(bad), None, "{bad:02X?}");
        }
    }

    #[test]
    fn asks_one_thing_at_a_time_and_reports_once() {
        let mut exchange = Exchange::default();
        assert_eq!(exchange.begin(), Some(Query::Mode));
        assert_eq!(exchange.receive(&report(MODE)), Some(Query::Codec));
        assert_eq!(exchange.news(), None);
        assert_eq!(exchange.receive(&report(CODEC)), Some(Query::LinkFormat));
        assert_eq!(exchange.receive(&report(LINK)), None);

        let status = exchange.news().expect("everything is known");
        assert_eq!(status.mode, Some(Mode::Gaming));
        assert_eq!(status.codec, Some(Codec::AptXAdaptive));
        assert!(status.link.is_some());

        assert_eq!(exchange.receive(&report(LINK)), None);
        assert_eq!(exchange.news(), None, "nothing changed");
    }

    #[test]
    fn another_apps_answers_do_not_move_the_conversation_on() {
        let mut exchange = Exchange::default();
        exchange.begin();
        assert_eq!(exchange.receive(&report(CODEC)), None);
        assert_eq!(
            exchange.receive(&report(&[0x34, 0xFF, 0x12, 3, 3, 11, 0])),
            None
        );
        assert!(exchange.is_waiting());
        assert_eq!(exchange.receive(&report(MODE)), Some(Query::Codec));
    }

    #[test]
    fn a_missing_answer_leaves_only_its_own_field_unknown() {
        let mut exchange = Exchange::default();
        exchange.begin();
        assert_eq!(exchange.give_up(), Some(Query::Codec));
        exchange.receive(&report(CODEC));
        exchange.receive(&report(LINK));
        let status = exchange.news().expect("two answers arrived");
        assert_eq!(status.mode, None);
        assert_eq!(status.codec, Some(Codec::AptXAdaptive));
    }

    #[test]
    fn a_dropped_link_clears_what_was_said_about_it() {
        let mut exchange = settled();
        let next = exchange.receive(&report(&[0x34, 0xFC, 0x0F, 1, 1]));
        assert_eq!(next, Some(Query::Codec));
        assert_eq!(
            exchange.receive(&report(&[0x34, 0xFF, 0x05, 2, 0, 0])),
            None
        );
        let status = exchange.news().expect("the link dropped");
        assert_eq!(status.connection, Some(Connection::Disconnected));
        assert_eq!(status.codec, Some(Codec::None));
        assert_eq!(status.link, None);
    }

    #[test]
    fn a_new_connection_is_asked_about_again() {
        let mut exchange = settled();
        let next = exchange.receive(&report(&[0x34, 0xFC, 0x0F, 1, 3]));
        assert_eq!(next, Some(Query::Codec));
        assert_eq!(exchange.receive(&report(CODEC)), Some(Query::LinkFormat));
    }

    fn settled() -> Exchange {
        let mut exchange = Exchange::default();
        exchange.begin();
        for answer in [MODE, CODEC, LINK] {
            exchange.receive(&report(answer));
        }
        exchange.news();
        exchange
    }
}
