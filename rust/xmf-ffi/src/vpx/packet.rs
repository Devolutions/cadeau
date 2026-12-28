use core::ffi::c_int;
use core::ptr;
use std::sync::Arc;

use crate::guard;
use crate::vpx::XmfVpxFrame;

/// Output of the encoder. It stays valid after the next call to the encoder.
#[derive(Debug)]
pub struct XmfVpxPacket {
    frame: Arc<XmfVpxFrame>,
}

impl XmfVpxPacket {
    pub(super) fn into_raw(frame: Arc<XmfVpxFrame>) -> *mut Self {
        Box::into_raw(Box::new(Self { frame }))
    }
}

/// Releases a packet. The frames that come from it stay valid.
///
/// # Safety
///
/// `packet` must be null or come from [`XmfVpxEncoder_GetPacket`](crate::XmfVpxEncoder_GetPacket), and must not be used
/// again.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxPacket_Destroy(packet: *mut XmfVpxPacket) {
    guard((), || {
        if !packet.is_null() {
            // SAFETY: `into_raw` made this pointer, and the caller gives up its ownership.
            drop(unsafe { Box::from_raw(packet) });
        }
    });
}

/// Returns a `XmfVpxPacketKind`, or -1 if `packet` is null. The encoder only makes frames.
#[no_mangle]
pub extern "C" fn XmfVpxPacket_GetKind(packet: *const XmfVpxPacket) -> c_int {
    const FRAME: c_int = 0;

    if packet.is_null() {
        -1
    } else {
        FRAME
    }
}

/// Returns the frame of a packet, which must be released with [`XmfVpxFrame_Destroy`](crate::XmfVpxFrame_Destroy), or
/// null if `packet` is null.
///
/// # Safety
///
/// `packet` must be null or a valid packet.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxPacket_GetFrame(packet: *const XmfVpxPacket) -> *mut XmfVpxFrame {
    guard(ptr::null_mut(), || {
        // SAFETY: Same contract.
        let packet = unsafe { packet.as_ref() };
        packet.map_or(ptr::null_mut(), |packet| {
            Arc::into_raw(Arc::clone(&packet.frame)).cast_mut()
        })
    })
}

/// Returns whether `packet` is null.
#[no_mangle]
pub extern "C" fn XmfVpxPacket_IsEmpty(packet: *const XmfVpxPacket) -> bool {
    packet.is_null()
}
