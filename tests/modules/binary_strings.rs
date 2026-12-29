use lazy_static::lazy_static;
use std::sync::Mutex;
use valkey_module::alloc::ValkeyAlloc;
use valkey_module::configuration::ConfigurationFlags;
use valkey_module::{
    raw, valkey_module, Context, NextArg, NotifyEvent, Status, ValkeyGILGuard, ValkeyResult,
    ValkeyString, ValkeyValue,
};

/// Returns its argument after a round trip through `Context::create_string`.
fn create(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    let bytes = args.into_iter().skip(1).next_arg()?;
    Ok(ctx.create_string(bytes.as_slice()).into())
}

fn hash_set(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    let mut args = args.into_iter().skip(1);
    let key = ctx.open_key_writable(&args.next_arg()?)?;
    key.hash_set(args.next_str()?, args.next_arg()?);
    Ok("OK".into())
}

fn hash_get(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    let mut args = args.into_iter().skip(1);
    let key = ctx.open_key(&args.next_arg()?);
    Ok(key
        .hash_get(args.next_str()?)?
        .map_or(ValkeyValue::Null, Into::into))
}

fn hash_del(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    let mut args = args.into_iter().skip(1);
    let key = ctx.open_key_writable(&args.next_arg()?)?;
    key.hash_del(args.next_str()?);
    Ok("OK".into())
}

fn call(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    ctx.call(args.into_iter().skip(1).next_str()?, &[] as &[&str])
}

fn replicate(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    let command = args.into_iter().skip(1).next_str()?;
    let status = raw::replicate(ctx.get_raw(), command, &[] as &[&str]);
    Ok((status as i64).into())
}

fn notify(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    let mut args = args.into_iter().skip(1);
    let event = args.next_str()?;
    let status = ctx.notify_keyspace_event(NotifyEvent::GENERIC, event, &args.next_arg()?);
    Ok((status as i64).into())
}

fn info_section(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    let info = ctx.server_info(args.into_iter().skip(1).next_str()?);
    Ok(info
        .field("redis_version")
        .map_or(ValkeyValue::Null, Into::into))
}

fn info_field(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    let field = args.into_iter().skip(1).next_str()?;
    Ok(ctx
        .server_info("server")
        .field(field)
        .map_or(ValkeyValue::Null, Into::into))
}

lazy_static! {
    static ref CONFIG: ValkeyGILGuard<ValkeyString> =
        ValkeyGILGuard::new(ValkeyString::create(None, ""));
}

struct Names {
    command: &'static str,
    config: &'static str,
    default: &'static str,
}

/// The names that `valkey_module!` registers below.
static NAMES: Mutex<Names> = Mutex::new(Names {
    command: "bs.named",
    config: "limit",
    default: "1",
});

/// Takes a name from the arguments of `MODULE LOAD`: `command NAME` or `config NAME DEFAULT`.
fn preload(_ctx: &Context, args: &[ValkeyString]) -> Status {
    let args: Vec<&'static str> = args
        .iter()
        .map(|arg| &*arg.to_string_lossy().leak())
        .collect();
    let mut names = NAMES.lock().unwrap();
    match args[..] {
        [] => {}
        ["command", name] => names.command = name,
        ["config", name, default] => (names.config, names.default) = (name, default),
        _ => return Status::Err,
    }
    Status::Ok
}

/// Redis 7.0 calls this on every command, also after a failed load that left it registered.
fn filter(_ctx: *mut raw::RedisModuleCommandFilterCtx) {}

valkey_module! {
    name: "binary_strings",
    version: 1,
    allocator: (ValkeyAlloc, ValkeyAlloc),
    data_types: [],
    preload: preload,
    commands: [
        ["bs.create", create, "readonly", 0, 0, 0],
        ["bs.hash_set", hash_set, "write", 1, 1, 1],
        ["bs.hash_get", hash_get, "readonly", 1, 1, 1],
        ["bs.hash_del", hash_del, "write", 1, 1, 1],
        ["bs.call", call, "readonly", 0, 0, 0],
        ["bs.replicate", replicate, "write", 0, 0, 0],
        ["bs.notify", notify, "readonly", 0, 0, 0],
        ["bs.info_section", info_section, "readonly", 0, 0, 0],
        ["bs.info_field", info_field, "readonly", 0, 0, 0],
        [NAMES.lock().unwrap().command, create, "readonly", 0, 0, 0],
    ],
    filters: [
        [filter, raw::REDISMODULE_CMDFILTER_NOSELF],
    ],
    configurations: [
        i64: [],
        string: [
            [NAMES.lock().unwrap().config, &*CONFIG, NAMES.lock().unwrap().default, ConfigurationFlags::DEFAULT, None],
        ],
        bool: [],
        enum: [],
        module_args_as_configuration: false,
    ]
}
