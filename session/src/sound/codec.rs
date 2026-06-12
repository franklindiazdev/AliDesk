// How the sound travels. What the apps play comes out of the sound server as a run of samples, and
// goes to the desktop cut into pieces (`remote_protocol::PIECE`), as Opus if its browser decodes it and
// as they are if not. What the microphone of the desktop hears arrives in pieces too, and is turned
// back into samples here
use opus::{Application, Bitrate, Channels, Decoder, Encoder};
use remote_protocol::{MICROPHONE_CHANNELS, PIECE, SOUND_CHANNELS, SOUND_RATE, SoundEncoding};

// A piece of what the apps play, as it comes out of the sound server: samples of 16 bits, two channels
const PIECE_BYTES: usize = PIECE * SOUND_CHANNELS * 2;

// Bits per second of what the apps play as Opus: music comes out of it as it went in, to the ear
const BITS: i32 = 128_000;

// An Opus packet is never longer than this
const PACKET: usize = 1500;

// The longest an Opus packet lasts, in samples: 120 ms
const LONGEST: usize = SOUND_RATE as usize * 120 / 1000;

// What the apps play, on its way to a desktop
#[derive(Default)]
pub struct Speaker {
    waiting: Vec<u8>, // not a whole piece yet
    encoder: Option<Encoder>,
}

impl Speaker {
    // More of what the apps play, as read from the sound server. Returns the pieces that completes, as
    // they go to the desktop; with `opus`, as Opus. A piece of nothing but silence is not one to send
    pub fn take(&mut self, bytes: &[u8], opus: bool) -> Vec<(SoundEncoding, Vec<u8>)> {
        self.waiting.extend(bytes);
        let whole = self.waiting.len() / PIECE_BYTES * PIECE_BYTES;
        let pieces: Vec<u8> = self.waiting.drain(..whole).collect();
        let sounds = |piece: &&[u8]| piece.iter().any(|byte| *byte != 0);
        pieces.chunks(PIECE_BYTES).filter(sounds).map(|piece| self.encode(piece, opus)).collect()
    }

    // A piece as it goes to the desktop. If it can't be made into Opus, it goes as it is
    fn encode(&mut self, piece: &[u8], opus: bool) -> (SoundEncoding, Vec<u8>) {
        match self.packet(piece).filter(|_| opus) {
            Some(packet) => (SoundEncoding::Opus, packet),
            None => (SoundEncoding::Pcm, piece.to_vec()),
        }
    }

    fn packet(&mut self, piece: &[u8]) -> Option<Vec<u8>> {
        if self.encoder.is_none() {
            let mut encoder = Encoder::new(SOUND_RATE, Channels::Stereo, Application::Audio).ok()?;
            encoder.set_bitrate(Bitrate::Bits(BITS)).ok()?;
            self.encoder = Some(encoder);
        }
        let samples: Vec<i16> = piece.chunks_exact(2).map(|sample| i16::from_le_bytes([sample[0], sample[1]])).collect();
        let mut packet = vec![0; PACKET];
        let length = self.encoder.as_mut()?.encode(&samples, &mut packet).ok()?;
        packet.truncate(length);
        Some(packet)
    }
}

// What the microphone of the desktop hears, on its way to the apps
#[derive(Default)]
pub struct Heard {
    decoder: Option<Decoder>,
}

