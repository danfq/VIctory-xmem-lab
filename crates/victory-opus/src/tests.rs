//! libopus against opus-pure on packets from libopus's encoder: speech-like
//! and music-like signals, mono and stereo, in each coding mode and each
//! frame size it allows, at 48 kHz as the title decodes.

use std::ffi::c_int;
use std::ptr::NonNull;

use super::*;
use crate::ffi::encoder::*;

const SECONDS: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signal {
    Speech,
    Music,
    /// A second of each, for the encoder to switch modes between.
    Both,
}

/// Xorshift noise in -1..1.
struct Noise(u64);

impl Noise {
    fn sample(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    }
}

/// A voice: harmonics of a gliding pitch shaped by three formants, in
/// syllables with pauses, every fourth one a hiss; stereo puts it a little
/// to the left over a quiet room.
fn speech(channels: usize) -> Vec<f32> {
    let rate = SAMPLE_RATE as f32;
    let mut noise = Noise(0x2545_f491_4f6c_dd1d);
    let mut phase = 0f32;
    let mut last = 0f32;
    let mut out = Vec::with_capacity(SECONDS * SAMPLE_RATE as usize * channels);
    for i in 0..SECONDS * SAMPLE_RATE as usize {
        let t = i as f32 / rate;
        let f0 = 120.0 + 40.0 * (std::f32::consts::TAU * 0.7 * t).sin();
        phase = (phase + std::f32::consts::TAU * f0 / rate) % std::f32::consts::TAU;
        let syllable = (std::f32::consts::TAU * 3.0 * t).sin().max(0.0).sqrt();
        let voice = if (t * 3.0) as usize % 4 == 3 {
            let n = noise.sample();
            let hiss = n - last;
            last = n;
            hiss * 0.15
        } else {
            (1..=40)
                .map(|k| {
                    let f = k as f32 * f0;
                    let formant = |centre: f32, width: f32| {
                        1.0 / (1.0 + ((f - centre) / width) * ((f - centre) / width))
                    };
                    let amplitude = formant(700.0, 120.0)
                        + 0.6 * formant(1200.0, 150.0)
                        + 0.3 * formant(2600.0, 200.0);
                    amplitude * (k as f32 * phase).sin()
                })
                .sum::<f32>()
                * 0.12
        } * syllable;
        if channels == 1 {
            out.push(voice);
        } else {
            out.push(voice * 0.9 + noise.sample() * 0.003);
            out.push(voice * 0.6 + noise.sample() * 0.003);
        }
    }
    out
}

/// A band: a chord of harmonic notes changing every half second, a kick and
/// a noise burst on every beat; stereo spreads the notes and detunes them.
fn music(channels: usize) -> Vec<f32> {
    const CHORDS: [[f32; 4]; 4] = [
        [48.0, 52.0, 55.0, 60.0],
        [45.0, 52.0, 57.0, 60.0],
        [41.0, 48.0, 53.0, 57.0],
        [43.0, 50.0, 55.0, 59.0],
    ];
    let rate = SAMPLE_RATE as f32;
    let mut noise = Noise(0x9e37_79b9_7f4a_7c15);
    let mut out = Vec::with_capacity(SECONDS * SAMPLE_RATE as usize * channels);
    for i in 0..SECONDS * SAMPLE_RATE as usize {
        let t = i as f32 / rate;
        let chord = CHORDS[(t * 2.0) as usize % CHORDS.len()];
        let beat = (t * 4.0).fract() / 4.0;
        let kick = (std::f32::consts::TAU * (50.0 + 70.0 * (-beat * 30.0).exp()) * beat).sin()
            * (-beat * 12.0).exp()
            * 0.5;
        let burst = noise.sample() * (-beat / 0.03).exp() * 0.2;
        for c in 0..channels {
            let notes: f32 = chord
                .iter()
                .enumerate()
                .map(|(n, &midi)| {
                    let detune = if channels == 2 {
                        1.0 + 0.002 * c as f32
                    } else {
                        1.0
                    };
                    let f = 440.0 * 2f32.powf((midi - 69.0) / 12.0) * detune;
                    let pan = if channels == 2 && (n + c) % 2 == 0 {
                        0.5
                    } else {
                        1.0
                    };
                    (1..=8)
                        .map(|k| (std::f32::consts::TAU * f * k as f32 * t).sin() / k as f32)
                        .sum::<f32>()
                        * pan
                })
                .sum();
            out.push(notes * 0.06 + kick + burst);
        }
    }
    out
}

