use xmf_sys::{
    XmfVpxEncoder, XmfVpxEncoderConfig, XmfVpxEncoderErrorCode, XmfVpxEncoderRateControl, XmfVpxEncoder_Create,
    XmfVpxEncoder_CreateEx, XmfVpxEncoder_Destroy, XmfVpxEncoder_EncodeFrame, XmfVpxEncoder_Flush,
    XmfVpxEncoder_FreeEncodedFrame, XmfVpxEncoder_GetEncodedFrame, XmfVpxEncoder_GetLastCreateError,
    XmfVpxEncoder_GetLastError, XmfVpxEncoder_GetPacket, XMF_VPX_UNSET,
};

use crate::xmf::vpx::{VpxCodec, VpxError, VpxImage, VpxPacket};

#[derive(Debug, Clone, Copy)]
pub enum VpxEncoderPreset {
    Default,
    Sane,
    BestPerformance,
}

/// Rate control mode (libvpx `rc_end_usage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VpxRateControlMode {
    /// Constant bitrate (default).
    Cbr,
    /// Variable bitrate.
    Vbr,
    /// Constrained quality: `cq_level` is the quality floor, the target bitrate is the cap.
    Cq,
    /// Constant quality: `cq_level` drives the quantizer, the target bitrate is ignored.
    Q,
}

/// libvpx encode deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VpxEncoderDeadline {
    /// `VPX_DL_REALTIME` (default).
    Realtime,
    /// `VPX_DL_GOOD_QUALITY`, for offline encoding.
    GoodQuality,
}

/// Optional rate control settings. `None` keeps the preset or libvpx default.
///
/// [`VpxRateControl::default()`] configures the encoder exactly like a builder without rate control.
#[derive(Debug, Clone, Copy)]
pub struct VpxRateControl {
    pub mode: VpxRateControlMode,
    /// `VP8E_SET_CQ_LEVEL` (0..=63). Used by [`VpxRateControlMode::Cq`] and [`VpxRateControlMode::Q`].
    pub cq_level: Option<u8>,
    /// `rc_min_quantizer` (0..=63).
    pub min_quantizer: Option<u8>,
    /// `rc_max_quantizer` (0..=63).
    pub max_quantizer: Option<u8>,
    /// `kf_max_dist`, in frames.
    pub kf_max_dist: Option<u32>,
    pub deadline: VpxEncoderDeadline,
    /// `VP8E_SET_CPUUSED`, overrides the preset value.
    pub cpu_used: Option<i8>,
}

impl Default for VpxRateControl {
    fn default() -> Self {
        Self {
            mode: VpxRateControlMode::Cbr,
            cq_level: None,
            min_quantizer: None,
            max_quantizer: None,
            kf_max_dist: None,
            deadline: VpxEncoderDeadline::Realtime,
            cpu_used: None,
        }
    }
}

impl VpxRateControl {
    fn to_raw(self) -> Result<XmfVpxEncoderRateControl, VpxError> {
        let opt = |v: Option<u8>| v.map_or(XMF_VPX_UNSET, i32::from);
        let kf_max_dist = match self.kf_max_dist {
            Some(v) => i32::try_from(v).map_err(|_| VpxError::Internal("kf_max_dist out of range"))?,
            None => XMF_VPX_UNSET,
        };

        Ok(XmfVpxEncoderRateControl {
            end_usage: match self.mode {
                VpxRateControlMode::Cbr => xmf_sys::XmfVpxRateControlMode::Cbr,
                VpxRateControlMode::Vbr => xmf_sys::XmfVpxRateControlMode::Vbr,
                VpxRateControlMode::Cq => xmf_sys::XmfVpxRateControlMode::Cq,
                VpxRateControlMode::Q => xmf_sys::XmfVpxRateControlMode::Q,
            },
            cq_level: opt(self.cq_level),
            min_quantizer: opt(self.min_quantizer),
            max_quantizer: opt(self.max_quantizer),
            kf_max_dist,
            deadline: match self.deadline {
                VpxEncoderDeadline::Realtime => xmf_sys::XmfVpxEncoderDeadline::Realtime,
                VpxEncoderDeadline::GoodQuality => xmf_sys::XmfVpxEncoderDeadline::GoodQuality,
            },
            cpu_used: self.cpu_used.map_or(XMF_VPX_UNSET, i32::from),
            ..XmfVpxEncoderRateControl::default()
        })
    }
}

