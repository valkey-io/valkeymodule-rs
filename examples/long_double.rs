use std::ffi::{c_int, c_void};
use std::ptr;
use valkey_module::alloc::ValkeyAlloc;
use valkey_module::logging::{log_io_error, ValkeyLogLevel};
use valkey_module::native_types::ValkeyType;
use valkey_module::{
    raw, valkey_module, Context, LongDouble, ValkeyError, ValkeyResult, ValkeyString, ValkeyValue,
};

static NUMBER: ValkeyType = ValkeyType::new(
    "longdbl01",
    0,
    raw::RedisModuleTypeMethods {
        version: raw::REDISMODULE_TYPE_METHOD_VERSION as u64,
        rdb_load: Some(load),
        rdb_save: Some(save),
        free: Some(free),
        aof_rewrite: None,
        mem_usage: None,
        digest: None,
        aux_load: None,
        aux_save: None,
        aux_save_triggers: 0,
        free_effort: None,
        unlink: None,
        copy: None,
        defrag: None,
        free_effort2: None,
        unlink2: None,
        copy2: None,
        mem_usage2: None,
        aux_save2: None,
    },
);

unsafe extern "C" fn free(value: *mut c_void) {
    // SAFETY: Both set_value and load transfer a boxed LongDouble to the server.
    unsafe { drop(Box::from_raw(value.cast::<LongDouble>())) }
}

unsafe extern "C" fn save(io: *mut raw::RedisModuleIO, value: *mut c_void) {
    // SAFETY: The server lends the stream and a live NUMBER for this callback.
    let result = unsafe { raw::save_long_double(&mut *io, *value.cast::<LongDouble>()) };
    if let Err(err) = result {
        log_io_error(io, ValkeyLogLevel::Warning, &err.to_string());
    }
}

unsafe extern "C" fn load(io: *mut raw::RedisModuleIO, version: c_int) -> *mut c_void {
    if version != 0 {
        return ptr::null_mut();
    }
    // SAFETY: The server lends this stream exclusively for the load callback.
    match raw::load_long_double(unsafe { &mut *io }) {
        Ok(value) => Box::into_raw(Box::new(value)).cast(),
        Err(err) => {
            log_io_error(io, ValkeyLogLevel::Warning, &err.to_string());
            ptr::null_mut()
        }
    }
}

fn set(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    let [_, key, input] = args.as_slice() else {
        return Err(ValkeyError::WrongArity);
    };
    let value = input.parse_long_double()?;
    let formatted = ctx.create_string_from_long_double(value, false)?;
    ctx.open_key_writable(key)?.set_value(&NUMBER, value)?;
    ctx.replicate_verbatim();
    Ok(formatted.into())
}

fn get(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    let [_, key] = args.as_slice() else {
        return Err(ValkeyError::WrongArity);
    };
    let key = ctx.open_key(key);
    let Some(value) = key.get_value::<LongDouble>(&NUMBER)? else {
        return Ok(ValkeyValue::Null);
    };
    ctx.reply_with_long_double(*value)?;
    Ok(ValkeyValue::NoReply)
}

fn init(ctx: &Context, _args: &[ValkeyString]) -> raw::Status {
    ctx.set_module_options(raw::ModuleOptions::HANDLE_IO_ERRORS);
    raw::Status::Ok
}

valkey_module! {
    name: "long_double",
    version: 1,
    allocator: (ValkeyAlloc, ValkeyAlloc),
    data_types: [NUMBER,],
    init: init,
    commands: [
        ["ld.set", set, "write deny-oom", 1, 1, 1],
        ["ld.get", get, "readonly", 1, 1, 1],
    ],
}

#[cfg(all(test, feature = "test-shims"))]
#[test]
fn loader_receives_io_errors() {
    let ctx = Context::test();
    assert_eq!(init(&ctx, &[]), raw::Status::Ok);
    assert!(ctx
        .module_options()
        .contains(raw::ModuleOptions::HANDLE_IO_ERRORS));
}