/// libopus's encoder, as a title's tools would have used it.
struct Encoder(NonNull<OpusEncoder>);

impl Encoder {
    fn new(channels: usize, signal: Signal, mode: Option<c_int>, bitrate: i32) -> Self {
        let mut error = 0;
        // SAFETY: plain arguments; `error` is written before returning.
        let st = unsafe {
            opus_encoder_create(
                SAMPLE_RATE,
                channels as c_int,
                OPUS_APPLICATION_AUDIO,
                &mut error,
            )
        };
        assert_eq!(error, 0);
        let st = NonNull::new(st).unwrap();
        let kind = match signal {
            Signal::Speech => OPUS_SIGNAL_VOICE,
            Signal::Music => OPUS_SIGNAL_MUSIC,
            Signal::Both => OPUS_AUTO,
        };
        // SAFETY: our state; each request takes one `opus_int32`.
        unsafe {
            assert_eq!(
                opus_encoder_ctl(st.as_ptr(), OPUS_SET_BITRATE_REQUEST, bitrate),
                0
            );
            assert_eq!(
                opus_encoder_ctl(st.as_ptr(), OPUS_SET_SIGNAL_REQUEST, kind),
                0
            );
            if let Some(mode) = mode {
                assert_eq!(
                    opus_encoder_ctl(st.as_ptr(), OPUS_SET_FORCE_MODE_REQUEST, mode),
                    0
                );
            }
            // Above wideband the encoder makes SILK hybrid.
            if mode == Some(MODE_SILK_ONLY) {
                let wide = OPUS_BANDWIDTH_WIDEBAND;
                assert_eq!(
                    opus_encoder_ctl(st.as_ptr(), OPUS_SET_MAX_BANDWIDTH_REQUEST, wide),
                    0
                );
            }
        }
        Self(st)
    }

    /// The signal in packets of `frames` frames (a partial last one dropped).
    fn packets(&mut self, pcm: &[f32], channels: usize, frames: usize) -> Vec<Vec<u8>> {
        pcm.chunks_exact(frames * channels)
            .map(|chunk| {
                let mut packet = vec![0u8; 1500];
                // SAFETY: our state; `chunk` holds `frames` frames and
                // `packet` 1500 bytes.
                let n = unsafe {
                    opus_encode_float(
                        self.0.as_ptr(),
                        chunk.as_ptr(),
                        frames as c_int,
                        packet.as_mut_ptr(),
                        packet.len() as i32,
                    )
                };
                packet.truncate(usize::try_from(n).expect("encoded"));
                packet
            })
            .collect()
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: made by `opus_encoder_create`, destroyed once.
        unsafe { opus_encoder_destroy(self.0.as_ptr()) };
    }
}

struct Case {
    signal: Signal,
    channels: usize,
    mode: Option<c_int>,
    bitrate: i32,
    frames: usize,
    packets: Vec<Vec<u8>>,
}

impl Case {
    fn name(&self) -> String {
        let mode = match self.mode {
            Some(MODE_SILK_ONLY) => "SILK",
            Some(MODE_HYBRID) => "hybrid",
            Some(MODE_CELT_ONLY) => "CELT",
            _ => "any mode",
        };
        format!(
            "{:?} {} {mode} {} kb/s {} ms",
            self.signal,
            if self.channels == 1 { "mono" } else { "stereo" },
            self.bitrate / 1000,
            self.frames as f32 / 48.0
        )
    }

    /// Packets per mode (SILK, hybrid, CELT) by their TOC byte.
    fn modes(&self) -> [usize; 3] {
        let mut count = [0; 3];
        for packet in &self.packets {
            count[match packet[0] >> 3 {
                0..=11 => 0,
                12..=15 => 1,
                _ => 2,
            }] += 1;
        }
        count
    }
}

