//! Functions of the application that receive the progress of a long work.

use std::any::Any;
use std::ffi::{c_int, c_void};
use std::ops::ControlFlow;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::ptr;

type ProgressFn = unsafe extern "C" fn(*mut c_void, u64, u64) -> bool;

/// What the library gives back to [`report`].
struct Caller<F> {
    progress: F,
    /// Panic of the function, which must not go through the library.
    panic: Option<Box<dyn Any + Send>>,
}

/// Calls `run` with a C function and its context, which it can use until it returns. `progress` then receives numbers from 0 to 1.
///
/// A panic of `progress` stops the work, and goes on after it.
pub(crate) fn with_progress<F: FnMut(f64) -> ControlFlow<()>>(
    progress: F,
    run: impl FnOnce(ProgressFn, *mut c_void) -> c_int,
) -> c_int {
    let mut caller = Caller { progress, panic: None };
    let context: *mut Caller<F> = ptr::addr_of_mut!(caller);
    let result = run(report::<F>, context.cast());
    if let Some(panic) = caller.panic {
        resume_unwind(panic);
    }
    result
}

/// # Safety
///
/// `context` must be a valid `Caller<F>` that nothing else uses.
unsafe extern "C" fn report<F: FnMut(f64) -> ControlFlow<()>>(context: *mut c_void, done: u64, total: u64) -> bool {
    // SAFETY: Same contract.
    let caller = unsafe { &mut *context.cast::<Caller<F>>() };
    if caller.panic.is_some() {
        return false;
    }
    let progress = if total == 0 {
        0.0
    } else {
        (done as f64 / total as f64).min(1.0)
    };
    match catch_unwind(AssertUnwindSafe(|| (caller.progress)(progress))) {
        Ok(flow) => flow.is_continue(),
        Err(panic) => {
            caller.panic = Some(panic);
            false
        }
    }
}
