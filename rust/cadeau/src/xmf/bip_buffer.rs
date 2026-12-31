use std::rc::Rc;

use xmf_sys::{
    XmfBipBuffer, XmfBipBuffer_BufferSize, XmfBipBuffer_Clear, XmfBipBuffer_Free, XmfBipBuffer_Grow, XmfBipBuffer_New,
    XmfBipBuffer_Read, XmfBipBuffer_UsedSize, XmfBipBuffer_Write,
};

/// Bytes between a recorder, which writes them, and the application, which reads them.
///
/// Cloning gives another handle to the same bytes. For a live recording, give a clone to
/// [`RecorderBuilder::bip_buffer`](crate::xmf::recorder::RecorderBuilder::bip_buffer), and read from the other handle.
#[derive(Clone)]
pub struct BipBuffer {
    // INVARIANT: The pointer of `_owner`.
    ptr: *mut XmfBipBuffer,
    _owner: Rc<Owner>,
}

/// Releases the buffer after its last handle.
struct Owner(*mut XmfBipBuffer);

impl BipBuffer {
    #[inline]
    pub fn new(size: usize) -> Self {
        // SAFETY: FFI call with no outstanding precondition.
        let ptr = unsafe { XmfBipBuffer_New(size) };

        Self {
            ptr,
            _owner: Rc::new(Owner(ptr)),
        }
    }

    #[inline]
    pub fn grow(&mut self, size: usize) -> bool {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfBipBuffer_Grow(self.ptr, size) }
    }

    #[inline]
    pub fn clear(&mut self) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfBipBuffer_Clear(self.ptr) }
    }

    #[inline]
    pub fn used_size(&mut self) -> usize {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfBipBuffer_UsedSize(self.ptr) }
    }

    #[inline]
    pub fn buffer_size(&mut self) -> usize {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfBipBuffer_BufferSize(self.ptr) }
    }

    #[inline]
    pub fn read(&mut self, data: &mut [u8]) -> usize {
        // SAFETY: data.as_ptr() is pointing to an array of data.size() elements.
        let n = unsafe { XmfBipBuffer_Read(self.ptr, data.as_mut_ptr(), data.len()) };
        usize::try_from(n).expect("n is never negative and is logically used as a pointer-sized type")
    }

    #[inline]
    pub fn write(&mut self, data: &[u8]) -> usize {
        // SAFETY: data.as_ptr() is pointing to an array of data.size() elements.
        let n = unsafe { XmfBipBuffer_Write(self.ptr, data.as_ptr(), data.len()) };
        usize::try_from(n).expect("n is never negative and is logically used as a pointer-sized type")
    }

    /// Returns a raw pointer to the underlying FFI handle.
    #[inline]
    pub const fn as_ptr(&self) -> *mut XmfBipBuffer {
        self.ptr
    }
}

impl Drop for Owner {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: Data owned by this type, and we are not going to use it again after executing drop.
        unsafe { XmfBipBuffer_Free(self.0) };
    }
}
