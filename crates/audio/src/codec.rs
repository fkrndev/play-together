//! Opus codec wrapper: 48 kHz stereo, 10 ms frames, hard CBR, low-delay
//! application mode (pattern: tether-audio codec).

use audiopus::coder::{Decoder as Dec, Encoder as Enc};
use audiopus::packet::Packet;
use audiopus::{Application, Bitrate, Channels, MutSignals, SampleRate};

/// Wire format constants — every packet carries one frame.
pub const SAMPLE_RATE: u32 = 48000;
pub const CHANNELS: usize = 2;
/// Samples per channel per Opus frame (10 ms @ 48 kHz).
pub const FRAME_SAMPLES: usize = 480;
/// Interleaved f32 count per frame.
pub const FRAME_PCM: usize = FRAME_SAMPLES * CHANNELS;

#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("opus: {0}")]
    Opus(#[from] audiopus::Error),
    #[error("frame must be exactly {FRAME_PCM} interleaved samples")]
    BadFrameSize,
}

/// One frame in → one Opus packet out.
pub struct OpusEncoder {
    enc: Enc,
    scratch: Vec<u8>,
}

impl OpusEncoder {
    /// `bitrate` in bits/second (128_000 for music, 96_000 for mixed).
    pub fn new(bitrate: i32) -> Result<Self, CodecError> {
        let mut enc = Enc::new(SampleRate::Hz48000, Channels::Stereo, Application::LowDelay)?;
        enc.set_bitrate(Bitrate::BitsPerSecond(bitrate))?;
        enc.set_vbr(false)?;
        // Hint expected loss so CELT relies less on inter-frame prediction.
        enc.set_packet_loss_perc(10).ok();
        Ok(Self {
            enc,
            scratch: vec![0u8; 4000],
        })
    }

    /// Encode exactly one `FRAME_PCM` f32 frame.
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>, CodecError> {
        if pcm.len() != FRAME_PCM {
            return Err(CodecError::BadFrameSize);
        }
        let n = self.enc.encode_float(pcm, &mut self.scratch)?;
        Ok(self.scratch[..n].to_vec())
    }
}

/// One packet (or a lost-packet marker) → one f32 frame.
pub struct OpusDecoder {
    dec: Dec,
    scratch: Vec<f32>,
}

impl OpusDecoder {
    pub fn new() -> Result<Self, CodecError> {
        Ok(Self {
            dec: Dec::new(SampleRate::Hz48000, Channels::Stereo)?,
            scratch: vec![0.0; FRAME_PCM],
        })
    }

    /// `packet: None` triggers packet-loss concealment — Opus synthesizes
    /// a plausible frame from decoder state (this is why we call libopus
    /// directly rather than through a container layer).
    pub fn decode(&mut self, packet: Option<&[u8]>) -> Result<&[f32], CodecError> {
        let n = self.dec.decode_float(
            packet.map(Packet::try_from).transpose()?,
            MutSignals::try_from(&mut self.scratch[..])?,
            false,
        )?;
        Ok(&self.scratch[..n * CHANNELS])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_frame(phase: usize) -> Vec<f32> {
        (0..FRAME_SAMPLES)
            .flat_map(|i| {
                let t = (phase + i) as f32 / SAMPLE_RATE as f32;
                let s = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
                [s, s]
            })
            .collect()
    }

    #[test]
    fn encode_decode_roundtrip() {
        let mut enc = OpusEncoder::new(128_000).unwrap();
        let mut dec = OpusDecoder::new().unwrap();
        for f in 0..5 {
            let pcm = sine_frame(f * FRAME_SAMPLES);
            let pkt = enc.encode(&pcm).unwrap();
            assert!(!pkt.is_empty());
            let out = dec.decode(Some(&pkt)).unwrap();
            assert_eq!(out.len(), FRAME_PCM);
        }
    }

    #[test]
    fn packet_loss_concealment_fills_gap() {
        let mut enc = OpusEncoder::new(128_000).unwrap();
        let mut dec = OpusDecoder::new().unwrap();
        let pkt = enc.encode(&sine_frame(0)).unwrap();
        dec.decode(Some(&pkt)).unwrap();
        // Lost packet → decoder synthesizes a plausible frame.
        let concealed = dec.decode(None).unwrap();
        assert_eq!(concealed.len(), FRAME_PCM);
    }

    #[test]
    fn wrong_frame_size_rejected() {
        let mut enc = OpusEncoder::new(128_000).unwrap();
        assert!(enc.encode(&vec![0.0; FRAME_PCM - 1]).is_err());
    }
}
