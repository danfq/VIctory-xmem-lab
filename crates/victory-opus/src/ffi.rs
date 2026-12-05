//! The parts of libopus's C API (`include/opus.h`) we call, built by
//! `build.rs`.

use std::ffi::c_int;

/// `OpusDecoder`, opaque.
#[repr(C)]
pub struct OpusDecoder {
    _private: [u8; 0],
}

pub const OPUS_OK: c_int = 0;
pub const OPUS_RESET_STATE: c_int = 4028;
#[cfg(test)]
pub const OPUS_GET_FINAL_RANGE_REQUEST: c_int = 4031;

unsafe extern "C" {
    pub fn opus_decoder_create(fs: i32, channels: c_int, error: *mut c_int) -> *mut OpusDecoder;
    pub fn opus_decode_float(
        st: *mut OpusDecoder,
        data: *const u8,
        len: i32,
        pcm: *mut f32,
        frame_size: c_int,
        decode_fec: c_int,
    ) -> c_int;
    pub fn opus_decoder_ctl(st: *mut OpusDecoder, request: c_int, ...) -> c_int;
    pub fn opus_decoder_destroy(st: *mut OpusDecoder);
}

/// The encoder, for the tests' packets.
#[cfg(test)]
pub mod encoder {
    use std::ffi::c_int;

    /// `OpusEncoder`, opaque.
    #[repr(C)]
    pub struct OpusEncoder {
        _private: [u8; 0],
    }

    pub const OPUS_APPLICATION_AUDIO: c_int = 2049;
    pub const OPUS_AUTO: c_int = -1000;
    pub const OPUS_SET_BITRATE_REQUEST: c_int = 4002;
    pub const OPUS_SET_MAX_BANDWIDTH_REQUEST: c_int = 4004;
    pub const OPUS_BANDWIDTH_WIDEBAND: c_int = 1103;
    pub const OPUS_SET_SIGNAL_REQUEST: c_int = 4024;
    pub const OPUS_SIGNAL_VOICE: c_int = 3001;
    pub const OPUS_SIGNAL_MUSIC: c_int = 3002;
    /// `src/opus_private.h`: holds the encoder to one coding mode.
    pub const OPUS_SET_FORCE_MODE_REQUEST: c_int = 11002;
    pub const MODE_SILK_ONLY: c_int = 1000;
    pub const MODE_HYBRID: c_int = 1001;
    pub const MODE_CELT_ONLY: c_int = 1002;

    unsafe extern "C" {
        pub fn opus_encoder_create(
            fs: i32,
            channels: c_int,
            application: c_int,
            error: *mut c_int,
        ) -> *mut OpusEncoder;
        pub fn opus_encode_float(
            st: *mut OpusEncoder,
            pcm: *const f32,
            frame_size: c_int,
            data: *mut u8,
            max_data_bytes: i32,
        ) -> i32;
        pub fn opus_encoder_ctl(st: *mut OpusEncoder, request: c_int, ...) -> c_int;
        pub fn opus_encoder_destroy(st: *mut OpusEncoder);
    }
}
