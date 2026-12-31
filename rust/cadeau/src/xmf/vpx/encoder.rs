use std::ffi::c_ulong;

use xmf_sys::{
    XmfVpxEncoder, XmfVpxEncoderConfig, XmfVpxEncoderErrorCode, XmfVpxEncoderQuantizerRange, XmfVpxEncoder_Create,
    XmfVpxEncoder_CreateEx, XmfVpxEncoder_Destroy, XmfVpxEncoder_EncodeBgra, XmfVpxEncoder_EncodeFrame,
    XmfVpxEncoder_Flush, XmfVpxEncoder_FreeEncodedFrame, XmfVpxEncoder_GetEncodedFrame,
    XmfVpxEncoder_GetLastCreateError, XmfVpxEncoder_GetLastError, XmfVpxEncoder_GetPacket, XMF_VPX_TRANSPARENT,
    XMF_VPX_TRANSPARENT_FLAT, XMF_VPX_UNSET,
};

use crate::xmf::vpx::{VpxCodec, VpxError, VpxImage, VpxImageFormat, VpxPacket};

#[derive(Debug, Clone, Copy)]
pub enum VpxEncoderPreset {
    Default,
    Sane,
    BestPerformance,
}

/// How an encoder uses the alpha of the images. It is ignored by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VpxTransparency {
    /// Leaves the colors as they are, even where nobody sees them.
    KeepColors,
    /// Makes the colors of the areas where the alpha is 0 black. The output is smaller if these colors are complex, such as a part of
    /// a photo. Otherwise this gains nothing.
    FlatColors,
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
    min_quantizer: Option<u8>,
    max_quantizer: Option<u8>,
    image_format: Option<VpxImageFormat>,
    transparency: Option<VpxTransparency>,
    alpha_quantizer: Option<u8>,
}

pub struct VpxEncoder {
    // INVARIANT: A valid pointer to a properly initialized XmfVpxEncoder.
    // INVARIANT: The pointer is owned.
    ptr: *mut XmfVpxEncoder,
    // INVARIANT: This is the size of the images of the encoder.
    width: u32,
    height: u32,
}

impl VpxEncoder {
    pub fn builder() -> VpxEncoderBuilder {
        VpxEncoderBuilder::new()
    }

    /// Encodes an image, which is shown at `pts` during `duration`, in units of the timebase.
    ///
    /// On Windows, durations above [`u32::MAX`] are refused.
    pub fn encode_frame(
        &mut self,
        image: &VpxImage<'_>,
        pts: i64,
        duration: usize,
        flags: u32,
    ) -> Result<(), VpxError> {
        // `unsigned long` has 32 bits on Windows.
        let duration = c_ulong::try_from(duration).map_err(|_| VpxError::Other("frame duration is too long"))?;

        // SAFETY: Per invariant, the pointer is valid.
        let ret = unsafe { XmfVpxEncoder_EncodeFrame(self.ptr, image.ptr, pts, duration, flags) };

        if ret != 0 {
            return Err(self.last_error());
        }

        Ok(())
    }