impl Heard {
    // The samples of a piece the desktop sent. None: it is not sound
    pub fn samples(&mut self, encoding: SoundEncoding, data: &[u8]) -> Option<Vec<i16>> {
        match encoding {
            SoundEncoding::Pcm => Some(data.chunks_exact(2).map(|sample| i16::from_le_bytes([sample[0], sample[1]])).collect()),
            SoundEncoding::Opus => {
                if self.decoder.is_none() {
                    self.decoder = Some(Decoder::new(SOUND_RATE, Channels::Mono).ok()?);
                }
                let mut samples = vec![0; LONGEST * MICROPHONE_CHANNELS];
                let count = self.decoder.as_mut()?.decode(data, &mut samples, false).ok()?;
                samples.truncate(count * MICROPHONE_CHANNELS);
                Some(samples)
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    // A tone: `channels` of it, the same in each, as loud as `peak` at most
    pub fn tone(hz: f64, pieces: usize, channels: usize, peak: f64) -> Vec<i16> {
        let sample = |n: usize| (peak * (std::f64::consts::TAU * hz * n as f64 / SOUND_RATE as f64).sin()) as i16;
        (0..pieces * PIECE).flat_map(|n| std::iter::repeat_n(sample(n), channels)).collect()
    }

    pub fn bytes(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|sample| sample.to_le_bytes()).collect()
    }

    // The tone some samples of one channel are, and how loud: its cycles per second, and its peak
    pub fn heard(samples: &[i16]) -> (f64, i16) {
        let cycles = samples.windows(2).filter(|pair| pair[0] < 0 && pair[1] >= 0).count();
        (cycles as f64 * SOUND_RATE as f64 / samples.len() as f64, samples.iter().map(|sample| sample.saturating_abs()).max().unwrap_or(0))
    }

    fn left(samples: &[i16]) -> Vec<i16> {
        samples.iter().copied().step_by(SOUND_CHANNELS).collect()
    }

    #[test]
    fn what_the_apps_play_goes_in_whole_pieces() {
        let played = bytes(&tone(440.0, 5, SOUND_CHANNELS, 8000.0));
        let mut speaker = Speaker::default();
        // As it is read from the sound server: in runs of any length
        let mut sent = Vec::new();
        for (from, to) in [(0, 1000), (1000, 3839), (3839, 3841), (3841, 12000), (12000, played.len() - 7)] {
            sent.extend(speaker.take(&played[from..to], false));
        }
        assert_eq!(sent.len(), 4);
        assert!(sent.iter().all(|(encoding, data)| *encoding == SoundEncoding::Pcm && data.len() == PIECE_BYTES));
        assert_eq!(sent.concat_data(), played[..PIECE_BYTES * 4]);
        // The last piece, when the rest of it comes
        sent = speaker.take(&played[played.len() - 7..], false);
        assert_eq!(sent.concat_data(), played[PIECE_BYTES * 4..]);
    }

    #[test]
    fn silence_is_not_sent() {
        let mut speaker = Speaker::default();
        for opus in [false, true] {
            assert_eq!(speaker.take(&[0; PIECE_BYTES * 3], opus), []);
        }
        // What sounds after it is, from where it starts
        let played = [vec![0; PIECE_BYTES], bytes(&tone(440.0, 1, SOUND_CHANNELS, 8000.0))].concat();
        assert_eq!(speaker.take(&played, false), [(SoundEncoding::Pcm, played[PIECE_BYTES..].to_vec())]);
    }

    #[test]
    fn as_opus_what_the_apps_play_is_small_and_sounds_the_same() {
        let played = tone(440.0, 50, SOUND_CHANNELS, 8000.0);
        let sent = Speaker::default().take(&bytes(&played), true);
        assert_eq!(sent.len(), 50);
        assert!(sent.iter().all(|(encoding, data)| *encoding == SoundEncoding::Opus && data.len() < PIECE_BYTES / 6));
        // As whoever decodes it hears it: the same tone, as loud, once it has started
        let mut decoder = Decoder::new(SOUND_RATE, Channels::Stereo).unwrap();
        let mut decoded = Vec::new();
        for (_, packet) in &sent {
            let mut piece = vec![0; PIECE * SOUND_CHANNELS];
            assert_eq!(decoder.decode(packet, &mut piece, false).unwrap(), PIECE);
            decoded.extend(piece);
        }
        let (hz, peak) = heard(&left(&decoded)[PIECE * 5..]);
        assert!((hz - 440.0).abs() < 2.0 && (7000..9000).contains(&peak), "a tone of {hz} Hz, peak {peak}");
    }

    #[test]
    fn what_the_microphone_hears_comes_back_as_samples() {
        let said = tone(660.0, 25, MICROPHONE_CHANNELS, 6000.0);
        let mut heard_as = Heard::default();
        // As samples: the same ones
        assert_eq!(heard_as.samples(SoundEncoding::Pcm, &bytes(&said[..PIECE])), Some(said[..PIECE].to_vec()));
        // As Opus, the way a browser makes it: the same tone
        let mut encoder = Encoder::new(SOUND_RATE, Channels::Mono, Application::Voip).unwrap();
        let mut back = Vec::new();
        for piece in said.chunks(PIECE) {
            let mut packet = vec![0; PACKET];
            let length = encoder.encode(piece, &mut packet).unwrap();
            back.extend(heard_as.samples(SoundEncoding::Opus, &packet[..length]).unwrap());
        }
        assert_eq!(back.len(), said.len());
        let (hz, peak) = heard(&back[PIECE * 5..]);
        assert!((hz - 660.0).abs() < 2.0 && (5000..7000).contains(&peak), "a tone of {hz} Hz, peak {peak}");
    }

    #[test]
    fn what_is_not_sound_is_not_heard() {
        // A packet that says it has frames and has none
        assert_eq!(Heard::default().samples(SoundEncoding::Opus, &[0x03, 0x00]), None);
    }

    trait Concat {
        fn concat_data(&self) -> Vec<u8>;
    }

    impl Concat for Vec<(SoundEncoding, Vec<u8>)> {
        fn concat_data(&self) -> Vec<u8> {
            self.iter().flat_map(|(_, data)| data.iter().copied()).collect()
        }
    }
}
