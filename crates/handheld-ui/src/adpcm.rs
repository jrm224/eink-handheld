//! IMA-ADPCM (4 bits/sample) for streaming voice to the phone.
//!
//! Each block is self-contained: `[predictor i16 LE][step index u8][0]`
//! followed by `n / 2` bytes (low nibble = first sample). The companion app
//! decodes it with the same tables (`Adpcm.kt`).

use alloc::vec::Vec;

const INDEX_TABLE: [i8; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const STEP_TABLE: [i16; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107,
    118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963,
    1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894,
    6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
    32767,
];

/// Codec state: the predicted sample and the step-table index.
#[derive(Debug, Default, Clone, Copy)]
struct State {
    predictor: i32,
    index: i32,
}

impl State {
    /// Applies one nibble (shared by encoder and decoder); returns the sample.
    fn apply(&mut self, nib: u8) -> i16 {
        let step = STEP_TABLE[self.index as usize] as i32;
        let mut delta = step >> 3;
        if nib & 4 != 0 {
            delta += step;
        }
        if nib & 2 != 0 {
            delta += step >> 1;
        }
        if nib & 1 != 0 {
            delta += step >> 2;
        }
        self.predictor = if nib & 8 != 0 { self.predictor - delta } else { self.predictor + delta }.clamp(-32768, 32767);
        self.index = (self.index + INDEX_TABLE[nib as usize & 15] as i32).clamp(0, 88);
        self.predictor as i16
    }
}

/// Encoder state carried across blocks (keeps the quality of a continuous
/// stream while each block still starts with its own header).
#[derive(Debug, Default, Clone, Copy)]
pub struct Encoder {
    state: State,
}

impl Encoder {
    pub fn encode_block(&mut self, pcm: &[i16]) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + pcm.len().div_ceil(2));
        out.extend_from_slice(&(self.state.predictor as i16).to_le_bytes());
        out.push(self.state.index as u8);
        out.push(0);
        let mut byte = 0u8;
        for (i, &s) in pcm.iter().enumerate() {
            let nib = self.encode_sample(s);
            if i % 2 == 0 {
                byte = nib;
            } else {
                out.push(byte | nib << 4);
            }
        }
        if pcm.len() % 2 == 1 {
            out.push(byte);
        }
        out
    }

    fn encode_sample(&mut self, s: i16) -> u8 {
        let step = STEP_TABLE[self.state.index as usize] as i32;
        let mut diff = s as i32 - self.state.predictor;
        let mut nib = 0u8;
        if diff < 0 {
            nib = 8;
            diff = -diff;
        }
        for (bit, part) in [(4, step), (2, step >> 1), (1, step >> 2)] {
            if diff >= part {
                nib |= bit;
                diff -= part;
            }
        }
        self.state.apply(nib);
        nib
    }
}

/// Reference decoder (the app has its own; the firmware plays phone audio
/// with it). Malformed input (short block, step index > 88) decodes to
/// silence or is clamped instead of panicking.
pub fn decode_block(block: &[u8]) -> Vec<i16> {
    let Some((head, data)) = block.split_first_chunk::<4>() else { return Vec::new() };
    let mut st = State { predictor: i16::from_le_bytes([head[0], head[1]]) as i32, index: (head[2] as i32).min(88) };
    data.iter().flat_map(|&b| [b & 0x0F, b >> 4]).map(|nib| st.apply(nib)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_tracks_a_tone() {
        let mut enc = Encoder::default();
        let pcm: Vec<i16> = (0..3200).map(|i| ((i as f32 * 0.12).sin() * 8000.0) as i16).collect();
        let mut back = Vec::new();
        for chunk in pcm.chunks(320) {
            let block = enc.encode_block(chunk);
            assert_eq!(block.len(), 4 + 160);
            back.extend(decode_block(&block));
        }
        // After a short warm-up the decoded signal follows the input closely.
        let err: f64 = pcm[400..].iter().zip(&back[400..]).map(|(a, b)| ((*a as f64) - (*b as f64)).powi(2)).sum::<f64>()
            / (pcm.len() - 400) as f64;
        assert!(err.sqrt() < 400.0, "rms error {}", err.sqrt());
    }

    #[test]
    fn malformed_blocks_do_not_panic() {
        assert!(decode_block(&[]).is_empty());
        assert!(decode_block(&[1, 2, 3]).is_empty());
        assert_eq!(decode_block(&[0, 0, 200, 0, 0x77, 0x77]).len(), 4);
        assert_eq!(decode_block(&[0xFF, 0x7F, 255, 0]).len(), 0);
    }
}
