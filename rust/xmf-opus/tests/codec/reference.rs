//! Calls libopus, for the comparisons.

use std::ffi::c_void;

use libloading::{Library, Symbol};
use xmf_opus::{
    Application, Bandwidth, Bitrate, Channels, EncoderSettings, ErrorCorrection, RateControl, Sample, SampleRate,
    Signal,
};

pub(crate) struct Reference {
    library: Library,
}

impl Reference {
    pub(crate) fn open() -> Self {
        let path = std::env::var_os("XMF_OPUS_REFERENCE").expect("XMF_OPUS_REFERENCE gives the path of the library");
        // SAFETY: The user chose this library.
        let library = unsafe { Library::new(path) }.expect("a library");
        Self { library }
    }

    /// The type must be right.
    fn function<T>(&self, name: &str) -> Symbol<'_, T> {
        // SAFETY: The callers give the types of `opus.h`.
        unsafe { self.library.get(name.as_bytes()) }.expect("a function of libopus")
    }

    pub(crate) fn decoder(&self, rate: usize, channels: usize) -> ReferenceDecoder<'_> {
        let create = self.function::<unsafe extern "C" fn(i32, i32, *mut i32) -> *mut c_void>("opus_decoder_create");
        // SAFETY: These are valid settings.
        let state = unsafe { create(rate as i32, channels as i32, std::ptr::null_mut()) };
        assert!(!state.is_null());
        ReferenceDecoder {
            reference: self,
            state,
            channels,
        }
    }

    pub(crate) fn encoder(
        &self,
        rate: SampleRate,
        channels: Channels,
        application: Application,
    ) -> ReferenceEncoder<'_> {
        type Create = unsafe extern "C" fn(i32, i32, i32, *mut i32) -> *mut c_void;
        let create = self.function::<Create>("opus_encoder_create");
        let application = match application {
            Application::Voice => 2048,
            Application::Audio => 2049,
            Application::LowDelay => 2051,
        };
        let (rate, count) = (rate.hertz() as i32, channels.count() as i32);
        // SAFETY: These are valid settings.
        let state = unsafe { create(rate, count, application, std::ptr::null_mut()) };
        assert!(!state.is_null());
        ReferenceEncoder {
            reference: self,
            state,
            channels: channels.count(),
        }
    }
}

pub(crate) struct ReferenceDecoder<'a> {
    reference: &'a Reference,
    state: *mut c_void,
    channels: usize,
}

impl Drop for ReferenceDecoder<'_> {
    fn drop(&mut self) {
        let destroy = self
            .reference
            .function::<unsafe extern "C" fn(*mut c_void)>("opus_decoder_destroy");
        // SAFETY: The state is not used after this.
        unsafe { destroy(self.state) };
    }
}

impl ReferenceDecoder<'_> {
    pub(crate) const SET_GAIN: i32 = 4034;
    pub(crate) const SET_PHASE_INVERSION_DISABLED: i32 = 4046;
    pub(crate) const RESET: i32 = 4028;
    pub(crate) const GET_FINAL_RANGE: i32 = 4031;
    pub(crate) const GET_PITCH: i32 = 4033;

    pub(crate) fn set(&mut self, request: i32, value: i32) {
        let set = self
            .reference
            .function::<unsafe extern "C" fn(*mut c_void, i32, ...) -> i32>("opus_decoder_ctl");
        // SAFETY: These requests take a number, or nothing.
        assert_eq!(unsafe { set(self.state, request, value) }, 0);
    }

    pub(crate) fn get(&mut self, request: i32) -> i32 {
        let get = self
            .reference
            .function::<unsafe extern "C" fn(*mut c_void, i32, ...) -> i32>("opus_decoder_ctl");
        let mut value = 0i32;
        // SAFETY: These requests write a number.
        assert_eq!(unsafe { get(self.state, request, &mut value as *mut i32) }, 0);
        value
    }

    /// A negative result is an error.
    pub(crate) fn decode<S: ReferenceSample>(&mut self, packet: &[u8], out: &mut [S], correction: bool) -> i32 {
        type Decode<S> = unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut S, i32, i32) -> i32;
        let decode = self.reference.function::<Decode<S>>(S::DECODE);
        let data = if packet.is_empty() {
            std::ptr::null()
        } else {
            packet.as_ptr()
        };
        let len = out.len() / self.channels;
        // SAFETY: The lengths are those of the buffers.
        unsafe {
            decode(
                self.state,
                data,
                packet.len() as i32,
                out.as_mut_ptr(),
                len as i32,
                correction.into(),
            )
        }
    }
}

