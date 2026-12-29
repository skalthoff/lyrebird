//! Finds HE-AAC that only shows inside the AAC packets. Symphonia decodes such
//! a stream without a word, at half its bandwidth.

const FILL: u32 = 6;
const END: u32 = 7;

/// True when a packet carries spectral band replication data. `decodes` says
/// whether a packet is accepted by a decoder.
///
/// Finding where the extension starts would take a full parse, so this looks
/// for places where the rest of the packet reads as one, then checks each by
/// ending the packet there: only a real element boundary still decodes.
pub(super) fn is_in(packet: &[u8], decodes: impl Fn(Vec<u8>) -> bool) -> bool {
    let bits = packet.len() * 8;
    (0..bits).any(|at| rest_is_sbr(packet, at) && decodes(end_at(packet, at)))
}

/// Whether the packet, read from bit `at`, is a fill element with band
/// replication data, perhaps more fill, and then nothing.
fn rest_is_sbr(packet: &[u8], mut at: usize) -> bool {
    let Some((kind, after)) = fill_element(packet, at) else {
        return false;
    };
    if !matches!(kind, 0xd | 0xe) {
        return false;
    }
    at = after;
    while let Some((_, after)) = fill_element(packet, at) {
        at = after;
    }
    let left = packet.len() * 8 - at;
    read(packet, at, 3) == Some(END)
        && left - 3 < 8
        && read(packet, at + 3, left - 3).unwrap_or(0) == 0
}

/// The extension type and the bit after a fill element at `at`.
fn fill_element(packet: &[u8], at: usize) -> Option<(u32, usize)> {
    if read(packet, at, 3)? != FILL {
        return None;
    }
    let mut count = read(packet, at + 3, 4)?;
    let mut data = at + 7;
    if count == 15 {
        count += read(packet, data, 8)?.checked_sub(1)?;
        data += 8;
    }
    let after = data + count as usize * 8;
    let kind = if count > 0 { read(packet, data, 4)? } else { 0 };
    (after <= packet.len() * 8).then_some((kind, after))
}

fn read(packet: &[u8], at: usize, count: usize) -> Option<u32> {
    if at + count > packet.len() * 8 {
        return None;
    }
    let bit = |i: usize| u32::from(packet[i / 8] >> (7 - i % 8) & 1);
    Some((at..at + count).fold(0, |value, i| value << 1 | bit(i)))
}

/// The packet's first `at` bits, closed with an end marker.
fn end_at(packet: &[u8], at: usize) -> Vec<u8> {
    let mut cut = packet[..at.div_ceil(8)].to_vec();
    cut.resize((at + 3).div_ceil(8), 0);
    for i in at..cut.len() * 8 {
        let mask = 0x80 >> (i % 8);
        if i < at + 3 {
            cut[i / 8] |= mask;
        } else {
            cut[i / 8] &= !mask;
        }
    }
    cut
}
