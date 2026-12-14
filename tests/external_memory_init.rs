use std::ffi::{c_char, c_int, c_void, CStr};
use valkey_module::{raw, Context, Status};

extern "C" fn incr(_bytes: usize) -> c_int {
    Status::Ok as c_int
}

unsafe extern "C" fn get_api(name: *const c_char, out: *mut c_void) -> c_int {
    if CStr::from_ptr(name).to_bytes() == b"ValkeyModule_IncrExternalMemory" {
        *(out as *mut Option<extern "C" fn(usize) -> c_int>) = Some(incr);
        Status::Ok as c_int
    } else {
        Status::Err as c_int
    }
}

#[test]
fn optional_valkey_apis_resolve_through_redis_get_api() {
    // SAFETY: This is the only test in this process, with no server or other
    // API users. The fake lookup writes a pointer with the generated ABI.
    unsafe {
        raw::RedisModule_GetApi = Some(get_api);
        raw::init_optional_valkey_api();
        raw::RedisModule_GetApi = None;
    }
    let ctx = Context::new(std::ptr::null_mut());
    ctx.incr_external_memory(4096).unwrap();
    assert!(ctx.decr_external_memory(4096).is_err());
}