pub(crate) trait ReferenceSample: Sample + PartialEq + std::fmt::Debug {
    const DECODE: &'static str;
    const ENCODE: &'static str;
}

impl ReferenceSample for f32 {
    const DECODE: &'static str = "opus_decode_float";
    const ENCODE: &'static str = "opus_encode_float";
}

impl ReferenceSample for i16 {
    const DECODE: &'static str = "opus_decode";
    const ENCODE: &'static str = "opus_encode";
}

pub(crate) struct ReferenceEncoder<'a> {
    reference: &'a Reference,
    state: *mut c_void,
    channels: usize,
}

impl Drop for ReferenceEncoder<'_> {
    fn drop(&mut self) {
        let destroy = self
            .reference
            .function::<unsafe extern "C" fn(*mut c_void)>("opus_encoder_destroy");
        // SAFETY: The state is not used after this.
        unsafe { destroy(self.state) };
    }
}

impl ReferenceEncoder<'_> {
    const AUTO: i32 = -1000;

    pub(crate) fn set_settings(&mut self, settings: &EncoderSettings) {
        let set = self
            .reference
            .function::<unsafe extern "C" fn(*mut c_void, i32, ...) -> i32>("opus_encoder_ctl");
        let bandwidth = |bandwidth| match bandwidth {
            Bandwidth::Narrow => 1101,
            Bandwidth::Medium => 1102,
            Bandwidth::Wide => 1103,
            Bandwidth::SuperWide => 1104,
            Bandwidth::Full => 1105,
        };
        let requests = [
            (
                4002,
                match settings.bitrate {
                    Bitrate::Auto => Self::AUTO,
                    Bitrate::Max => -1,
                    Bitrate::BitsPerSecond(rate) => rate as i32,
                },
            ),
            (4004, bandwidth(settings.max_bandwidth)),
            (4006, (settings.rate_control != RateControl::Constant).into()),
            (4008, settings.bandwidth.map_or(Self::AUTO, bandwidth)),
            (4010, settings.complexity.into()),
            (
                4012,
                match settings.error_correction {
                    ErrorCorrection::Off => 0,
                    ErrorCorrection::On => 1,
                    ErrorCorrection::VoiceOnly => 2,
                },
            ),
            (4014, settings.loss_percent.into()),
            (4016, settings.dtx.into()),
            (4020, (settings.rate_control == RateControl::ConstrainedVariable).into()),
            (
                4022,
                settings.channels.map_or(Self::AUTO, |channels| channels.count() as i32),
            ),
            (
                4024,
                match settings.signal {
                    Signal::Auto => Self::AUTO,
                    Signal::Voice => 3001,
                    Signal::Music => 3002,
                },
            ),
            (4036, settings.depth.into()),
            (4042, settings.independent.into()),
            (4046, settings.no_phase_inversion.into()),
        ];
        for (request, value) in requests {
            // SAFETY: These requests take a number.
            assert_eq!(unsafe { set(self.state, request, value) }, 0, "{request} {value}");
        }
    }

    pub(crate) fn final_range(&mut self) -> u32 {
        let get = self
            .reference
            .function::<unsafe extern "C" fn(*mut c_void, i32, ...) -> i32>("opus_encoder_ctl");
        let mut value = 0u32;
        // SAFETY: This request writes a number.
        assert_eq!(unsafe { get(self.state, 4031, &mut value as *mut u32) }, 0);
        value
    }

    /// Returns the length of the packet, or none for an error.
    pub(crate) fn encode<S: ReferenceSample>(&mut self, samples: &[S], packet: &mut [u8]) -> Option<usize> {
        type Encode<S> = unsafe extern "C" fn(*mut c_void, *const S, i32, *mut u8, i32) -> i32;
        let encode = self.reference.function::<Encode<S>>(S::ENCODE);
        let len = (samples.len() / self.channels) as i32;
        // SAFETY: The lengths are those of the buffers.
        let result = unsafe {
            encode(
                self.state,
                samples.as_ptr(),
                len,
                packet.as_mut_ptr(),
                packet.len() as i32,
            )
        };
        usize::try_from(result).ok()
    }
}