pub struct VpxEncoderBuilder {
    codec: VpxCodec,
    width: u32,
    height: u32,
    bitrate: u32,
    timebase_num: i32,
    timebase_den: i32,
    threads: u32,
    preset: VpxEncoderPreset,
    rate_control: Option<VpxRateControl>,
}

pub struct VpxEncoder {
    // INVARIANT: A valid pointer to a properly initialized XmfVpxEncoder.
    // INVARIANT: The pointer is owned.
    ptr: *mut XmfVpxEncoder,
}

impl VpxEncoder {
    pub fn builder() -> VpxEncoderBuilder {
        VpxEncoderBuilder::new()
    }

    pub fn encode_frame(
        &mut self,
        image: &VpxImage<'_>,
        pts: i64,
        duration: usize,
        flags: u32,
    ) -> Result<(), VpxError> {
        // SAFETY: Per invariant, the pointer is valid.
        let ret = unsafe { XmfVpxEncoder_EncodeFrame(self.ptr, image.ptr, pts, duration, flags) };

        if ret != 0 {
            return Err(self.last_error());
        }

        Ok(())
    }

    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, VpxError> {
        let mut output: *mut u8 = std::ptr::null_mut();
        let mut output_size: usize = 0;

        // SAFETY: FFI call with no outstanding precondition.
        let ret = unsafe { XmfVpxEncoder_GetEncodedFrame(self.ptr, &mut output, &mut output_size) };

        if ret == 0 {
            if output.is_null() {
                return Ok(None);
            }
            let mut vec = vec![0u8; output_size];

            // SAFETY: Safe to call since we have allocated the vector with the correct size.
            unsafe {
                std::ptr::copy_nonoverlapping(output, vec.as_mut_ptr(), output_size);
            }

            // SAFETY: safe to call as we immediately copy the data to a Vec.
            unsafe {
                XmfVpxEncoder_FreeEncodedFrame(output);
            }

            Ok(Some(vec))
        } else {
            Err(self.last_error())
        }
    }

    pub fn packet_iterator(&mut self) -> PacketIterator<'_> {
        PacketIterator::new(self)
    }

    pub fn flush(&mut self) -> Result<(), VpxError> {
        // SAFETY: FFI call with no outstanding precondition.
        let ret = unsafe { XmfVpxEncoder_Flush(self.ptr) };

        if ret == 0 {
            Ok(())
        } else {
            Err(self.last_error())
        }
    }

    fn last_error(&self) -> VpxError {
        // SAFETY: FFI call with no outstanding precondition.
        let error = unsafe { XmfVpxEncoder_GetLastError(self.ptr) };
        error.into()
    }
}

type VpxCodecIter = *const std::ffi::c_void;

pub struct PacketIterator<'encoder> {
    iter: VpxCodecIter,
    encoder: &'encoder mut VpxEncoder,
}

impl<'encoder> PacketIterator<'encoder> {
    fn new(encoder: &'encoder mut VpxEncoder) -> Self {
        Self {
            iter: std::ptr::null_mut(),
            encoder,
        }
    }
}

impl<'encoder> Iterator for PacketIterator<'encoder> {
    type Item = VpxPacket<'encoder>;

