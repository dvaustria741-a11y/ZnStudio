//! Opus at 48 kHz mono, in frames of 20 ms: the voice of voice chat, and
//! short clips of speech in an Ogg file (`.opus`).
//!
//! The codec is `opus-pure`: Rust without C, build script or dependencies, so
//! it builds for every target rustudio has, the web included, with no libopus
//! installed. Its licence (BSD-3-Clause) fits the GPL.

use opus_pure::{Application, OggOpusReader, OpusDecoder, OpusEncoder, OpusTags, Signal, Trim, MAX_PACKET_SAMPLES};
use rustudio_core::mech;

/// Samples per second, in and out.
pub const RATE: usize = 48_000;
/// Samples in one frame (20 ms).
pub const FRAME: usize = RATE / 50;

/// One stream of speech going out. It remembers what it encoded before, so
/// each speaker has its own.
pub struct Encoder {
    codec: OpusEncoder,
    packet: Vec<u8>,
}

impl Encoder {
    pub fn new() -> Self {
        let mut codec = OpusEncoder::new(RATE as i32, 1, Application::Voip).expect("48 kHz mono is an Opus format");
        codec.bitrate_bps = mech::VOICE_BITRATE;
        codec.complexity = mech::VOICE_COMPLEXITY;
        codec.signal_type = Some(Signal::Voice);
        // Each packet carries a rough copy of the one before it, for a
        // listener who missed that (`Decoder::recover`).
        codec.use_inband_fec = true;
        codec.packet_loss_perc = mech::VOICE_EXPECTED_LOSS_PERCENT;
        Self { codec, packet: vec![0; mech::VOICE_MAX_PACKET_BYTES] }
    }

    /// The packet for the next 20 ms, at most `VOICE_MAX_PACKET_BYTES` long.
    pub fn encode(&mut self, frame: &[f32; FRAME]) -> Result<&[u8], String> {
        let n = self.codec.encode(frame, FRAME, &mut self.packet).map_err(|e| format!("cannot encode voice: {e}"))?;
        Ok(&self.packet[..n])
    }
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

/// One stream of speech coming in.
pub struct Decoder {
    codec: OpusDecoder,
    pcm: Vec<f32>,
}

impl Decoder {
    pub fn new() -> Self {
        Self {
            codec: OpusDecoder::new(RATE as i32, 1).expect("48 kHz mono is an Opus format"),
            pcm: vec![0.0; MAX_PACKET_SAMPLES],
        }
    }

    /// The samples of `packet`: a frame from [`Encoder`], up to 120 ms from others.
    pub fn decode(&mut self, packet: &[u8]) -> Result<&[f32], String> {
        // (an empty packet would mean a lost one)
        if packet.is_empty() {
            return Err("cannot decode voice: the packet is empty".into());
        }
        let n = self.codec.decode(packet, MAX_PACKET_SAMPLES, &mut self.pcm).map_err(|e| format!("cannot decode voice: {e}"))?;
        Ok(&self.pcm[..n])
    }

    /// The frame before `next`, which was lost: from the copy `next` carries
    /// if it has one, else as [`Decoder::conceal`].
    pub fn recover(&mut self, next: &[u8]) -> Result<&[f32], String> {
        let n = self.codec.decode_fec(next, FRAME, &mut self.pcm).map_err(|e| format!("cannot decode voice: {e}"))?;
        Ok(&self.pcm[..n])
    }

    /// A lost frame made up from what came before it, fading out when several
    /// are missing.
    pub fn conceal(&mut self) -> Result<&[f32], String> {
        let n = self.codec.decode(&[], FRAME, &mut self.pcm).map_err(|e| format!("cannot decode voice: {e}"))?;
        Ok(&self.pcm[..n])
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

/// A whole clip of 48 kHz mono samples as an Ogg Opus file.
pub fn to_ogg(pcm: &[f32]) -> Result<Vec<u8>, String> {
    Encoder::new()
        .codec
        .encode_ogg_with_tags(pcm, Vec::new(), OpusTags::new())
        .map_err(|e| format!("cannot write an Opus file: {e}"))
}

/// An Ogg Opus file's samples per channel, at 48 kHz.
pub fn from_ogg(bytes: &[u8]) -> Result<Vec<Vec<f32>>, String> {
    let bad = |e: opus_pure::Error| format!("cannot read the Opus file: {e}");
    let mut file = OggOpusReader::new(bytes).map_err(bad)?;
    let channels = file.head().channel_count as usize;
    let mut codec = file.head().decoder(RATE as i32).map_err(bad)?;
    let mut trim = Trim::new(file.head(), RATE as i32, channels).map_err(bad)?;
    let mut block = vec![0.0; MAX_PACKET_SAMPLES * channels];
    let mut out = vec![Vec::new(); channels];
    for packet in file.packets() {
        let packet = packet.map_err(bad)?;
        let n = codec.decode(&packet.data, MAX_PACKET_SAMPLES, &mut block).map_err(bad)?;
        for frame in trim.keep(&packet, &block[..n * channels]).chunks_exact(channels) {
            for (c, s) in out.iter_mut().zip(frame) {
                c.push(*s);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A vowel-like tone: 150 Hz and its harmonics.
    fn tone(samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|i| {
                let t = i as f32 / RATE as f32 * std::f32::consts::TAU * 150.0;
                (1..6).map(|k| (t * k as f32).sin() / k as f32).sum::<f32>() * 0.2
            })
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    #[test]
    fn speech_survives_the_codec_and_a_lost_packet() {
        let pcm = tone(FRAME * 50);
        let (mut enc, mut dec) = (Encoder::new(), Decoder::new());
        let packets: Vec<Vec<u8>> =
            pcm.as_chunks::<FRAME>().0.iter().map(|f| enc.encode(f).unwrap().to_vec()).collect();
        assert!(packets.iter().all(|p| p.len() <= mech::VOICE_MAX_PACKET_BYTES));
        let bytes: usize = packets.iter().map(Vec::len).sum();
        assert!(bytes * 8 < mech::VOICE_BITRATE as usize * 3 / 2, "{bytes} bytes for a second");
        let level = rms(&pcm);
        for (i, p) in packets.iter().enumerate() {
            let heard = match i {
                20 => dec.recover(&packets[21]).unwrap(),
                30 => dec.conceal().unwrap(),
                _ => dec.decode(p).unwrap(),
            };
            assert_eq!(heard.len(), FRAME);
            // (the codec needs a few frames to settle)
            if i > 5 {
                let r = rms(heard) / level;
                assert!((0.5..1.5).contains(&r), "frame {i}: {r} of the level");
            }
        }
    }

    #[test]
    fn garbage_packets_are_errors() {
        let mut dec = Decoder::new();
        assert!(dec.decode(&[]).is_err());
        assert!(dec.decode(&[0xff]).is_err());
        assert_eq!(dec.conceal().unwrap().len(), FRAME);
    }

    #[test]
    fn a_clip_keeps_its_length_in_an_ogg_file() {
        let pcm = tone(12_345);
        let file = to_ogg(&pcm).unwrap();
        assert!(file.starts_with(b"OggS"));
        let back = from_ogg(&file).unwrap();
        assert_eq!((back.len(), back[0].len()), (1, pcm.len()));
        let r = rms(&back[0][2000..]) / rms(&pcm[2000..]);
        assert!((0.8..1.2).contains(&r), "{r} of the level");
        assert!(from_ogg(&file[..40]).is_err());
    }
}