    /// Same as [`Self::encode_frame`], with an image in BGRA that has the size of the encoder.
    ///
    /// The alpha is ignored, unless the encoder has [`VpxEncoderBuilder::transparency`].
    ///
    /// The rows are `stride` bytes apart. The image is converted to the format of the encoder, with the colors of
    /// [`Recorder`](crate::xmf::recorder::Recorder): BT.709 and the full range. The stream does not tell this: a WebM file must.
    ///
    /// # Errors
    ///
    /// Fails if `bgra` or `stride` is too small, or if the encoder fails.
    pub fn encode_bgra(
        &mut self,
        bgra: &[u8],
        stride: usize,
        pts: i64,
        duration: usize,
        flags: u32,
    ) -> Result<(), VpxError> {
        const TOO_SMALL: VpxError = VpxError::Other("the image is smaller than the encoder");

        // `unsigned long` has 32 bits on Windows.
        let duration = c_ulong::try_from(duration).map_err(|_| VpxError::Other("frame duration is too long"))?;
        let step = u32::try_from(stride).map_err(|_| VpxError::Other("the stride is too large"))?;
        let to_usize = |value: u32| usize::try_from(value).ok();
        let row_len = to_usize(self.width).and_then(|width| width.checked_mul(4));
        let row_len = row_len.filter(|len| *len <= stride).ok_or(TOO_SMALL)?;
        let last_row = to_usize(self.height).and_then(|height| height.checked_sub(1)?.checked_mul(stride));
        let len = last_row.and_then(|start| start.checked_add(row_len)).ok_or(TOO_SMALL)?;
        if bgra.len() < len {
            return Err(TOO_SMALL);
        }

        // SAFETY: Per invariant, the pointer is valid, and the image has this size. All its rows are in the slice.
        let ret = unsafe { XmfVpxEncoder_EncodeBgra(self.ptr, bgra.as_ptr(), step, pts, duration, flags) };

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
            min_quantizer: None,
            max_quantizer: None,
            image_format: None,
            transparency: None,
            alpha_quantizer: None,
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

    /// Sets the lowest (best quality) quantizer the encoder may use, in `0..=63`.
    ///
    /// Unset keeps the libvpx default. [`Self::build`] fails if it exceeds the max quantizer.
    /// Setting it requires an XMF build that exports `XmfVpxEncoder_CreateEx`.
    #[must_use]
    pub fn min_quantizer(mut self, min_quantizer: u8) -> Self {
        self.min_quantizer = Some(min_quantizer);
        self
    }

    /// Sets the highest (worst quality) quantizer the encoder may use, in `0..=63`.
    ///
    /// Unset keeps the libvpx default of 63. A lower cap keeps frames sharp when the bitrate budget is too small
    /// for them, such as sparse frames in a re-encoded recording, at the cost of a larger output.
    /// Setting it requires an XMF build that exports `XmfVpxEncoder_CreateEx`.
    #[must_use]
    pub fn max_quantizer(mut self, max_quantizer: u8) -> Self {
        self.max_quantizer = Some(max_quantizer);
        self
    }

    /// Sets the format of the images to encode: [`VpxImageFormat::I420`], or [`VpxImageFormat::I444`] with VP9.
    ///
    /// Unset is [`VpxImageFormat::I420`]. [`VpxImageFormat::I444`] keeps the colors of small text, and takes more time and
    /// space. Players decode such videos without the graphics card, and Safari probably does not play them.
    ///
    /// The encoder refuses the images of the other format. [`Self::build`] fails if the encoder does not have this format.
    /// Setting it requires the XMF library written in Rust: older ones ignore it, and then refuse the images.
    #[must_use]
    pub fn image_format(mut self, image_format: VpxImageFormat) -> Self {
        self.image_format = Some(image_format);
        self
    }

    /// Encodes the alpha of the images too, for [`VpxFrame::alpha`](crate::xmf::vpx::VpxFrame::alpha).
    ///
    /// Only [`VpxEncoder::encode_bgra`] can then be used, and the colors must not be multiplied by the alpha. The bitrate and the
    /// other quantizers are for the colors only. This needs a second encoder: an image of 1280x720 usually takes 1 to 5 ms more, and the
    /// memory increases by 10 bytes per pixel for VP8, and by 20 for VP9.
    ///
    /// Chrome, Edge and Firefox show the transparency. Safari shows the videos as opaque: WebKit only got the transparency in November 2026.
    ///
    /// Setting it requires the XMF library written in Rust: older ones ignore it.
    #[must_use]
    pub fn transparency(mut self, transparency: VpxTransparency) -> Self {
        self.transparency = Some(transparency);
        self
    }

    /// Sets the quantizer of the transparency, in `0..=63`. Lower values give a better quality.
    ///
    /// It is the same for all the frames. Unset is 12, where no difference is visible at the edges. 0 is lossless with VP9.
    #[must_use]
    pub fn alpha_quantizer(mut self, alpha_quantizer: u8) -> Self {
        self.alpha_quantizer = Some(alpha_quantizer);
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

        let is_usual = self.min_quantizer.is_none()
            && self.max_quantizer.is_none()
            && self.image_format.is_none()
            && self.transparency.is_none()
            && self.alpha_quantizer.is_none();
        let ptr = if is_usual {
            // SAFETY: FFI call with no outstanding precondition.
            unsafe { XmfVpxEncoder_Create(config) }
        } else {
            let quantizer_range = XmfVpxEncoderQuantizerRange {
                min_quantizer: self.min_quantizer.map_or(XMF_VPX_UNSET, i32::from),
                max_quantizer: self.max_quantizer.map_or(XMF_VPX_UNSET, i32::from),
                image_format: self.image_format.map_or(XMF_VPX_UNSET, |format| format.0),
                transparency: match self.transparency {
                    None => XMF_VPX_UNSET,
                    Some(VpxTransparency::KeepColors) => XMF_VPX_TRANSPARENT,
                    Some(VpxTransparency::FlatColors) => XMF_VPX_TRANSPARENT_FLAT,
                },
                alpha_quantizer: self.alpha_quantizer.map_or(XMF_VPX_UNSET, i32::from),
                ..XmfVpxEncoderQuantizerRange::default()
            };
            // SAFETY: `quantizer_range` is a valid, initialized struct that outlives the call.
            unsafe { XmfVpxEncoder_CreateEx(config, &quantizer_range) }
        };

        if ptr.is_null() {
            // SAFETY: FFI call with no outstanding precondition.
            let error = unsafe { XmfVpxEncoder_GetLastCreateError() };
            if matches!(error.code, XmfVpxEncoderErrorCode::NoError) {
                return Err(VpxError::Internal("XmfVpxEncoder_Create(Ex) returned null"));
            }
            return Err(error.into());
        }

        Ok(VpxEncoder {
            ptr,
            width: self.width,
            height: self.height,
        })
    }
}