    fn next(&'_ mut self) -> Option<Self::Item> {
        // SAFETY: Per invariant, the pointer is valid.
        let ptr = unsafe { XmfVpxEncoder_GetPacket(self.encoder.ptr, &mut self.iter) };

        if ptr.is_null() {
            return None;
        }

        // SAFETY:
        // - XmfVpxEncoder_GetPacket will always return a valid pointer or null.
        // - The null case is handled above.
        let packet = unsafe { VpxPacket::from_raw(ptr) };

        if packet.is_empty() {
            return None;
        }

        Some(packet)
    }
}

impl Drop for VpxEncoder {
    fn drop(&mut self) {
        // SAFETY: VpxEncoder is owning the pointer.
        unsafe {
            XmfVpxEncoder_Destroy(self.ptr);
        };
    }
}

impl Default for VpxEncoderBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl VpxEncoderBuilder {
    pub fn new() -> Self {
        Self {
            codec: VpxCodec::VP8,
            width: 0,
            height: 0,
            bitrate: 0,
            timebase_num: 0,
            timebase_den: 0,
            threads: 0,
            preset: VpxEncoderPreset::Default,
            rate_control: None,
        }
    }

    #[must_use]
    pub fn codec(mut self, codec: VpxCodec) -> Self {
        self.codec = codec;
        self
    }

    #[must_use]
    pub fn width(mut self, width: u32) -> Self {
        self.width = width;
        self
    }

    #[must_use]
    pub fn height(mut self, height: u32) -> Self {
        self.height = height;
        self
    }

    #[must_use]
    pub fn bitrate(mut self, bitrate: u32) -> Self {
        self.bitrate = bitrate;
        self
    }

    #[must_use]
    pub fn timebase_num(mut self, timebase_num: i32) -> Self {
        self.timebase_num = timebase_num;
        self
    }

    #[must_use]
    pub fn timebase_den(mut self, timebase_den: i32) -> Self {
        self.timebase_den = timebase_den;
        self
    }

    #[must_use]
    pub fn threads(mut self, threads: u32) -> Self {
        self.threads = threads;
        self
    }

    #[must_use]
    pub fn preset(mut self, preset: VpxEncoderPreset) -> Self {
        self.preset = preset;
        self
    }

    /// Overrides rate control. Requires an XMF build that exports `XmfVpxEncoder_CreateEx`.
    #[must_use]
    pub fn rate_control(mut self, rate_control: VpxRateControl) -> Self {
        self.rate_control = Some(rate_control);
        self
    }

    pub fn build(self) -> Result<VpxEncoder, VpxError> {
        let preset = match self.preset {
            VpxEncoderPreset::Default => xmf_sys::XmfVpxEncoderPreset::Default,
            VpxEncoderPreset::Sane => xmf_sys::XmfVpxEncoderPreset::Sane,
            VpxEncoderPreset::BestPerformance => xmf_sys::XmfVpxEncoderPreset::BestPerformance,
        };

        let config = XmfVpxEncoderConfig {
            codec: self.codec.into(),
            width: self.width,
            height: self.height,
            bitrate: self.bitrate,
            timebase_num: self.timebase_num,
            timebase_den: self.timebase_den,
            threads: self.threads,
            preset,
        };

        let ptr = match self.rate_control {
            // SAFETY: FFI call with no outstanding precondition.
            None => unsafe { XmfVpxEncoder_Create(config) },
            Some(rate_control) => {
                let raw = rate_control.to_raw()?;
                // SAFETY: `raw` is a valid XmfVpxEncoderRateControl that outlives the call.
                unsafe { XmfVpxEncoder_CreateEx(config, &raw) }
            }
        };

        if ptr.is_null() {
            let error = unsafe { XmfVpxEncoder_GetLastCreateError() };
            if matches!(error.code, XmfVpxEncoderErrorCode::NoError) {
                return Err(VpxError::Internal("XmfVpxEncoder_Create returned null"));
            }
            return Err(error.into());
        }

        Ok(VpxEncoder { ptr })
    }
}
