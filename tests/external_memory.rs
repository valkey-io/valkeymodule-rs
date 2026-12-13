use std::ffi::c_int;
use valkey_module::{raw, Context, Status, ValkeyError};

extern "C" fn incr(bytes: usize) -> c_int {
    if bytes == usize::MAX {
        Status::Err as c_int
    } else {
        Status::Ok as c_int
    }
}

extern "C" fn decr(bytes: usize) -> c_int {
    if bytes == 4096 {
        Status::Ok as c_int
    } else {
        Status::Err as c_int
    }
}

#[test]
fn external_memory_checks_availability_and_forwards_bytes_and_status() {
    let ctx = Context::new(std::ptr::null_mut());
    assert!(matches!(
        ctx.incr_external_memory(4096),
        Err(ValkeyError::Str(
            "API ValkeyModule_IncrExternalMemory is not available"
        ))
    ));
    assert!(matches!(
        ctx.decr_external_memory(4096),
        Err(ValkeyError::Str(
            "API ValkeyModule_DecrExternalMemory is not available"
        ))
    ));

    // SAFETY: This is the only test in this process, with no server or other
    // API users. Both callbacks have the generated ABI and live for the process.
    unsafe {
        raw::ValkeyModule_IncrExternalMemory = Some(incr);
        raw::ValkeyModule_DecrExternalMemory = Some(decr);
    }
    ctx.incr_external_memory(4096).unwrap();
    assert!(ctx.incr_external_memory(usize::MAX).is_err());
    ctx.decr_external_memory(4096).unwrap();
    assert!(ctx.decr_external_memory(4097).is_err());
}
