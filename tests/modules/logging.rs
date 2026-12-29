use std::os::raw::c_int;
use valkey_module::alloc::ValkeyAlloc;
use valkey_module::logging::{log_io_error, ValkeyLogLevel};
use valkey_module::native_types::ValkeyType;
use valkey_module::{raw, valkey_module, Context, Status, ValkeyError, ValkeyResult, ValkeyString};

fn init(ctx: &Context, _args: &[ValkeyString]) -> Status {
    ctx.log_notice("ordinary logger: 100%% complete");
    Status::Ok
}

fn log_nuls(ctx: &Context, _args: Vec<ValkeyString>) -> ValkeyResult {
    // Keep a Rust panic inside the test command so the client can report the failure.
    std::panic::catch_unwind(|| ctx.log_notice("\0left\0right\0"))
        .map_err(|_| ValkeyError::Str("Context::log_notice panicked on a NUL byte"))?;
    Ok("OK".into())
}

fn log_format_string(ctx: &Context, _args: Vec<ValkeyString>) -> ValkeyResult {
    ctx.log_notice("k_%s_%s_%s_%s_%s_%s");
    Ok("OK".into())
}

extern "C" fn aux_save(io: *mut raw::RedisModuleIO, _when: c_int) {
    log_io_error(
        io,
        ValkeyLogLevel::Notice,
        "persistence logger: 100%% complete",
    );
}

extern "C" fn aux_load(_io: *mut raw::RedisModuleIO, _version: c_int, _when: c_int) -> c_int {
    raw::REDISMODULE_OK as c_int
}

// SAVE supplies the real I/O context that log_io_error requires.
static LOG_TYPE: ValkeyType = ValkeyType::new(
    "logtest01",
    0,
    raw::RedisModuleTypeMethods {
        version: raw::REDISMODULE_TYPE_METHOD_VERSION as u64,
        aux_save: Some(aux_save),
        aux_load: Some(aux_load),
        aux_save_triggers: raw::REDISMODULE_AUX_BEFORE_RDB as c_int,
        rdb_load: None,
        rdb_save: None,
        aof_rewrite: None,
        mem_usage: None,
        digest: None,
        free: None,
        free_effort: None,
        unlink: None,
        copy: None,
        defrag: None,
        mem_usage2: None,
        free_effort2: None,
        unlink2: None,
        copy2: None,
        aux_save2: None,
    },
);

valkey_module! {
    name: "logging",
    version: 1,
    allocator: (ValkeyAlloc, ValkeyAlloc),
    data_types: [LOG_TYPE],
    init: init,
    commands: [
        ["logging.nuls", log_nuls, "readonly", 0, 0, 0],
        ["logging.format_string", log_format_string, "readonly", 0, 0, 0],
    ],
}
