[![license](https://img.shields.io/github/license/valkey-io/valkeymodule-rs.svg)](https://github.com/valkey-io/valkeymodule-rs/blob/main/LICENSE)
[![crates.io](https://img.shields.io/crates/v/valkey-module.svg)](https://crates.io/crates/valkey-module)
[![docs](https://docs.rs/valkey-module/badge.svg)](https://docs.rs/valkey-module)

# valkeymodule-rs

This crate provides an idiomatic Rust API for the [Valkey Modules API](https://valkey.io/topics/modules-api-ref/).
It allows writing Valkey modules in Rust, without needing to use raw pointers or unsafe code. See [here](https://docs.rs/valkey-module/latest) for the most recent API documentation.

This repo was forked from [redismodule-rs](https://github.com/RedisLabsModules/redismodule-rs).  We appreciate the contributions of the original authors.  

The [long double example](examples/long_double.rs) shows how to parse, format,
reply with and persist a native `LongDouble` without rounding through `f64`.
Precision depends on the target C ABI. Use `raw::save_long_double` and
`raw::load_long_double` for C-compatible RDB data, not the in-memory bytes.

# Running the example module

1. [Install Rust](https://www.rust-lang.org/tools/install)
2. [Install Valkey](https://valkey.io/download/), most likely using your favorite package manager (Homebrew on Mac, APT or YUM on Linux)
3. Run `cargo build --example hello`
4. Start a valkey server with the `hello` module
   * Linux: `valkey-server --loadmodule ./target/debug/examples/libhello.so`
   * Mac: `valkey-server --loadmodule ./target/debug/examples/libhello.dylib`
5. Open a valkey-cli, and run `HELLO.MUL 31 11`.

# Writing your own module

See the [examples](examples) directory for some sample modules.

This crate tries to provide high-level wrappers around the standard Valkey Modules API, while preserving the API's basic concepts.
Therefore, following the [Valkey Modules API](https://valkey.io/topics/modules-api-ref/) documentation will be mostly relevant here as well.

## Writable keys and forkless operations

Writable opens now return `Result`: `Context::open_key_writable`, `Context::open_key_writable_with_flags`, `ValkeyKeyWritable::open`, and `ValkeyKeyWritable::open_with_redis_string`. Existing callers must handle the error, usually by adding `?`:

```rust
use valkey_module::{Context, ValkeyResult, ValkeyString};

fn write_value(ctx: &Context, name: &ValkeyString) -> ValkeyResult {
    let key = ctx.open_key_writable(name)?;
    key.write("value")
}
```

A rejected open returns an error before a writable wrapper is constructed. A missing key still opens successfully with an empty, non-null handle and can be created normally. Opens do not retry or block; callers can return the error or arrange a later retry.

With `min-valkey-compatibility-version-9-2`, modules can opt in to forkless operations using `ModuleOptions::HANDLE_FORKLESS`. Opening a key for writing may then fail while background saving uses it. The server normally defers write commands for their declared keys; timers and access to undeclared keys must handle this failure. RDB save callbacks must be safe on background threads. Auxiliary save callbacks must run only in `AUX_BEFORE_RDB` and export limited data because they block the main thread. The SDK does not enforce these callback obligations, and direct `raw` calls retain the C API's requirements.

## Feature Flags

### System Allocator

This feature flag is ideal for unit testing where the engine server is not running, and we do not have access to the Valkey engine allocator, so we can use the system allocator instead.
To optionally enter the `System.alloc` code paths in `alloc.rs` specify this in `Cargo.toml` of your module:
```toml
[features]
enable-system-alloc = ["valkey-module/enable-system-alloc"]
```
For unit tests with `System.alloc` use this:
```sh
cargo test --features enable-system-alloc
```
For integration tests with `ValkeyAlloc` use this:
```sh
cargo test
```

### Unit testing without a Valkey server

The `test-shims` feature provides `Context::test()`, `ThreadSafeContext::test()`, `CommandFilterCtx::test()`, `InfoContext::test()`, and `ValkeyString::test()` for unit tests that run without starting a Valkey process. Add `valkey-module` with this feature to your development dependencies, using the same version or source as your normal dependency:

```toml
[dev-dependencies]
valkey-module = { version = "...", features = ["test-shims"] }
```

The feature automatically enables the system allocator required by tests. When configured as a development dependency, the test-only APIs are available to unit tests without enabling them in production builds.

Use `Context::test()` when a command handler needs a context. Its `expect_*` methods configure values returned by supported context APIs. Use `ValkeyString::test()` to construct binary-safe command arguments; it accepts any value implementing `Into<Vec<u8>>`, including strings and arbitrary bytes:

```rust
#[cfg(test)]
mod tests {
    use valkey_module::{Context, ValkeyString};

    #[test]
    fn uses_test_context_and_strings_without_valkey() {
        let mut context = Context::test();
        context
            .expect_get_client_id(42)
            .expect_get_server_version(8, 1, 2);

        let text = ValkeyString::test("hello");
        let binary = ValkeyString::test(vec![0x00, 0xff]);
        let version = context
            .get_server_version()
            .expect("configured server version should be returned");

        assert_eq!(context.get_client_id(), 42);
        assert_eq!((version.major, version.minor, version.patch), (8, 1, 2));
        assert_eq!(text.as_slice(), b"hello");
        assert_eq!(binary.as_slice(), &[0x00, 0xff]);
    }
}
```

Use `test_shims::create_test_args()` to convert text or binary values implementing `AsRef<[u8]>` into a `Vec<ValkeyString>`:

```rust
use valkey_module::test_shims::create_test_args;

let args = create_test_args(&["example.command", "first", "second"]);
let binary_args = create_test_args(&[b"example.command".as_slice(), b"\0\xff".as_slice()]);
```

Use `InfoContext::test()` to invoke an INFO handler directly and inspect the typed sections it emits. `sections()` returns an owned snapshot that preserves section, field, and dictionary insertion order:

```rust
use valkey_module::test_shims::{TestInfoEntry, TestInfoValue};
use valkey_module::{InfoContext, InfoContextBuilderFieldBottomLevelValue};

let info = InfoContext::test();
info.builder()
    .add_section("metrics")
    .field("status", "ready")
    .expect("status field should be unique")
    .field("ratio", InfoContextBuilderFieldBottomLevelValue::F64(0.5))
    .expect("ratio field should be unique")
    .build_section()
    .expect("section should be unique")
    .build_info()
    .expect("INFO data should build");

assert!(matches!(
    &info.sections()[0].entries[0],
    TestInfoEntry::Field(field)
        if matches!(&field.value, TestInfoValue::String(value) if value == "ready")
));
```

Call `expect_unrequested_section(name)` before invoking a handler to model Valkey declining an unrequested INFO section. The `info_handler_builder`, `info_handler_macro`, `info_handler_multiple_sections`, `info_handler_struct`, and `test_helper` examples demonstrate serverless INFO-handler unit tests.

The test context supports configuring the server version, client IDs, names, usernames, certificates, client information and IP addresses, the current user, ACL-user authentication, and client deauthentication. Configure `Context::get_server_version()` with `expect_get_server_version(major, minor, patch)`.

For client-specific expectations, use `expect_get_client_name_by_id`, `expect_get_client_username_by_id`, `expect_get_client_ip_by_id`, or `expect_set_client_name_by_id`. Configure detailed client information with `expect_get_client_info_by_id(RedisModuleClientInfo { id, ..Default::default() })`; the ID is read from the supplied structure. `expect_get_client_cert` configures the certificate returned for the current client. Each `Context::test()` resets these expectations, so tests do not inherit client state from earlier tests on the same thread.

Use `expect_call` to configure an exact `Context::call()` command and argument list. It supports simple strings, integers, booleans, doubles, big numbers, nulls, maps, and nested arrays. An unconfigured call returns an error describing the unexpected command instead of invoking Valkey:

```rust
use valkey_module::ValkeyValue;

context.expect_call(
    "CONFIG",
    &["GET", "hz"],
    ValkeyValue::Array(vec![
        ValkeyValue::SimpleString("hz".into()),
        ValkeyValue::SimpleString("10".into()),
    ]),
);
```

For [`Context::config_get()`], use `expect_config_get("hz", "10")` instead of configuring the underlying `CONFIG GET` reply directly.

Use `ThreadSafeContext::test()` to configure a thread-safe context and exercise code through its locked `ContextGuard`:

```rust
use valkey_module::{ThreadSafeContext, ValkeyValue};

let mut context = ThreadSafeContext::test();
context.expect_call(
    "INCR",
    &["counter"],
    ValkeyValue::Integer(1),
);

let reply = context.with_lock(|guard| guard.call("INCR", &["counter"]));
assert!(matches!(reply, Ok(ValkeyValue::Integer(1))));
```

The fixture synchronizes its test state so it can be moved between threads. Each lock receives an independent guard context with a fresh copy of the configured expectations, so expectations can be reused across repeated or concurrent locks. Concurrent test guards may coexist because the shim does not model Valkey's process-wide GIL or command scheduling; this behavior tests fixture isolation, not production locking guarantees. The shim supports only `ThreadSafeContext<DetachedFromClient>` and does not simulate a `ThreadSafeContext` associated with a `BlockedClient`.

Calls to `set_module_options` record the latest flags, which you can inspect with `context.module_options()`. Options are initially empty; each call replaces the recorded flags, and passing `ModuleOptions::empty()` clears them. Testing the options' effects requires a running server.

`Context::create_string()` also works with a test context:

```rust
let context = Context::test();
let value = context.create_string("hello");

assert_eq!(value.as_slice(), b"hello");
```

Use `CommandFilterCtx::test()` to create a `TestCommandFilterCtx` for testing command-filter logic. The test wrapper dereferences to `CommandFilterCtx`, so it can be passed directly to a helper that contains the filter behavior:

```rust
use valkey_module::CommandFilterCtx;

fn rewrite_set(context: &CommandFilterCtx) {
    if context.args_count() == 3
        && context.cmd_get_try_as_str() == Ok("SET")
    {
        context.arg_replace(1, "new-key");
    }
}

let mut context = CommandFilterCtx::test();
context
    .expect_args(&["SET", "key", "value"])
    .expect_get_client_id(42);

rewrite_set(&context);

assert_eq!(
    context.args(),
    vec![b"SET".as_slice(), b"new-key", b"value"]
);
assert_eq!(context.get_client_id(), 42);
```

To test a raw command-filter callback directly, pass `context.as_raw_ctx_ptr()` to it. The returned opaque pointer remains valid while the `TestCommandFilterCtx` is alive:

```rust
use valkey_module::{CommandFilterCtx, RedisModuleCommandFilterCtx};

fn rewrite_set_filter(ctx: *mut RedisModuleCommandFilterCtx) {
    let context = CommandFilterCtx::new(ctx);
    context.arg_replace(1, "new-key");
}

let mut context = CommandFilterCtx::test();
context.expect_args(&["SET", "key", "value"]);

rewrite_set_filter(context.as_raw_ctx_ptr());

assert_eq!(
    context.args(),
    vec![b"SET".as_slice(), b"new-key", b"value"]
);
```

`expect_args()` configures the complete binary-safe argument list and its reported count, while `args()` returns the current list in position order for assertions. Use `expect_args_count()` and `expect_arg_get()` when a test needs to configure those values independently. The test context also supports command lookup, client ID lookup, and argument replacement, insertion, and deletion. Insertions and deletions update the argument count and shift subsequent arguments.

Run these tests normally:

```sh
cargo test
```

The first call to `Context::test()`, `ThreadSafeContext::test()`, `CommandFilterCtx::test()`, `InfoContext::test()`, or `ValkeyString::test()` installs process-wide test callbacks. Create ordinary test contexts and invoke their callbacks on the same thread: live contexts are tracked in thread-local registries, so callbacks on another thread reject the context pointer as foreign. `ThreadSafeContext::test()` is the exception: its synchronized fixture can move to another thread before it is locked. Do not invoke the test shims inside a running Valkey process; setup rejects installation after the real Valkey API has been initialized. Only explicitly shimmed APIs work without Valkey. Other APIs, including `RedisModule_GetServerInfo` and `ValkeyString::append()`, still require a running server.

### Redis Compatibility

This feature flag is useful in case you have a Module that needs to be loaded on both Valkey and Redis Servers. In this case, you can use the `use-redismodule-api` flag so that the Module is loaded using the RedisModule API Initialization for compatibility.

To use this feature by conditionally, specify the following in your `Cargo.toml`:
```toml
[features]
use-redismodule-api = ["valkey-module/use-redismodule-api"]
default = []
```

```sh
cargo build --release --features use-redismodule-api
```

# Running integration tests

Run these commands from the repository root. First, build the local Redis and Valkey servers:

```sh
./setup-integration-servers.sh
```

The setup script clones the repositories and branches listed in [integration-servers.conf](integration-servers.conf) into separate directories under `tmp/integration-servers`. Each engine is compiled with `make noopt BUILD_TLS=yes MALLOC=jemalloc`. You need Git, a C build toolchain, Make, and OpenSSL development files; `test.sh` also requires Zsh.

Rerunning setup pulls each branch with `git pull --ff-only` and rebuilds when the commit changes, the build marker is missing, or the executable is missing. Existing builds are reused otherwise. Setup only prepares the engines; regular test runs do not download or compile them.

Run the full test suite with:

```sh
./test.sh
```

The script runs the test-shim unit tests, then builds the example modules and runs integration tests for each row in [integration-servers.conf](integration-servers.conf) in order, and finally runs documentation tests. Each integration build uses `--release --no-default-features` with that row's features.

For the matrix format, engine-selection rules, and instructions for adding versions, see the comments in [integration-servers.conf](integration-servers.conf).

Direct Cargo runs with default features select Valkey 7.2. Redis servers are eligible only when `use-redismodule-api` is enabled; an incompatible `INTEGRATION_TEST_SERVER` override returns an error before starting the server. Build both the example modules and integration tests with matching features, including `use-redismodule-api` when targeting Redis. Valkey supports either API mode.

Integration tests use the blocking Valkey GLIDE Rust client, which requires Rust 1.94.1 or newer. Tests run sequentially with `--test-threads=1`; server instances use separate temporary data directories and available local ports, and are shut down after use. Feature-gated tests run only in applicable rows, so test counts differ between engines.

To run one integration test on Valkey 7.2, build its example modules with matching features first:

```sh
cargo build --examples --release --no-default-features --features min-redis-compatibility-version-7-2
cargo test --test integration --release --no-default-features --features min-redis-compatibility-version-7-2 test_defrag -- --exact --test-threads=1
```

Omit `test_defrag -- --exact` and use `-- --test-threads=1` to run the entire integration suite for that engine.

The aliases in [.cargo/config.toml](.cargo/config.toml) use `--no-default-features` and enable `min-valkey-compatibility-version-9-2`:

- `cargo build-examples` builds examples with Valkey 9.2 as the minimum compatibility target.
- `cargo test-integration` selects the configured Valkey 9.2 server unless `INTEGRATION_TEST_SERVER` overrides it. Build the examples with matching features first.
- `cargo test-docs` checks documentation examples with the same compatibility features.
- `cargo test-shims` also enables `test-shims`, covering every currently defined module-option flag without a running server.

For older servers, build and test with their matching compatibility features explicitly, as in the Valkey 7.2 commands above. Use `./test.sh` for the full version matrix; it selects features separately for each engine.
