//! The smallest WAV and FLAC writers that do. The FLAC stores samples as they
//! are, so a test knows every one of them.

use md5::{Digest, Md5};

pub fn wav(samples: &[i32], rate: u32, bits: u32) -> Vec<u8> {
    let width = bits as usize / 8;
    let data: Vec<u8> = samples
        .iter()
        .flat_map(|s| s.to_le_bytes().into_iter().take(width))
        .collect();
    let block = 2 * width as u32;
    let mut out = Vec::new();
    out.extend(b"RIFF");
    out.extend((36 + data.len() as u32).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * block).to_le_bytes());
    out.extend((block as u16).to_le_bytes());
    out.extend((bits as u16).to_le_bytes());
    out.extend(b"data");
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    out
}

pub fn flac(samples: &[i32], rate: u32, bits: u32) -> Vec<u8> {
    const BLOCK: usize = 4096;
    let frames = samples.len() as u64 / 2;
    let mut hash = Md5::new();
    for sample in samples {
        hash.update(&sample.to_le_bytes()[..bits.div_ceil(8) as usize]);
    }

    let mut info = Bits::default();
    info.put(BLOCK as u64, 16);
    info.put(BLOCK as u64, 16);
    info.put(0, 24);
    info.put(0, 24);
    info.put(u64::from(rate), 20);
    info.put(1, 3);
    info.put(u64::from(bits - 1), 5);
    info.put(frames, 36);
    let mut out = b"fLaC\x80\x00\x00\x22".to_vec();
    out.extend(info.bytes);
    out.extend(hash.finalize());

    for (number, block) in samples.chunks(2 * BLOCK).enumerate() {
        let mut frame = Bits::default();
        // Fixed block size, spelled out below; rate and depth as in the header.
        frame.put(0xFFF8, 16);
        frame.put(0b0111_0000, 8);
        frame.put(0b0001_0000, 8);
        frame.put_utf8(number as u64);
        frame.put(block.len() as u64 / 2 - 1, 16);
        let check = crc(&frame.bytes, 8, 0x07);
        frame.put(check, 8);
        for side in 0..2 {
            // A verbatim subframe.
            frame.put(0b0000_0010, 8);
            for sample in block.iter().skip(side).step_by(2) {
                frame.put(*sample as u64, bits);
            }
        }
        frame.align();
        let check = crc(&frame.bytes, 16, 0x8005);
        frame.put(check, 16);
        out.extend(frame.bytes);
    }
    out
}

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    used: u32,
}

impl Bits {
    fn put(&mut self, value: u64, count: u32) {
        for i in (0..count).rev() {
            if self.used.is_multiple_of(8) {
                self.bytes.push(0);
            }
            let last = self.bytes.len() - 1;
            self.bytes[last] |= ((value >> i & 1) as u8) << (7 - self.used % 8);
            self.used += 1;
        }
    }

    fn put_utf8(&mut self, value: u64) {
        match value {
            0..0x80 => self.put(value, 8),
            0x80..0x800 => {
                self.put(0xC0 | value >> 6, 8);
                self.put(0x80 | value & 0x3F, 8);
            }
            _ => unimplemented!("tests don't need files this long"),
        }
    }

    fn align(&mut self) {
        self.used = self.used.next_multiple_of(8);
    }
}

fn crc(bytes: &[u8], width: u32, polynomial: u64) -> u64 {
    let top = 1 << (width - 1);
    let mask = (1u64 << width) - 1;
    bytes.iter().fold(0, |mut value, byte| {
        value ^= u64::from(*byte) << (width - 8);
        for _ in 0..8 {
            let carry = value & top != 0;
            value = value << 1 & mask;
            if carry {
                value ^= polynomial;
            }
        }
        value
    })
}