/// One stream encoded.
fn stream(
    signal: Signal,
    channels: usize,
    mode: Option<c_int>,
    bitrate: i32,
    frames: usize,
    pcm: &[f32],
) -> Case {
    let packets = Encoder::new(channels, signal, mode, bitrate).packets(pcm, channels, frames);
    Case {
        signal,
        channels,
        mode,
        bitrate,
        frames,
        packets,
    }
}

/// Every mode with the frame sizes it allows, and the encoder's own choice
/// (which switches modes as the signal goes), mono and stereo.
fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for channels in [1, 2] {
        let (speech, music) = (speech(channels), music(channels));
        let half = speech.len() / 2;
        let both = [&speech[..half], &music[half..]].concat();
        let signals = [speech, music, both];
        let plan: [(Signal, Option<c_int>, i32, &[usize]); 5] = [
            (
                Signal::Speech,
                Some(MODE_SILK_ONLY),
                12_000,
                &[480, 960, 1920, 2880],
            ),
            (Signal::Speech, Some(MODE_HYBRID), 32_000, &[480, 960, 2880]),
            (
                Signal::Music,
                Some(MODE_CELT_ONLY),
                64_000,
                &[120, 240, 480, 960, 1920],
            ),
            (Signal::Both, None, 24_000, &[960, 2880]),
            (Signal::Both, None, 48_000, &[960]),
        ];
        for (signal, mode, bitrate, sizes) in plan {
            for &frames in sizes {
                let bitrate = bitrate * channels as i32;
                let pcm = &signals[signal as usize];
                cases.push(stream(signal, channels, mode, bitrate, frames, pcm));
            }
        }
    }
    cases
}

/// A stream decoded: its samples, and each packet's frames and final range.
fn decode(backend: Backend, case: &Case) -> (Vec<f32>, Vec<(usize, u32)>) {
    let mut decoder = Decoder::new(backend, case.channels).unwrap();
    let mut buffer = vec![0.0; MAX_FRAMES * 2];
    let mut pcm = Vec::new();
    let mut packets = Vec::new();
    for packet in &case.packets {
        let samples = decoder.decode(packet, &mut buffer).unwrap();
        let frames = samples.len() / case.channels;
        pcm.extend_from_slice(samples);
        packets.push((frames, decoder.final_range()));
    }
    (pcm, packets)
}

#[test]
fn libopus_decodes_as_opus_pure() {
    let mut worst = (0f32, f64::INFINITY);
    for case in cases() {
        let modes = case.modes();
        if let Some(mode) = case.mode {
            let i = (mode - MODE_SILK_ONLY) as usize;
            assert!(
                modes[i] * 2 > case.packets.len(),
                "{}: packets per mode {modes:?}",
                case.name()
            );
        }
        let (c, c_packets) = decode(Backend::Libopus, &case);
        let (rust, rust_packets) = decode(Backend::Pure, &case);
        // The same frames from the same bits, packet by packet.
        assert_eq!(c_packets, rust_packets, "{}", case.name());
        let (mut max, mut sum, mut signal, mut error) = (0f32, 0f64, 0f64, 0f64);
        for (&a, &b) in c.iter().zip(&rust) {
            let d = (a - b).abs();
            max = max.max(d);
            sum += f64::from(d);
            signal += f64::from(a) * f64::from(a);
            error += f64::from(d) * f64::from(d);
        }
        let mean = sum / c.len() as f64;
        let snr = 10.0 * (signal / error).log10();
        println!(
            "{:<40} packets {:>4} (SILK/hybrid/CELT {:?}): max |d| {max:.2e}, mean |d| {mean:.2e}, SNR {snr:.1} dB",
            case.name(),
            case.packets.len(),
            modes
        );
        // SILK is fixed point up to the output: the same samples.
        if case.mode == Some(MODE_SILK_ONLY) {
            assert_eq!(max, 0.0, "{}", case.name());
        }
        worst = (worst.0.max(max), worst.1.min(snr));
    }
    println!("worst: max |d| {:.2e}, SNR {:.1} dB", worst.0, worst.1);
    // Measured: at most 3e-7 (a few float steps) and 133 dB, release and
    // debug, with and without x86-64-v3.
    assert!(
        worst.0 < 1e-6 && worst.1 > 120.0,
        "outputs differ: {worst:?}"
    );
}

