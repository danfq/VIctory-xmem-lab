//! Opus decoding for the console's audio decoder: the reference libopus (C,
//! float build, built by `build.rs`) or the pure-Rust `opus-pure`, picked
//! per decoder at runtime so the two can be compared in the title.
//!
//! Both decode to 48 kHz float PCM, interleaved. They read the same bits
//! from a packet (the tests check each packet's final range coder state) and
//! differ only by float rounding. They also cost about the same: libopus is
//! some 15% quicker on CELT and 20% slower on SILK (`decode_speed`).

mod ffi;

use std::ffi::c_int;
use std::ptr::NonNull;

/// The output rate.
pub const SAMPLE_RATE: i32 = 48_000;
/// The longest Opus packet duration at 48 kHz (120 ms).
pub const MAX_FRAMES: usize = 5760;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Opus: {}", self.0)
    }
}

impl std::error::Error for Error {}

/// libopus's error codes (`include/opus_defines.h`).
fn libopus_error(code: c_int) -> Error {
    Error(match code {
        -1 => "bad argument",
        -2 => "buffer too small",
        -3 => "internal error",
        -4 => "invalid packet",
        -5 => "unimplemented",
        -6 => "invalid state",
        -7 => "allocation failed",
        _ => "unknown error",
    })
}

/// Which implementation decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Backend {
    #[default]
    Libopus,
    Pure,
}

impl Backend {
    /// A setting's value: `libopus` (or empty) or `pure`, in any case.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "libopus" => Some(Self::Libopus),
            "pure" | "opus-pure" => Some(Self::Pure),
            _ => None,
        }
    }
}

/// A libopus decoder state.
struct Libopus(NonNull<ffi::OpusDecoder>);

// SAFETY: the state is plain memory that libopus only touches through the
// pointer we pass, and `&mut self` serialises every call.
unsafe impl Send for Libopus {}

impl Libopus {
    fn new(channels: usize) -> Result<Self, Error> {
        let mut error = ffi::OPUS_OK;
        // SAFETY: plain arguments; `error` is written before returning.
        let st = unsafe { ffi::opus_decoder_create(SAMPLE_RATE, channels as c_int, &mut error) };
        match NonNull::new(st) {
            Some(st) if error == ffi::OPUS_OK => Ok(Self(st)),
            _ => Err(libopus_error(error)),
        }
    }

    /// Decodes into `pcm` (exactly `MAX_FRAMES` frames), returning the
    /// frames.
    fn decode(&mut self, packet: &[u8], pcm: &mut [f32]) -> Result<usize, Error> {
        let len = i32::try_from(packet.len()).map_err(|_| Error("packet too long"))?;
        // SAFETY: our state; `packet` holds `len` bytes and `pcm` room for
        // `MAX_FRAMES` frames of the state's channels (`Decoder::decode`
        // cuts it to that).
        let frames = unsafe {
            ffi::opus_decode_float(
                self.0.as_ptr(),
                packet.as_ptr(),
                len,
                pcm.as_mut_ptr(),
                MAX_FRAMES as c_int,
                0,
            )
        };
        usize::try_from(frames).map_err(|_| libopus_error(frames))
    }

    fn reset(&mut self) {
        // SAFETY: our state; the request takes no argument.
        unsafe { ffi::opus_decoder_ctl(self.0.as_ptr(), ffi::OPUS_RESET_STATE) };
    }

    #[cfg(test)]
    fn final_range(&mut self) -> u32 {
        let mut range = 0u32;
        // SAFETY: our state; the request writes one `opus_uint32`.
        unsafe {
            ffi::opus_decoder_ctl(
                self.0.as_ptr(),
                ffi::OPUS_GET_FINAL_RANGE_REQUEST,
                &raw mut range,
            )
        };
        range
    }
}

impl Drop for Libopus {
    fn drop(&mut self) {
        // SAFETY: made by `opus_decoder_create`, destroyed once.
        unsafe { ffi::opus_decoder_destroy(self.0.as_ptr()) };
    }
}

enum Inner {
    Libopus(Libopus),
    Pure(Box<opus_pure::OpusDecoder>),
}

/// One stream's decoder.
pub struct Decoder {
    inner: Inner,
    channels: usize,
}

impl Decoder {
    /// A decoder to `channels` (1 or 2) channels at 48 kHz.
    pub fn new(backend: Backend, channels: usize) -> Result<Self, Error> {
        if !(1..=2).contains(&channels) {
            return Err(Error("one or two channels"));
        }
        let inner = match backend {
            Backend::Libopus => Inner::Libopus(Libopus::new(channels)?),
            Backend::Pure => Inner::Pure(Box::new(
                opus_pure::OpusDecoder::new(SAMPLE_RATE, channels)
                    .map_err(|_| Error("bad argument"))?,
            )),
        };
        Ok(Self { inner, channels })
    }

    pub fn backend(&self) -> Backend {
        match self.inner {
            Inner::Libopus(_) => Backend::Libopus,
            Inner::Pure(_) => Backend::Pure,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Decodes one packet into `pcm`, which has room for `MAX_FRAMES`
    /// frames, giving the samples written (interleaved, a whole number of
    /// frames). One buffer can serve many decoders. An empty packet, which
    /// would ask for concealment of a lost one, is an error.
    pub fn decode<'a>(&mut self, packet: &[u8], pcm: &'a mut [f32]) -> Result<&'a [f32], Error> {
        if packet.is_empty() {
            return Err(Error("empty packet"));
        }
        let pcm = pcm
            .get_mut(..MAX_FRAMES * self.channels)
            .ok_or(Error("output buffer too small"))?;
        let frames = match &mut self.inner {
            Inner::Libopus(d) => d.decode(packet, pcm)?,
            Inner::Pure(d) => d.decode(packet, MAX_FRAMES, pcm).map_err(|e| match e {
                opus_pure::Error::InvalidPacket(why) => Error(why),
                _ => Error("decode failed"),
            })?,
        };
        Ok(&pcm[..frames * self.channels])
    }

    /// Forgets the stream so far (`OPUS_RESET_STATE`), as a new decoder.
    pub fn reset(&mut self) {
        match &mut self.inner {
            Inner::Libopus(d) => d.reset(),
            Inner::Pure(d) => {
                let _ = d.reset_state();
            }
        }
    }

    /// The range coder's state after the last packet, which matches the
    /// encoder's only if every bit was read the same way.
    #[cfg(test)]
    fn final_range(&mut self) -> u32 {
        match &mut self.inner {
            Inner::Libopus(d) => d.final_range(),
            Inner::Pure(d) => d.final_range(),
        }
    }
}

#[cfg(test)]
mod tests;