#[test]
fn reset_starts_the_stream_over() {
    let silk = stream(
        Signal::Speech,
        1,
        Some(MODE_SILK_ONLY),
        12_000,
        960,
        &speech(1),
    );
    let celt = stream(
        Signal::Music,
        2,
        Some(MODE_CELT_ONLY),
        128_000,
        960,
        &music(2),
    );
    for (case, backend) in [
        (&silk, Backend::Libopus),
        (&silk, Backend::Pure),
        (&celt, Backend::Libopus),
        (&celt, Backend::Pure),
    ] {
        let mut pcm = vec![0.0; MAX_FRAMES * 2];
        let mut fresh = Decoder::new(backend, case.channels).unwrap();
        let first = fresh.decode(&case.packets[0], &mut pcm).unwrap().to_vec();
        let mut used = Decoder::new(backend, case.channels).unwrap();
        for packet in &case.packets[..10] {
            used.decode(packet, &mut pcm).unwrap();
        }
        used.reset();
        let again = used.decode(&case.packets[0], &mut pcm).unwrap();
        assert_eq!(again, first, "{} {backend:?}", case.name());
    }
}

#[test]
fn both_refuse_what_is_not_opus() {
    for backend in [Backend::Libopus, Backend::Pure] {
        assert!(Decoder::new(backend, 0).is_err());
        assert!(Decoder::new(backend, 3).is_err());
        let mut decoder = Decoder::new(backend, 2).unwrap();
        let mut pcm = vec![0.0; MAX_FRAMES * 2];
        // Too little room for the longest packet.
        let packet = [0xfc, 0xff, 0xfe];
        let short = &mut pcm[..MAX_FRAMES];
        assert!(decoder.decode(&packet, short).is_err(), "{backend:?}");
        // Two frames of equal size cannot share an odd number of bytes.
        assert!(
            decoder.decode(&[0x01, 0xaa], &mut pcm).is_err(),
            "{backend:?}"
        );
        // A frame count of zero.
        assert!(
            decoder.decode(&[0x03, 0x00], &mut pcm).is_err(),
            "{backend:?}"
        );
        // Lost packets are not concealed here: the title sends none.
        assert!(decoder.decode(&[], &mut pcm).is_err(), "{backend:?}");
    }
    assert_eq!(Backend::parse(""), Some(Backend::Libopus));
    assert_eq!(Backend::parse(" LibOpus "), Some(Backend::Libopus));
    assert_eq!(Backend::parse("pure"), Some(Backend::Pure));
    assert_eq!(Backend::parse("ffmpeg"), None);
}

/// Release benchmark of both decoders on every case:
/// `cargo test --release -p victory-opus decode_speed -- --ignored --nocapture`
/// (with `RUSTFLAGS="-C target-cpu=x86-64-v3"` for the game's code generation).
#[test]
#[ignore = "benchmark"]
fn decode_speed() {
    let cases = cases();
    let time = |backend: Backend, case: &Case| {
        let rounds = (200 * 48_000 / (case.frames * case.packets.len())).max(1);
        let mut best = f64::MAX;
        for _ in 0..3 {
            let started = std::time::Instant::now();
            let mut pcm = vec![0.0; MAX_FRAMES * 2];
            for _ in 0..rounds {
                let mut decoder = Decoder::new(backend, case.channels).unwrap();
                for packet in &case.packets {
                    let packet = std::hint::black_box(packet);
                    std::hint::black_box(decoder.decode(packet, &mut pcm).unwrap());
                }
            }
            best = best.min(started.elapsed().as_secs_f64() / rounds as f64);
        }
        best
    };
    let (mut c_total, mut rust_total) = (0.0, 0.0);
    for case in &cases {
        let audio = (case.frames * case.packets.len()) as f64 / 48_000.0;
        let c = time(Backend::Libopus, case);
        let rust = time(Backend::Pure, case);
        c_total += c;
        rust_total += rust;
        println!(
            "{:<40} libopus {:>6.0} us/s of audio, opus-pure {:>6.0} us/s, {:.2}x",
            case.name(),
            c / audio * 1e6,
            rust / audio * 1e6,
            rust / c
        );
    }
    println!(
        "all: libopus {:.1} ms, opus-pure {:.1} ms, {:.2}x",
        c_total * 1e3,
        rust_total * 1e3,
        rust_total / c_total
    );
}
