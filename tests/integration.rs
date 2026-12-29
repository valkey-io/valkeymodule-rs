use std::collections::HashMap;
use std::thread;
use std::time::{Duration, Instant};

use crate::utils::get_module_path;
use anyhow::Context;
use anyhow::Result;
use glide::sync::SyncGlideClient;
use glide::Commands;
use glide::ValkeyValue as Value;
use glide::{GlideError, ValkeyResult};
#[cfg(feature = "min-redis-compatibility-version-7-2")]
use utils::{
    check_auth, setup_acl_users, wait_for_blocked_clients, wait_for_no_blocked_clients,
    AuthExpectedResult,
};
use utils::{
    get_valkey_client, start_server_with_module, wait_for_client_connection_count,
    wait_for_event_count, wait_for_event_count_greater_than, wait_for_file_contents,
    wait_for_master_link_state, wait_for_repl_async_load_events, wait_for_replica_change_events,
};

const FAILED_TO_CONNECT_TO_SERVER: &str = "failed to connect to server";
const EVENT_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(50);

mod utils;

/// Bytes that reach the server by length arrive unchanged, NUL included.
#[test]
fn test_nul_in_keys_fields_and_values() -> Result<()> {
    let server = start_server_with_module("binary_strings")?;
    let nul: &[u8] = b"a\0b";

    let created: Vec<u8> = glide::cmd("bs.create").arg(nul).query(server.client())?;
    assert_eq!(created, nul);

    let _: String = glide::cmd("bs.hash_set")
        .arg("h")
        .arg(nul)
        .arg("v")
        .query(server.client())?;
    let fields: Vec<Vec<u8>> = glide::cmd("HKEYS").arg("h").query(server.client())?;
    assert_eq!(fields, [nul]);
    let value: String = glide::cmd("bs.hash_get")
        .arg("h")
        .arg(nul)
        .query(server.client())?;
    assert_eq!(value, "v");

    // Only the exact field is deleted.
    let _: i64 = glide::cmd("HSET")
        .arg("h")
        .arg("a")
        .arg("kept")
        .query(server.client())?;
    let _: String = glide::cmd("bs.hash_del")
        .arg("h")
        .arg(nul)
        .query(server.client())?;
    let fields: Vec<String> = glide::cmd("HKEYS").arg("h").query(server.client())?;
    assert_eq!(fields, ["a"]);
    Ok(())
}

/// A name the server takes as a C string cannot hold a NUL: it is unknown, never cut short to the
/// valid name before the NUL.
#[test]
fn test_nul_in_names_is_unknown() -> Result<()> {
    let server = start_server_with_module("binary_strings")?;

    let error = glide::cmd("bs.call")
        .arg(b"PING\0x")
        .query::<String>(server.client())
        .unwrap_err();
    assert!(error.to_string().contains("unknown command"), "{error}");

    const OK: i64 = 0;
    const ERR: i64 = 1;
    for (command, name, expected) in [
        ("bs.replicate", b"PING".as_slice(), OK),
        ("bs.replicate", b"PING\0x".as_slice(), ERR),
        ("bs.notify", b"event".as_slice(), OK),
        ("bs.notify", b"event\0x".as_slice(), ERR),
    ] {
        let status: i64 = glide::cmd(command)
            .arg(name)
            .arg("key")
            .query(server.client())?;
        assert_eq!(status, expected, "{command} {name:?}");
    }
    for (command, name) in [
        ("bs.info_section", b"server\0x".as_slice()),
        ("bs.info_field", b"redis_version\0x".as_slice()),
    ] {
        let value: Option<String> = glide::cmd(command).arg(name).query(server.client())?;
        assert_eq!(value, None, "{command}");
    }
    Ok(())
}

/// The server never gets a registered name or default that ends at its first NUL. A command fails
/// the load; a configuration is left out.
#[test]
fn test_nul_in_registered_names() -> Result<()> {
    let server = utils::start_server_with_module_and_args("hello", &["--logfile", "server.log"])?;
    let module = get_module_path("binary_strings")?;
    for (args, loads, limit) in [
        (["command", "bs.new\0x"].as_slice(), false, None),
        (["command", "bs.new"].as_slice(), true, Some("1")),
        (["config", "limit\0x", "1"].as_slice(), true, None),
        (["config", "limit", "1\0x"].as_slice(), true, None),
        (["config", "limit", "1"].as_slice(), true, Some("1")),
    ] {
        let mut load = glide::cmd("MODULE");
        load.arg("LOAD").arg(&module);
        for arg in args {
            load.arg(*arg);
        }
        let result = load.query::<String>(server.client());
        assert_eq!(result.is_ok(), loads, "{args:?}: {result:?}");
        let registered: HashMap<String, String> = glide::cmd("CONFIG")
            .arg("GET")
            .arg("binary_strings.*")
            .query(server.client())?;
        let expected = limit.map(|value| ("binary_strings.limit".to_owned(), value.to_owned()));
        assert_eq!(registered, expected.into_iter().collect(), "{args:?}");
        if loads {
            if let ["command", name] = args {
                let echo: String = glide::cmd(name).arg("x").query(server.client())?;
                assert_eq!(echo, "x");
            }
            let _: String = glide::cmd("MODULE")
                .arg("UNLOAD")
                .arg("binary_strings")
                .query(server.client())?;
        }
    }
    let log = std::fs::read_to_string(server.data_dir().join("server.log"))?;
    for error in [
        r#"The configuration "limit\0x" is not registered"#,
        r#"The configuration "limit" is not registered"#,
    ] {
        assert!(log.contains(error), "{error} is not in the log:\n{log}");
    }
    Ok(())
}

/// A reply that has no `ValkeyValue` is an error, and a string that is not UTF-8 keeps its bytes.
#[test]
fn test_replies_of_any_bytes_and_types() -> Result<()> {
    let server = start_server_with_module("binary_strings")?;
    let key: &[u8] = b"\xff\xfe";
    let _: String = glide::cmd("SET").arg(key).arg("v").query(server.client())?;
    let reply: Vec<u8> = glide::cmd("bs.call")
        .arg("RANDOMKEY")
        .query(server.client())?;
    assert_eq!(reply, key);

    for (script, expected) in [
        ("return {map={[{double=1.5}]=1}}", "map key"),
        ("return {set={[{double=1.5}]=true}}", "set element"),
        ("return {big_number='\\255'}", "big number"),
        (
            "return {verbatim_string={string='x', format='\\255\\255\\255'}}",
            "verbatim format",
        ),
    ] {
        let error = glide::cmd("bs.eval")
            .arg(script)
            .query::<Value>(server.client())
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{script}: {error}");
    }
    Ok(())
}

#[test]
fn test_event_and_command_names_of_any_bytes() -> Result<()> {
    let server = start_server_with_module("binary_strings")?;
    let event: String = glide::cmd("bs.notify_bytes")
        .arg(b"a\xff")
        .arg("key")
        .query(server.client())?;
    assert_eq!(event, "a\u{fffd}");

    let error = glide::cmd("bs.detached_command_name")
        .query::<String>(server.client())
        .unwrap_err();
    assert!(error.to_string().contains("command is running"), "{error}");

    let error = glide::cmd("EVAL")
        .arg("return redis.call('bs.\\255')")
        .arg(0)
        .query::<String>(server.client())
        .unwrap_err();
    assert!(error.to_string().contains("invalid utf-8"), "{error}");
    Ok(())
}

#[test]
fn test_literal_log_messages() -> Result<()> {
    let server = utils::start_server_with_module_and_args("logging", &["--logfile", "server.log"])?;
    let _: String = glide::cmd("SAVE").query(server.client())?;

    let log = std::fs::read_to_string(server.data_dir().join("server.log"))?;
    for expected in [
        "ordinary logger: 100%% complete",
        "persistence logger: 100%% complete",
    ] {
        assert!(
            log.contains(expected),
            "missing {expected:?} in server log:\n{log}"
        );
    }
    Ok(())
}

#[test]
fn test_literal_log_nuls() -> Result<()> {
    let server = utils::start_server_with_module_and_args("logging", &["--logfile", "server.log"])?;
    let _: String = glide::cmd("logging.nuls").query(server.client())?;

    let log = std::fs::read_to_string(server.data_dir().join("server.log"))?;
    assert!(
        log.lines()
            .any(|line| line.ends_with(r"<logging> \0left\0right\0")),
        "unexpected server log:\n{log}"
    );
    Ok(())
}

#[test]
fn test_literal_printf_directives() -> Result<()> {
    let server = utils::start_server_with_module_and_args("logging", &["--logfile", "server.log"])?;
    let _: String = glide::cmd("logging.format_string").query(server.client())?;

    let log = std::fs::read_to_string(server.data_dir().join("server.log"))?;
    assert!(
        log.lines()
            .any(|line| line.ends_with("<logging> k_%s_%s_%s_%s_%s_%s")),
        "unexpected server log:\n{log}"
    );
    Ok(())
}

#[test]
fn test_hello() -> Result<()> {
    let server = start_server_with_module("hello")?;

    let res: Vec<i32> = glide::cmd("hello.mul")
        .arg(&[3, 4])
        .query(server.client())
        .with_context(|| "failed to run hello.mul")?;
    assert_eq!(res, vec![3, 4, 12]);

    let res: Result<Vec<i32>, GlideError> = glide::cmd("hello.mul")
        .arg(&["3", "xx"])
        .query(server.client());
    let error = res.expect_err("hello.mul should reject non-integer arguments");
    assert_eq!(error.message(), "Couldn't: parse as integer");

    Ok(())
}

#[test]
fn test_block() -> Result<()> {
    let server = start_server_with_module("block")?;

    let response: i64 = glide::cmd("block")
        .query(server.client())
        .with_context(|| "failed to run block")?;

    assert_eq!(response, 42);
    Ok(())
}

#[test]
fn test_block_measure_time() -> Result<()> {
    let server = start_server_with_module("block")?;

    let response: i64 = glide::cmd("block.measured")
        .query(server.client())
        .with_context(|| "failed to run block.measured")?;
    assert_eq!(response, 42);

    // The thread's 200 ms sleep counts toward the command's time.
    let stats: String = glide::cmd("info")
        .arg("commandstats")
        .query(server.client())
        .with_context(|| "failed to run info commandstats")?;
    let line = stats
        .lines()
        .find(|l| l.starts_with("cmdstat_block.measured:"))
        .with_context(|| "no commandstats for block.measured")?;
    let usec: u64 = line
        .split(',')
        .find_map(|f| f.strip_prefix("usec="))
        .with_context(|| "no usec field")?
        .parse()?;
    assert!(usec >= 200_000, "{line}");
    Ok(())
}

#[test]
fn test_info() -> Result<()> {
    let server = start_server_with_module("info")?;

    let redis_version: String = glide::cmd("infoex")
        .arg(&["server", "redis_version"])
        .query(server.client())
        .with_context(|| "failed to query the redis_version info field")?;
    assert!(!redis_version.is_empty());

    let missing_field: Option<String> = glide::cmd("infoex")
        .arg(&["server", "not_a_real_field"])
        .query(server.client())
        .with_context(|| "failed to query a missing info field")?;
    assert_eq!(missing_field, None);

    let wrong_arity: ValkeyResult<String> = glide::cmd("infoex").query(server.client());
    let error = wrong_arity.expect_err("infoex should require a section and field");
    assert!(error.to_string().contains("wrong number of arguments"));

    Ok(())
}

#[test]
fn test_lists() -> Result<()> {
    let server = start_server_with_module("lists")?;

    let _: i64 = glide::cmd("RPUSH")
        .arg(&["source", "first", "second"])
        .query(server.client())?;
    let moved: String = glide::cmd("LPOPRPUSH")
        .arg(&["source", "destination"])
        .query(server.client())?;
    assert_eq!(moved, "first");
    let destination: Vec<String> = glide::cmd("LRANGE")
        .arg(&["destination", "0", "-1"])
        .query(server.client())?;
    assert_eq!(destination, vec!["first"]);

    let empty: Option<String> = glide::cmd("LPOPRPUSH")
        .arg(&["empty", "destination"])
        .query(server.client())?;
    assert_eq!(empty, None);

    let _: String = glide::cmd("SET")
        .arg(&["string-source", "value"])
        .query(server.client())?;
    let source_error: ValkeyResult<String> = glide::cmd("LPOPRPUSH")
        .arg(&["string-source", "destination"])
        .query(server.client());
    assert!(source_error
        .expect_err("LPOPRPUSH should reject a non-list source")
        .to_string()
        .contains("WRONGTYPE"));

    let _: String = glide::cmd("SET")
        .arg(&["string-destination", "value"])
        .query(server.client())?;
    let destination_error: ValkeyResult<String> = glide::cmd("LPOPRPUSH")
        .arg(&["source", "string-destination"])
        .query(server.client());
    assert!(destination_error
        .expect_err("LPOPRPUSH should reject a non-list destination")
        .to_string()
        .contains("WRONGTYPE"));

    Ok(())
}

#[test]
fn test_load_unload() -> Result<()> {
    let server = start_server_with_module("hello")?;
    let module_path = get_module_path("load_unload")?;

    let loaded: String = glide::cmd("MODULE")
        .arg(&["LOAD", &module_path, "first", "second"])
        .query(server.client())?;
    assert_eq!(loaded, "OK");

    let unloaded: String = glide::cmd("MODULE")
        .arg(&["UNLOAD", "load_unload"])
        .query(server.client())?;
    assert_eq!(unloaded, "OK");

    let reloaded: String = glide::cmd("MODULE")
        .arg(&["LOAD", &module_path, "replacement"])
        .query(server.client())?;
    assert_eq!(reloaded, "OK");

    Ok(())
}

#[test]
fn test_timer() -> Result<()> {
    let server = start_server_with_module("timer")?;

    let active_timer_id: String = glide::cmd("timer.create")
        .arg(&["60000", "active"])
        .query(server.client())
        .with_context(|| "failed to create a live timer")?;
    let info: String = glide::cmd("timer.info")
        .arg(&active_timer_id)
        .query(server.client())
        .with_context(|| "failed to inspect a live timer")?;
    assert!(info.contains("data: \"active\""));

    let stopped: String = glide::cmd("timer.stop")
        .arg(&active_timer_id)
        .query(server.client())
        .with_context(|| "failed to stop a live timer")?;
    assert_eq!(stopped, "Data: \"active\"");

    let expired_timer_id: String = glide::cmd("timer.create")
        .arg(&["1", "expired"])
        .query(server.client())
        .with_context(|| "failed to create an expiring timer")?;
    thread::sleep(Duration::from_millis(50));

    let expired: ValkeyResult<String> = glide::cmd("timer.info")
        .arg(&expired_timer_id)
        .query(server.client());
    let expired_error = expired.expect_err("timer.info should reject an expired timer");
    assert_eq!(
        expired_error.message(),
        "RedisModule_GetTimerInfo: failed, timer may not exist"
    );

    let invalid: ValkeyResult<String> = glide::cmd("timer.info")
        .arg(u64::MAX.to_string())
        .query(server.client());
    let invalid_error = invalid.expect_err("timer.info should reject an invalid timer ID");
    assert_eq!(
        invalid_error.message(),
        "RedisModule_GetTimerInfo: failed, timer may not exist"
    );

    Ok(())
}

#[test]
fn test_keys_pos() -> Result<()> {
    let server = start_server_with_module("keys_pos")?;

    let res: Vec<String> = glide::cmd("keys_pos")
        .arg(&["a", "1", "b", "2"])
        .query(server.client())
        .with_context(|| "failed to run keys_pos")?;
    assert_eq!(res, vec!["a", "b"]);

    let res: Result<Vec<String>, GlideError> = glide::cmd("keys_pos")
        .arg(&["a", "1", "b"])
        .query(server.client());
    let error = res.expect_err("keys_pos should reject an incomplete key-value pair");
    assert!(error.to_string().contains("wrong number of arguments"));

    Ok(())
}

#[test]
// Exercise plain and flagged SDK opens through writable_set, then use GET to verify creation and updates.
// A missing key must remain writable; it is not the same as a failed (null) open.
fn test_writable_key_opens_create_and_update_missing_keys() -> Result<()> {
    let server = start_server_with_module("test_helper")?;

    for mode in ["plain", "flags"] {
        let key = format!("writable-{mode}");
        for (value, expected_type) in [("created", "Empty"), ("updated", "String")] {
            let previous_type: String = glide::cmd("test_helper.writable_set")
                .arg(&[key.as_str(), value, mode])
                .query(server.client())?;
            assert_eq!(previous_type, expected_type, "{mode}");
            let stored: String = glide::cmd("GET").arg(&key).query(server.client())?;
            assert_eq!(stored, value, "{mode}");
        }
    }

    Ok(())
}

#[test]
fn test_path_hash_key_type() -> Result<()> {
    let server = start_server_with_module("test_helper")?;

    let _: i64 = glide::cmd("HSET")
        .arg(&["ordinary-hash", "field", "value"])
        .query(server.client())?;
    for (key, expected) in [("ordinary-hash", "Hash"), ("missing-key", "Empty")] {
        let actual: String = glide::cmd("test_helper.key_type")
            .arg(key)
            .query(server.client())?;
        assert_eq!(actual, expected, "SDK key type for {key}");
    }

    // INFO identifies the engine; a future Redis 9.2 must not pass this gate.
    // Reuse the module's numeric server-version helper for the version check.
    let info: String = glide::cmd("INFO").arg("SERVER").query(server.client())?;
    if !info.lines().any(|line| line.starts_with("valkey_version:")) {
        eprintln!("Skipping path-hash creation on a non-Valkey server");
        return Ok(());
    }
    let (major, minor, patch): (i64, i64, i64) = glide::cmd("test_helper.version")
        .query(server.client())
        .context("failed to get the module's numeric server version")?;
    if (major, minor) < (9, 2) {
        eprintln!("Skipping path-hash creation on Valkey {major}.{minor}.{patch} (requires 9.2)");
        return Ok(());
    }

    // PHSET key path FIELDS numfields field value was introduced in Valkey 9.2.
    // Any command failure on a supporting server must fail this test.
    let result: String = glide::cmd("PHSET")
        .arg(&["path-hash", "/users/alice", "FIELDS", "1", "name", "Alice"])
        .query(server.client())
        .context("failed to create a path hash on Valkey 9.2 or newer")?;
    assert_eq!(result, "OK");

    let actual: String = glide::cmd("test_helper.key_type")
        .arg("path-hash")
        .query(server.client())?;
    assert_eq!(actual, "PathHash");

    Ok(())
}

#[test]
fn test_helper_version() -> Result<()> {
    let server = start_server_with_module("test_helper")?;

    let res: Vec<i64> = glide::cmd("test_helper.version")
        .query(server.client())
        .with_context(|| "failed to run test_helper.version")?;
    assert!(res[0] > 0);

    // Test also an internal implementation that might not always be reached
    // TODO: this check is currently disabled because Valkey 8.0.0 returns
    //       redis_version:7.2.4 and the test expects it to be 8.0.0
    // let res2: Vec<i64> = glide::cmd("test_helper._version_rm_call")
    //     .query(&*client)
    //     .with_context(|| "failed to run test_helper._version_rm_call")?;
    // assert_eq!(res, res2);

    let res3: String = glide::cmd("test_helper.name")
        .query(server.client())
        .with_context(|| "failed to run test_helper.name")?;
    assert_eq!(res3, "test_helper.name");

    Ok(())
}

#[test]
fn test_command_name() -> Result<()> {
    use valkey_module::ValkeyValue;

    let server = start_server_with_module("test_helper")?;

    // Call the tested command
    let res: Result<String, GlideError> = glide::cmd("test_helper.name").query(server.client());

    // The expected result is according to valkey version
    let info: String = glide::cmd("info")
        .arg(&["server"])
        .query(server.client())
        .with_context(|| "failed to run test_helper.name")?;

    let ver = valkey_module::Context::version_from_info(ValkeyValue::SimpleString(info)).map_err(
        |error| anyhow::anyhow!("failed to parse Valkey version from INFO SERVER: {error}"),
    )?;
    if ver.major > 6
        || (ver.major == 6 && ver.minor > 2)
        || (ver.major == 6 && ver.minor == 2 && ver.patch >= 5)
    {
        assert_eq!(
            res.context("test_helper.name should be available on this Valkey version")?,
            "test_helper.name"
        );
    } else {
        let error = res.expect_err("test_helper.name should be unavailable on this Valkey version");
        assert!(error
            .to_string()
            .contains("RedisModule_GetCurrentCommandName is not available"));
    }

    Ok(())
}

#[test]
fn test_helper_info() -> Result<()> {
    const MODULES: [(&str, bool); 4] = [
        ("test_helper", false),
        ("info_handler_macro", false),
        ("info_handler_builder", true),
        ("info_handler_struct", true),
    ];

    MODULES
        .into_iter()
        .try_for_each(|(module, has_dictionary)| {
            let server = start_server_with_module(module)?;

            let res: String = glide::cmd("INFO")
                .arg(module)
                .query(server.client())
                .with_context(|| format!("failed to run INFO {module}"))?;

            assert!(res.contains(&format!("{module}_field:value")));
            if has_dictionary {
                assert!(res.contains("dictionary:key=value"));
            }

            Ok(())
        })
}

#[test]
fn test_info_handler_multiple_sections() -> Result<()> {
    const MODULES: [&str; 1] = ["info_handler_multiple_sections"];

    MODULES.into_iter().try_for_each(|module| {
        let server = start_server_with_module(module)?;

        let res: String = glide::cmd("INFO")
            .arg(format!("{module}_InfoSection2"))
            .query(server.client())
            .with_context(|| format!("failed to run INFO {module}"))?;

        assert!(res.contains(&format!("{module}_field_2:value2")));
        assert!(!res.contains(&format!("{module}_field_1:value1")));

        Ok(())
    })
}

#[test]
fn test_test_helper_err() -> Result<()> {
    let server = start_server_with_module("test_helper")?;

    // Make sure embedded nulls do not cause a crash and are returned as errors.
    for message in ["\x00\x00", "no crash\x00"] {
        let error = glide::cmd("test_helper.err")
            .arg(message)
            .query::<()>(server.client())
            .expect_err("test_helper.err should return an error");

        assert!(
            matches!(error, GlideError::Request(_)),
            "unexpected error: {error}"
        );
    }

    Ok(())
}

#[test]
fn test_string() -> Result<()> {
    let server = start_server_with_module("string")?;

    glide::cmd("string.set")
        .arg(&["key", "value"])
        .exec(server.client())
        .with_context(|| "failed to run string.set")?;

    let res: String = glide::cmd("string.get")
        .arg(&["key"])
        .query(server.client())?;

    assert_eq!(&res, "value");

    Ok(())
}

#[test]
fn test_scan() -> Result<()> {
    let server = start_server_with_module("scan_keys")?;

    glide::cmd("set")
        .arg(&["x", "1"])
        .exec(server.client())
        .with_context(|| "failed to run string.set")?;

    glide::cmd("set")
        .arg(&["y", "1"])
        .exec(server.client())
        .with_context(|| "failed to run string.set")?;

    let mut res: Vec<String> = glide::cmd("scan_keys").query(server.client())?;
    res.sort();

    assert_eq!(&res, &["x", "y"]);

    Ok(())
}

#[test]
fn test_stream_reader() -> Result<()> {
    let server = start_server_with_module("stream")?;

    let _: String = glide::cmd("XADD")
        .arg(&["s", "1-1", "foo", "bar"])
        .query(server.client())
        .with_context(|| "failed to add data to the stream")?;

    let _: String = glide::cmd("XADD")
        .arg(&["s", "1-2", "foo", "bar"])
        .query(server.client())
        .with_context(|| "failed to add data to the stream")?;

    let res: String = glide::cmd("STREAM_POP")
        .arg(&["s"])
        .query(server.client())
        .with_context(|| "failed to run keys_pos")?;
    assert_eq!(res, "1-1");

    let res: String = glide::cmd("STREAM_POP")
        .arg(&["s"])
        .query(server.client())
        .with_context(|| "failed to run keys_pos")?;
    assert_eq!(res, "1-2");

    let res: usize = glide::cmd("XLEN")
        .arg(&["s"])
        .query(server.client())
        .with_context(|| "failed to add data to the stream")?;

    assert_eq!(res, 0);

    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_call() -> Result<()> {
    let server = start_server_with_module("call")?;

    let res: String = glide::cmd("call.test")
        .query(server.client())
        .with_context(|| "failed to run string.set")?;

    assert_eq!(&res, "pass");

    Ok(())
}

#[test]
fn test_ctx_flags() -> Result<()> {
    let server = start_server_with_module("ctx_flags")?;

    let res: String = glide::cmd("my_role").query(server.client())?;

    assert_eq!(&res, "master");

    Ok(())
}

#[test]
#[cfg(feature = "min-valkey-compatibility-version-8-0")]
fn test_get_current_user() -> Result<()> {
    let server = start_server_with_module("acl")?;

    let res: String = glide::cmd("get_current_user").query(server.client())?;

    assert_eq!(&res, "default");

    Ok(())
}

#[test]
#[cfg(feature = "min-valkey-compatibility-version-8-0")]
fn test_verify_acl_on_user() -> Result<()> {
    let server = start_server_with_module("acl")?;

    let res: String = glide::cmd("verify_key_access_for_user")
        .arg(&["default", "x"])
        .query(server.client())?;

    assert_eq!(&res, "OK");

    let res: String = glide::cmd("ACL")
        .arg(&["SETUSER", "alice", "on", ">pass", "~cached:*", "+get"])
        .query(server.client())?;

    assert_eq!(&res, "OK");

    let res: String = glide::cmd("verify_key_access_for_user")
        .arg(&["alice", "cached:1"])
        .query(server.client())?;

    assert_eq!(&res, "OK");

    let res: ValkeyResult<String> = glide::cmd("verify_key_access_for_user")
        .arg(&["alice", "not_allow"])
        .query(server.client());

    let error = res.expect_err("alice should not access keys outside the cached namespace");
    assert_eq!(
        error.message(),
        "Err: User does not have permissions on key"
    );

    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_key_space_notifications() -> Result<()> {
    let server = start_server_with_module("events")?;

    let res: usize = glide::cmd("events.num_key_miss").query(server.client())?;
    assert_eq!(res, 0);

    let _ = glide::cmd("GET").arg(&["x"]).exec(server.client())?;

    let res: usize = glide::cmd("events.num_key_miss").query(server.client())?;
    assert_eq!(res, 1);

    let _: String = glide::cmd("SET").arg(&["x", "1"]).query(server.client())?;

    let res: String = glide::cmd("GET")
        .arg(&["num_sets"])
        .query(server.client())?;
    assert_eq!(res, "1");

    Ok(())
}

#[test]
fn test_context_mutex() -> Result<()> {
    let server = start_server_with_module("threads")?;

    let res: String = glide::cmd("set_static_data")
        .arg(&["foo"])
        .query(server.client())?;
    assert_eq!(&res, "OK");

    let res: String = glide::cmd("get_static_data").query(server.client())?;
    assert_eq!(&res, "foo");

    let res: String = glide::cmd("get_static_data_on_thread").query(server.client())?;
    assert_eq!(&res, "foo");

    let res: String = glide::cmd("info_field_on_thread")
        .arg(&["server", "redis_version"])
        .query(server.client())?;
    assert!(!res.is_empty());

    let res: Option<String> = glide::cmd("info_field_on_thread")
        .arg(&["server", "no_such_field"])
        .query(server.client())?;
    assert_eq!(res, None);

    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_server_event() -> Result<()> {
    let server = start_server_with_module("server_events")?;

    let before_sleep_count: i64 =
        glide::cmd("num_event_loop_before_sleep").query(server.client())?;
    let after_sleep_count: i64 = glide::cmd("num_event_loop_after_sleep").query(server.client())?;

    wait_for_event_count_greater_than(
        server.client(),
        "num_event_loop_before_sleep",
        before_sleep_count,
    )?;
    wait_for_event_count_greater_than(
        server.client(),
        "num_event_loop_after_sleep",
        after_sleep_count,
    )?;

    glide::cmd("flushall")
        .exec(server.client())
        .with_context(|| "failed to run flushall")?;

    let res: i64 = glide::cmd("num_flushed").query(server.client())?;

    assert_eq!(res, 1);

    glide::cmd("flushall")
        .exec(server.client())
        .with_context(|| "failed to run flushall")?;

    let res: i64 = glide::cmd("num_flushed").query(server.client())?;

    assert_eq!(res, 2);

    glide::cmd("config")
        .arg(&["set", "maxmemory", "1"])
        .exec(server.client())
        .with_context(|| "failed to run config set maxmemory")?;

    let res: i64 = glide::cmd("num_max_memory_changes").query(server.client())?;

    assert_eq!(res, 1);

    glide::cmd("config")
        .arg(&["set", "maxmemory", "0"])
        .exec(server.client())
        .with_context(|| "failed to run config set maxmemory")?;

    let res: i64 = glide::cmd("num_max_memory_changes").query(server.client())?;

    assert_eq!(res, 2);

    let res: i64 = glide::cmd("num_crons").query(server.client())?;

    assert!(res > 0);

    glide::cmd("set")
        .arg(&["key", "value"])
        .exec(server.client())
        .with_context(|| "failed to do set")?;

    //overwrite the key for KeyChangeSubevent::Overwritten to fire
    glide::cmd("set")
        .arg(&["key", "new_value"])
        .exec(server.client())
        .with_context(|| "failed to do set")?;

    //delete key for KeyChangeSubevent::Deleted to fire
    glide::cmd("del")
        .arg(&["key"])
        .exec(server.client())
        .with_context(|| "failed to do del")?;

    let res: i64 = glide::cmd("num_key_events").query(server.client())?;

    //one for overwrite and one for delete
    assert_eq!(res, 2);

    let persistence_log_path = server.data_dir().join("persistence_log.txt");
    if persistence_log_path.exists() {
        std::fs::remove_file(&persistence_log_path)
            .with_context(|| "failed to remove persistence log file")?;
    }

    // Trigger RDB save (BGSAVE command triggers persistence events)
    glide::cmd("bgsave")
        .exec(server.client())
        .with_context(|| "failed to run bgsave")?;

    wait_for_file_contents(&persistence_log_path, &["RdbStart", "Ended"])?;

    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_server_event_shutdown() -> Result<()> {
    let server = start_server_with_module("server_events")?;
    let shutdown_log_path = server.data_dir().join("shutdown_log.txt");

    if shutdown_log_path.exists() {
        std::fs::remove_file(&shutdown_log_path)
            .with_context(|| "failed to remove shutdown log file")?;
    }

    // Issue the SHUTDOWN command and ignore any errors
    let _ = glide::cmd("SHUTDOWN")
        .arg("NOSAVE")
        .query::<String>(server.client());

    let deadline = Instant::now() + EVENT_WAIT_TIMEOUT;
    let contents = loop {
        if let Ok(contents) = std::fs::read_to_string(&shutdown_log_path) {
            break contents;
        }
        if Instant::now() >= deadline {
            return Err(anyhow::Error::msg(
                "timed out waiting for shutdown log file",
            ));
        }
        thread::sleep(EVENT_POLL_INTERVAL);
    };

    assert!(contents.contains("Server shutdown callback event ..."));

    std::fs::remove_file(&shutdown_log_path)
        .with_context(|| "failed to remove shutdown log file")?;

    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_client_change_event() -> Result<()> {
    let server = start_server_with_module("server_events")?;
    let client2: SyncGlideClient =
        get_valkey_client(server.port).with_context(|| FAILED_TO_CONNECT_TO_SERVER)?;

    wait_for_client_connection_count(server.client(), 2)?;

    drop(client2);

    wait_for_client_connection_count(server.client(), 1)?;

    Ok(())
}

#[test]
fn test_configuration() -> Result<()> {
    let server = start_server_with_module("configuration")?;
    let port = server.port;

    let config_get = |config: &str| -> Result<String> {
        let client = get_valkey_client(port).with_context(|| FAILED_TO_CONNECT_TO_SERVER)?;
        let mut res: std::collections::HashMap<String, String> = glide::cmd("config")
            .arg(&["get", config])
            .query(&client)
            .with_context(|| "failed to run config get")?;
        res.remove(config)
            .with_context(|| format!("CONFIG GET did not return {config}"))
    };

    let config_set = |config: &str, val: &str| -> Result<()> {
        let client = get_valkey_client(port).with_context(|| FAILED_TO_CONNECT_TO_SERVER)?;
        let res: String = glide::cmd("config")
            .arg(&["set", config, val])
            .query(&client)
            .map_err(|e| anyhow::anyhow!("Failed to run config set: {}", e))?;
        assert_eq!(res, "OK");
        Ok(())
    };

    assert_eq!(config_get("configuration.i64")?, "10");
    config_set("configuration.i64", "100")?;
    assert_eq!(config_get("configuration.i64")?, "100");

    assert_eq!(config_get("configuration.atomic_i64")?, "10");
    config_set("configuration.atomic_i64", "100")?;
    assert_eq!(config_get("configuration.atomic_i64")?, "100");

    assert_eq!(config_get("configuration.valkey_string")?, "default");
    config_set("configuration.valkey_string", "new")?;
    assert_eq!(config_get("configuration.valkey_string")?, "new");

    assert_eq!(config_get("configuration.string")?, "default");
    config_set("configuration.string", "new")?;
    assert_eq!(config_get("configuration.string")?, "new");

    assert_eq!(config_get("configuration.mutex_string")?, "default");
    config_set("configuration.mutex_string", "new")?;
    assert_eq!(config_get("configuration.mutex_string")?, "new");

    assert_eq!(config_get("configuration.atomic_bool")?, "yes");
    config_set("configuration.atomic_bool", "no")?;
    assert_eq!(config_get("configuration.atomic_bool")?, "no");

    assert_eq!(config_get("configuration.bool")?, "yes");
    config_set("configuration.bool", "no")?;
    assert_eq!(config_get("configuration.bool")?, "no");

    assert_eq!(config_get("configuration.enum")?, "Val1");
    config_set("configuration.enum", "Val2")?;
    assert_eq!(config_get("configuration.enum")?, "Val2");

    assert_eq!(config_get("configuration.enum_mutex")?, "Val1");
    config_set("configuration.enum_mutex", "Val2")?;
    assert_eq!(config_get("configuration.enum_mutex")?, "Val2");

    // Validate that configs can be rejected
    let value = config_set("configuration.reject_valkey_string", "rejectvalue");
    assert!(value
        .unwrap_err()
        .to_string()
        .contains("Rejected from custom string validation"));
    let value = config_set("configuration.reject_i64", "123");
    assert!(value
        .unwrap_err()
        .to_string()
        .contains("Rejected from custom i64 validation"));
    let value = config_set("configuration.reject_bool", "no");
    assert!(value
        .unwrap_err()
        .to_string()
        .contains("Rejected from custom bool validation"));
    let value = config_set("configuration.reject_enum", "Val2");
    assert!(value
        .unwrap_err()
        .to_string()
        .contains("Rejected from custom enum validation"));

    let res: i64 = glide::cmd("configuration.num_changes")
        .query(server.client())
        .with_context(|| "failed to run configuration.num_changes")?;
    assert_eq!(res, 26); // the first configuration initialisation is counted as well, so we will get 22 changes.

    // Validate that configs with logic to reject values can also succeed
    assert_eq!(config_get("configuration.reject_valkey_string")?, "default");
    config_set("configuration.reject_valkey_string", "validvalue")?;
    assert_eq!(
        config_get("configuration.reject_valkey_string")?,
        "validvalue"
    );
    assert_eq!(config_get("configuration.reject_i64")?, "10");
    config_set("configuration.reject_i64", "11")?;
    assert_eq!(config_get("configuration.reject_i64")?, "11");
    assert_eq!(config_get("configuration.reject_bool")?, "yes");
    config_set("configuration.reject_bool", "yes")?;
    assert_eq!(config_get("configuration.reject_bool")?, "yes");
    assert_eq!(config_get("configuration.reject_enum")?, "Val1");
    config_set("configuration.reject_enum", "Val1")?;
    assert_eq!(config_get("configuration.reject_enum")?, "Val1");
    let res: i64 = glide::cmd("configuration.num_changes")
        .query(server.client())
        .with_context(|| "failed to run configuration.num_changes")?;
    assert_eq!(res, 28);

    Ok(())
}

#[test]
fn test_response() -> Result<()> {
    let server = start_server_with_module("response")?;

    glide::cmd("hset")
        .arg(&["k", "a", "b", "c", "d", "e", "b", "f", "g"])
        .exec(server.client())
        .with_context(|| "failed to run hset")?;

    let mut res: Vec<String> = glide::cmd("map.mget")
        .arg(&["k", "a", "c", "e"])
        .query(server.client())
        .with_context(|| "failed to run map.mget")?;

    res.sort();
    assert_eq!(&res, &["a", "b", "b", "c", "d", "e"]);

    let mut res: Vec<String> = glide::cmd("map.unique")
        .arg(&["k", "a", "c", "e"])
        .query(server.client())
        .with_context(|| "failed to run map.unique")?;

    res.sort();
    assert_eq!(&res, &["b", "d"]);

    Ok(())
}

#[test]
fn test_command_proc_macro() -> Result<()> {
    let server = start_server_with_module("proc_macro_commands")?;

    let res: Vec<String> = glide::cmd("COMMAND")
        .arg(&["GETKEYS", "classic_keys", "x", "foo", "y", "bar"])
        .query(server.client())
        .with_context(|| "failed to run command getkeys")?;

    assert_eq!(&res, &["x", "y"]);

    let res: Vec<String> = glide::cmd("COMMAND")
        .arg(&["GETKEYS", "keyword_keys", "foo", "x", "1", "y", "2"])
        .query(server.client())
        .with_context(|| "failed to run command getkeys")?;

    assert_eq!(&res, &["x", "y"]);

    let res: Vec<String> = glide::cmd("COMMAND")
        .arg(&["GETKEYS", "num_keys", "3", "x", "y", "z", "foo", "bar"])
        .query(server.client())
        .with_context(|| "failed to run command getkeys")?;

    assert_eq!(&res, &["x", "y", "z"]);

    let res: Vec<String> = glide::cmd("COMMAND")
        .arg(&["GETKEYS", "num_keys", "0", "foo", "bar"])
        .query(server.client())
        .with_context(|| "failed to run command getkeys")?;

    assert!(res.is_empty());

    Ok(())
}

#[test]
fn test_valkey_value_derive() -> Result<()> {
    let server = start_server_with_module("proc_macro_commands")?;

    let res: Value = glide::cmd("valkey_value_derive")
        .query(server.client())
        .with_context(|| "failed to run valkey_value_derive")?;

    let Value::Array(values) = res else {
        anyhow::bail!("valkey_value_derive should return an array, got {res:?}");
    };
    assert_eq!(values.len(), 22);

    let res: String = glide::cmd("valkey_value_derive")
        .arg(&["test"])
        .query(server.client())
        .with_context(|| "failed to run valkey_value_derive")?;

    assert_eq!(res, "OK");

    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_call_blocking() -> Result<()> {
    let server = start_server_with_module("call")?;

    let res: Option<String> = glide::cmd("call.blocking")
        .query(server.client())
        .with_context(|| "failed to run call.blocking")?;

    assert_eq!(res, None);

    let res: Option<String> = glide::cmd("call.blocking_from_detached_ctx")
        .query(server.client())
        .with_context(|| "failed to run call.blocking_from_detached_ctx")?;

    assert_eq!(res, None);

    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_open_key_with_flags() -> Result<()> {
    let server = start_server_with_module("open_key_with_flags")?;

    // Avoid active expriation
    glide::cmd("DEBUG")
        .arg(&["SET-ACTIVE-EXPIRE", "0"])
        .exec(server.client())
        .with_context(|| "failed to run DEBUG SET-ACTIVE-EXPIRE")?;

    for cmd in ["open_key_with_flags.write", "open_key_with_flags.read"].into_iter() {
        glide::cmd("set")
            .arg(&["x", "1"])
            .exec(server.client())
            .with_context(|| "failed to run set")?;

        // Set experition time to 1 second.
        glide::cmd("pexpire")
            .arg(&["x", "1"])
            .exec(server.client())
            .with_context(|| "failed to run pexpire")?;

        // Sleep for 2 seconds, ensure expiration time has passed.
        thread::sleep(Duration::from_millis(500));

        // Open key as read only or ReadWrite with NOEFFECTS flag.
        let res = glide::cmd(cmd).arg(&["x"]).query(server.client());
        assert_eq!(res, Ok(()));

        // Get the number of expired keys.
        let stats: String = glide::cmd("info").arg(&["stats"]).query(server.client())?;

        // Find the number of expired keys, x,  according to the substring "expired_keys:{x}"
        let expired_keys = stats
            .match_indices("expired_keys:")
            .next()
            .map(|(i, _)| &stats[i..i + "expired_keys:".len() + 1])
            .and_then(|s| s.split(':').nth(1))
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(-1);

        // Ensure that no keys were expired.
        assert_eq!(expired_keys, 0);

        // Delete key and reset stats
        glide::cmd("del").arg(&["x"]).exec(server.client())?;
        glide::cmd("config")
            .arg(&["RESETSTAT"])
            .exec(server.client())?;
    }

    Ok(())
}

#[test]
fn test_expire() -> Result<()> {
    let server = start_server_with_module("expire")?;

    // Create a key without TTL
    glide::cmd("set")
        .arg(&["key", "value"])
        .exec(server.client())
        .with_context(|| "failed to run set")?;

    let ttl: i64 = glide::cmd("ttl").arg(&["key"]).query(server.client())?;
    assert_eq!(ttl, -1);

    // Set TTL on the key
    glide::cmd("expire.cmd")
        .arg(&["key", "100"])
        .exec(server.client())
        .with_context(|| "failed to run expire.cmd")?;

    let ttl: i64 = glide::cmd("ttl").arg(&["key"]).query(server.client())?;
    assert!(ttl > 0);

    // Remove TTL on the key
    glide::cmd("expire.cmd")
        .arg(&["key", "-1"])
        .exec(server.client())
        .with_context(|| "failed to run expire.cmd")?;

    let ttl: i64 = glide::cmd("ttl").arg(&["key"]).query(server.client())?;
    assert_eq!(ttl, -1);

    Ok(())
}

#[test]
fn test_alloc() -> Result<()> {
    let server = start_server_with_module("data_type")?;

    // Test set to verify allocation
    let res: i64 = glide::cmd("alloc.set")
        .arg(&["test_key", "10"])
        .query(server.client())
        .with_context(|| "failed to run alloc.set")?;
    assert_eq!(res, 10);

    // Get value and verify content
    let res: String = glide::cmd("alloc.get")
        .arg(&["test_key"])
        .query(server.client())
        .with_context(|| "failed to run alloc.get")?;
    assert_eq!(res, "A".repeat(10));

    // Test set reallocation
    let res: i64 = glide::cmd("alloc.set")
        .arg(&["test_key", "5"])
        .query(server.client())
        .with_context(|| "failed to run alloc.set")?;
    assert_eq!(res, 5);

    // Test get with reallocated key
    let res: String = glide::cmd("alloc.get")
        .arg(&["test_key"])
        .query(server.client())
        .with_context(|| "failed to run alloc.get")?;
    assert_eq!(res, "B".repeat(5));

    let _: i64 = glide::cmd("DEL")
        .arg(&["test_key"])
        .query(server.client())
        .with_context(|| "failed to run DEL")?;

    // Test get with deleted key
    let res: Option<String> = glide::cmd("alloc.get")
        .arg(&["test_key"])
        .query(server.client())
        .with_context(|| "failed to run alloc.get")?;
    assert!(res.is_none());

    Ok(())
}

#[test]
fn test_debug() -> Result<()> {
    let server = start_server_with_module("data_type")?;

    let _: i64 = glide::cmd("alloc.set")
        .arg(&["test_key", "10"])
        .query(server.client())
        .with_context(|| "failed to run alloc.set")?;

    // Test DEBUG DIGEST command to verify digest callback
    let res: String = glide::cmd("DEBUG")
        .arg("digest")
        .query(server.client())
        .with_context(|| "failed to run DEBUG DIGEST")?;
    assert!(
        !res.is_empty(),
        "DEBUG DIGEST should return a non-empty string"
    );

    // Test DEBUG DIGEST-VALUE command to verify digest callback
    let res: Value = glide::cmd("DEBUG")
        .arg(&["digest-value", "test_key"])
        .query(server.client())
        .with_context(|| "failed to run DEBUG DIGEST-VALUE")?;
    assert!(
        !matches!(res, Value::Nil),
        "DEBUG DIGEST-VALUE should not return nil"
    );

    let _: i64 = glide::cmd("DEL")
        .arg("test_key")
        .query(server.client())
        .with_context(|| "failed to run DEL")?;

    // Test DEBUG digest command to verify digest callback on unset key
    let res: String = glide::cmd("DEBUG")
        .arg("digest")
        .query(server.client())
        .with_context(|| "failed to run DEBUG DIGEST")?;
    assert_eq!(res, "0".repeat(40));

    // Start testing add_long_long

    // DB1
    let server1 = start_server_with_module("data_type2")?;

    // DB2
    let server2 = start_server_with_module("data_type2")?;

    // Set on DB1
    let _: i64 = glide::cmd("alloc2.set")
        .arg(&["k1", "3"])
        .query(server1.client())
        .with_context(|| "failed to run alloc2.set")?;

    // Test DEBUG DIGEST command on DB1 to verify digest callback
    let res: String = glide::cmd("DEBUG")
        .arg("digest")
        .query(server1.client())
        .with_context(|| "failed to run DEBUG DIGEST")?;
    assert!(
        !res.is_empty(),
        "DEBUG DIGEST should return a non-empty string"
    );

    // Get on DB1
    let get_res_db1: String = glide::cmd("alloc2.get")
        .arg("k1")
        .query(server1.client())
        .with_context(|| "failed to run DEBUG DIGEST")?;
    assert!(
        !get_res_db1.is_empty(),
        "alloc.get should return a non-empty string"
    );

    // Set on DB2
    let _: i64 = glide::cmd("alloc2.set")
        .arg(&["k1", "3"])
        .query(server2.client())
        .with_context(|| "failed to run alloc2.set")?;

    // Test DEBUG DIGEST command on DB2 to verify digest callback
    let res: String = glide::cmd("DEBUG")
        .arg("digest")
        .query(server2.client())
        .with_context(|| "failed to run DEBUG DIGEST")?;
    assert!(
        !res.is_empty(),
        "DEBUG DIGEST should return a non-empty string"
    );

    // Get on DB2
    let get_res_db2: String = glide::cmd("alloc2.get")
        .arg("k1")
        .query(server2.client())
        .with_context(|| "failed to run DEBUG DIGEST")?;
    assert!(
        !get_res_db2.is_empty(),
        "DEBUG DIGEST should return a non-empty string"
    );

    // Compare digested DB1 & DB2
    assert_eq!(get_res_db1, get_res_db2);

    // Delete key on DB1
    let _: i64 = glide::cmd("DEL")
        .arg("k1")
        .query(server1.client())
        .with_context(|| "failed to run DEL")?;

    // Test DEBUG DIGEST on DB1 to verify digest callback on unset key
    let res_db1: String = glide::cmd("DEBUG")
        .arg("digest")
        .query(server1.client())
        .with_context(|| "failed to run DEBUG DIGEST")?;
    assert_eq!(res_db1, "0".repeat(40));

    // Delete key on DB2
    let _: i64 = glide::cmd("DEL")
        .arg("k1")
        .query(server2.client())
        .with_context(|| "failed to run DEL")?;

    // Test DEBUG DIGEST command on DB2 to verify digest callback on unset key
    let res_db2: String = glide::cmd("DEBUG")
        .arg("digest")
        .query(server2.client())
        .with_context(|| "failed to run DEBUG DIGEST")?;
    assert_eq!(res_db2, "0".repeat(40));

    // Compare empty DB1 & DB2
    assert_eq!(res_db1, res_db2);

    Ok(())
}

#[test]
#[cfg(feature = "min-valkey-compatibility-version-8-0")]
fn test_acl_categories() -> Result<()> {
    let server = start_server_with_module("acl")?;
    // Get all commands that have the ACL read
    let response_data: Vec<String> = glide::cmd("COMMAND")
        .arg(&["LIST", "FILTERBY", "ACLCAT", "read"])
        .query(server.client())
        .with_context(|| "failed to get list of commands associated with read")?;

    // Check if the list of returned commands contains existing_categories which is a new command we added the read ACL to
    let search_str = String::from("existing_categories");
    assert!(response_data.contains(&search_str));

    // Get all commands that have the custom ACL custom_acl_one
    let response_data: Vec<String> = glide::cmd("COMMAND")
        .arg(&["LIST", "FILTERBY", "ACLCAT", "custom_acl_one"])
        .query(server.client())
        .with_context(|| "failed to get list of commands associated with custom_acl_one")?;
    // Check if the two commands we added this custom acl to are returned
    let search_str = String::from("custom_category");
    assert!(response_data.contains(&search_str));
    let search_str = String::from("custom_categories");
    assert!(response_data.contains(&search_str));

    // Get all commands that have the custom ACL custom_acl_two
    let response_data: Vec<String> = glide::cmd("COMMAND")
        .arg(&["LIST", "FILTERBY", "ACLCAT", "custom_acl_two"])
        .query(server.client())
        .with_context(|| "failed to get list of commadns associated with custom_acl_two")?;
    // Check if the two commands we added this custom acl to are returned
    let search_str = String::from("custom_categories");
    assert!(response_data.contains(&search_str));
    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_defrag() -> Result<()> {
    let server = start_server_with_module("data_type")?;
    // Defrag is only compatible with the defualt allocator and is not compatible with ASAN builds. If we see that the server is compiled
    // with not the default allocator we then exit this test early and don't test defrag
    let memory_info: String = glide::cmd("info")
        .arg("memory")
        .query(server.client())
        .with_context(|| "Failed to run info memory")?;
    if memory_info.contains("mem_allocator:libc") {
        return Ok(());
    }
    // Set configs so active defrag will be able to run even with little defragmentation
    glide::cmd("config")
        .arg(&["set", "activedefrag", "yes"])
        .exec(server.client())
        .with_context(|| "failed to run config set activedefrag")?;
    glide::cmd("config")
        .arg(&["set", "active-defrag-threshold-lower", "0"])
        .exec(server.client())
        .with_context(|| "failed to run config set active-defrag-threshold-lower")?;
    glide::cmd("config")
        .arg(&["set", "active-defrag-ignore-bytes", "1"])
        .exec(server.client())
        .with_context(|| "failed to run config set active-defrag-ignore-bytes")?;
    // Create some keys for active defrag to work on
    for i in 1..10000 {
        let key = format!("test_key_{}", i);
        let _: i64 = glide::cmd("alloc.set")
            .arg(&[&key, "500"])
            .query(server.client())
            .with_context(|| "failed to run alloc.set")?;
    }
    let deadline = Instant::now() + EVENT_WAIT_TIMEOUT;
    loop {
        let info: String = glide::cmd("info").arg("stats").query(server.client())?;
        if ["active_defrag_hits", "active_defrag_misses"]
            .iter()
            .any(|key| {
                info.lines()
                    .filter_map(|line| line.split_once(':'))
                    .any(|(field, value)| {
                        field == *key && value.trim().parse::<u64>().unwrap_or(0) > 0
                    })
            })
        {
            break;
        }
        assert!(Instant::now() < deadline, "active defrag did not run");
        thread::sleep(EVENT_POLL_INTERVAL);
    }
    // Check that the getting the values that have been defragged doesn't crash and that the return value is what we expect
    for i in 1..1000 {
        let key = format!("test_key_{}", i);
        let get_return: String = glide::cmd("alloc.get")
            .arg(key)
            .query(server.client())
            .with_context(|| "failed to run alloc.set")?;
        assert!(get_return == "A".repeat(500));
    }
    Ok(())
}

#[test]
fn test_client() -> Result<()> {
    let server = start_server_with_module("client")?;
    // Test client.id command
    glide::cmd("client.id")
        .exec(server.client())
        .with_context(|| "failed execute client.id")?;
    // Test client.set_name
    glide::cmd("client.set_name")
        .arg("test_client")
        .exec(server.client())
        .with_context(|| "failed execute client.set_name")?;
    // test client.get_name
    let resp: String = glide::cmd("client.get_name")
        .query(server.client())
        .with_context(|| "failed execute client.get_name")?;
    assert_eq!(resp, "test_client");
    // test client.username
    let resp: String = glide::cmd("client.username")
        .query(server.client())
        .with_context(|| "failed execute client.username")?;
    assert_eq!(resp, "default");
    // test client.cert
    let error = glide::cmd("client.cert")
        .query::<String>(server.client())
        .expect_err("client.cert should fail when the client has no TLS certificate");
    assert!(error.to_string().contains("Client/Cert: is null"));
    // test client.info
    let resp: String = glide::cmd("client.info")
        .query(server.client())
        .with_context(|| "failed execute client.info")?;
    assert_eq!(resp, "1");
    // Test client.ip command
    let resp: String = glide::cmd("client.ip")
        .query(server.client())
        .with_context(|| "failed execute client.ip")?;
    assert_eq!(resp, "127.0.0.1");
    // Test client.deauth
    let result = glide::cmd("client.deauth")
        .arg(0)
        .query::<String>(server.client());
    match result {
        Ok(resp) => {
            assert_eq!(resp, "OK");
        }
        Err(err) => {
            let error_msg = err.to_string();
            assert!(error_msg.contains("Failed: to deauthenticate and close client"));
        }
    }
    let resp: String = glide::cmd("client.config_get")
        .arg("maxmemory-policy")
        .query(server.client())
        .with_context(|| "failed execute client.config_get")?;
    assert_eq!(resp, "noeviction");
    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_filter() -> Result<()> {
    let server = start_server_with_module("filter1")?;
    // load filter2 module
    glide::cmd("MODULE")
        .arg(&["LOAD", get_module_path("filter2").unwrap().as_str()])
        .exec(server.client())
        .with_context(|| "failed to filter2 module")?;

    // test filter1 module filter for info command
    let resp: String = glide::cmd("info")
        .query(server.client())
        .with_context(|| "failed execute info")?;
    assert_eq!(resp, "info2\n");
    // test the set filter function and verify key/value were replaced
    let _: () = server.client().set("foo", "bar")?;
    let resp2: String = server.client().get("new_key")?;
    assert_eq!(resp2, "new_value");

    // unload the module
    glide::cmd("MODULE")
        .arg(&["UNLOAD", "filter1"])
        .exec(server.client())
        .with_context(|| "failed to unload filter1 module")?;
    // verify the filters are unloaded and commands work as expected
    let resp3: String = glide::cmd("info")
        .query(server.client())
        .with_context(|| "failed execute info")?;
    assert_ne!(resp3, "info2");
    let _: () = server.client().set("foo", "bar")?;
    let resp4: String = server.client().get("foo")?;
    assert_eq!(resp4, "bar");

    Ok(())
}

// Tests basic non-blocking authentication functionality.
// Verifies that:
// - Users can be created and authenticated successfully with correct credentials
// - Authentication fails when incorrect passwords are provided
#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_non_blocking_auth_callbacks() -> Result<()> {
    let server = start_server_with_module("auth")?;

    // Module users - these are handled by the module
    let module_users = [("user1", "module_pass1"), ("user2", "module_pass2")];

    // Engine users - completely different users that should fall through to engine
    let engine_users = [
        ("engine_user1", "engine_pass1"),
        ("engine_user2", "engine_pass2"),
    ];

    // Setup ACL users - both module users (no engine pass) and engine users (with pass)
    setup_acl_users(
        server.client(),
        &module_users
            .iter()
            .map(|(u, _)| (*u, None))
            .collect::<Vec<_>>(),
    )?;
    setup_acl_users(
        server.client(),
        &engine_users
            .iter()
            .map(|(u, p)| (*u, Some(*p)))
            .collect::<Vec<_>>(),
    )?;

    // Test 1: Module authentication
    for (user, module_pass) in module_users.iter() {
        // Correct module password should succeed
        check_auth(
            server.client(),
            user,
            module_pass,
            AuthExpectedResult::Success,
        )?;
        // Wrong password for module user should be denied by module
        check_auth(server.client(), user, "wrong", AuthExpectedResult::Denied)?;
    }

    // Test 2: Engine authentication (different users falling through)
    for (user, engine_pass) in engine_users.iter() {
        // Engine users should succeed with correct password
        check_auth(
            server.client(),
            user,
            engine_pass,
            AuthExpectedResult::Success,
        )?;
        // Engine users should fail with wrong password
        check_auth(
            server.client(),
            user,
            "wrong",
            AuthExpectedResult::EngineDenied,
        )?;
    }

    Ok(())
}

// Tests blocking authentication functionality.
// Verifies that:
// - Authentication requests can block for specified duration
// - Blocked clients are correctly reported in server metrics
// - Successful and failed authentications work as expected
// - Authentication can be aborted
#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_blocking_auth_callbacks() -> Result<()> {
    let server = start_server_with_module("auth")?;
    let port = server.port;
    let (_guard, client) = server.into_parts();
    let client2 = get_valkey_client(port).with_context(|| FAILED_TO_CONNECT_TO_SERVER)?;
    let client3 = get_valkey_client(port).with_context(|| FAILED_TO_CONNECT_TO_SERVER)?;

    // Set up users for blocking auth
    let users = [
        ("blockUser4", "module_blockPass4"),
        ("blockUser5", "module_blockPass5"),
        ("blockUser6", "module_blockPass6"),
        ("blockUserDelay", "blockPassDelay"),
    ];

    // Set up engine users
    let engine_users = [
        ("engine_user1", "engine_pass1"),
        ("engine_user2", "engine_pass2"),
    ];

    // Setup ACL users (no passwords needed)
    setup_acl_users(
        &client,
        &users.iter().map(|(u, _)| (*u, None)).collect::<Vec<_>>(),
    )?;
    // Setup engine users (with passwords)
    setup_acl_users(
        &client,
        &engine_users
            .iter()
            .map(|(u, p)| (*u, Some(*p)))
            .collect::<Vec<_>>(),
    )?;

    // Start auth on first connection with blockUserDelay user as it would create
    // 2-second delay for the testing purpose
    let auth_handle = std::thread::spawn(move || {
        let _: ValkeyResult<String> = glide::cmd("AUTH")
            .arg(&["blockUserDelay", "blockPassDelay"])
            .query(&client);
    });

    wait_for_blocked_clients(&client2)?;

    // Wait for auth to complete
    auth_handle.join().unwrap();

    // Test successful blocking authentications with third connection
    for (user, module_pass) in users.iter() {
        check_auth(&client3, user, module_pass, AuthExpectedResult::Success)?;
    }

    // Test failed blocking authentications
    for (user, _) in users.iter() {
        check_auth(&client3, user, "wrong", AuthExpectedResult::Denied)?;
    }

    // Test engine authentication (fallback)
    for (user, pass) in engine_users.iter() {
        check_auth(&client3, user, pass, AuthExpectedResult::Success)?;
        check_auth(&client3, user, "wrong", AuthExpectedResult::EngineDenied)?;
    }

    // Test abort authentication case
    check_auth(&client3, "blockAbort", "abort", AuthExpectedResult::Aborted)?;

    Ok(())
}

// This test verifies that multiple concurrent authentication callbacks are properly isolated
// and the correct callback is invoked for each client, even under concurrent load.
//
// Test scenario:
// 1. Sets up two groups of users:
//    - users_auth1: Uses blocking_auth_callback_one (fast authentication)
//    - users_auth2: Uses blocking_auth_callback_two (2-second delayed authentication for some users)
//
// 2. Creates authentication requests in this order:
//    a. Starts auth2 requests first
//    b. While auth2 requests are blocked, immediately starts auth1 requests
//
// 3. Verifies callback isolation by leveraging reply callback name in deny
// error response in this example and ensure:
//    - All auth1 users get errors containing "blocked_auth_reply_one" reply callback
//    - All auth2 users get errors containing "blocked_auth_reply_two" reply callback
//
// This test demonstrates that:
// - Authentication callbacks remain isolated even under concurrent load
// - The correct callback is invoked for each user group
// - Callbacks are not mixed up even when faster authentications (auth1)
//   complete while slower ones (auth2 with delay) are still processing
#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_multiple_inflight_blocking_auth_callbacks() -> Result<()> {
    let setup_server = start_server_with_module("auth")?;
    let port = setup_server.port;

    // Set up users for both auth callbacks with (username, module_pass)
    let users_auth1 = [
        ("blockUser1", "module_blockPass1"),
        ("blockUser2", "module_blockPass2"),
        ("blockUser3", "module_blockPass3"),
    ];

    let users_auth2 = [
        ("blockUser4", "module_blockPass4"),
        ("blockUser5", "module_blockPass5"),
        ("blockUser6", "module_blockPass6"),
        ("blockUserDelay", "blockPassDelay"),
    ];

    // Create all users in ACL with no passwords
    setup_acl_users(
        setup_server.client(),
        &users_auth1
            .iter()
            .map(|(u, _)| (*u, None))
            .collect::<Vec<_>>(),
    )?;
    setup_acl_users(
        setup_server.client(),
        &users_auth2
            .iter()
            .map(|(u, _)| (*u, None))
            .collect::<Vec<_>>(),
    )?;

    // Start multiple auth2 connections with wrong passwords
    let auth2_handles: Vec<_> = users_auth2
        .iter()
        .map(|(user, _)| {
            let client = get_valkey_client(port)
                .with_context(|| FAILED_TO_CONNECT_TO_SERVER)
                .unwrap();
            let user = user.to_string();
            let wrong_pass = "wrong".to_string();

            std::thread::spawn(move || {
                let res: ValkeyResult<String> =
                    glide::cmd("AUTH").arg(&[&user, &wrong_pass]).query(&client);
                (user, res)
            })
        })
        .collect();

    // While auth2 requests are blocked, try auth1 requests with wrong passwords
    let auth1_handles: Vec<_> = users_auth1
        .iter()
        .map(|(user, _)| {
            let client = get_valkey_client(port)
                .with_context(|| FAILED_TO_CONNECT_TO_SERVER)
                .unwrap();
            let user = user.to_string();
            let wrong_pass = "wrong".to_string();

            thread::spawn(move || {
                let res: ValkeyResult<String> =
                    glide::cmd("AUTH").arg(&[&user, &wrong_pass]).query(&client);
                (user, res)
            })
        })
        .collect();

    let auth2_results: Vec<(String, ValkeyResult<String>)> = auth2_handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();

    let auth1_results: Vec<(String, ValkeyResult<String>)> = auth1_handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();

    // Verify auth2 results have the correct callback error message
    for (user, result) in auth2_results {
        match result {
            Ok(_) => panic!("Authentication should have failed for user {}", user),
            Err(e) => {
                let err_str = e.to_string();
                assert!(
                    err_str.contains("blocked_auth_reply_two"),
                    "Wrong callback for user {}: expected 'blocked_auth_reply_two' in error, got: {}",
                    user,
                    err_str
                );
            }
        }
    }

    // Verify auth1 results have the correct callback error message
    for (user, result) in auth1_results {
        match result {
            Ok(_) => panic!("Authentication should have failed for user {}", user),
            Err(e) => {
                let err_str = e.to_string();
                assert!(
                    err_str.contains("blocked_auth_reply_one"),
                    "Wrong callback for user {}: expected 'blocked_auth_reply_one' in error, got: {}",
                    user,
                    err_str
                );
            }
        }
    }

    Ok(())
}

// This test verifies proper cleanup of blocked clients during authentication when a client disconnects.
//
//
// The test ensures:
// - Proper cleanup of blocked client resources when client disconnects mid-authentication
// - No memory leaks occur (when run with Address Sanitizer)
// - Server maintains correct blocked client count
//
// This simulates real-world scenarios where clients may disconnect during authentication,
// such as network issues or client termination.
#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_disconnect_client_during_blocking_auth() -> Result<()> {
    let server = start_server_with_module("auth")?;
    let port = server.port;
    let (_guard, client) = server.into_parts();
    let monitor_client = get_valkey_client(port).with_context(|| FAILED_TO_CONNECT_TO_SERVER)?;

    // Set up test user with delay for testing blocking behavior
    let users = [("blockUserDelay", "blockPassDelay")];
    setup_acl_users(
        &client,
        &users.iter().map(|(u, _)| (*u, None)).collect::<Vec<_>>(),
    )?;

    // Start auth in a separate thread that will be disconnected
    let users_clone = users; // Clone the array for the thread
    let auth_handle = std::thread::spawn(move || {
        let (user, module_pass) = users_clone[0]; // Using the first (and only) user
        let result: ValkeyResult<String> =
            glide::cmd("AUTH").arg(&[user, module_pass]).query(&client);

        // We expect this to fail due to connection being closed
        match result {
            Ok(_) => panic!("Authentication should have failed due to disconnection"),
            Err(e) => {
                let err = e.to_string();
                assert!(
                    matches!(e, GlideError::Connection(_)),
                    "Expected a connection error, got: {}",
                    err
                );
            }
        }
    });

    wait_for_blocked_clients(&monitor_client)?;

    // Force disconnect all clients except our monitoring connection
    glide::cmd("CLIENT")
        .arg(&["KILL", "SKIPME", "YES"])
        .query::<()>(&monitor_client)?;

    wait_for_no_blocked_clients(&monitor_client)?;

    // Wait for auth thread to complete and handle any panics
    auth_handle.join().unwrap_or_else(|e| {
        panic!("Auth thread panicked: {:?}", e);
    });

    // Verify we can still authenticate with a new connection
    let verify_client = get_valkey_client(port).with_context(|| FAILED_TO_CONNECT_TO_SERVER)?;
    let (user, module_pass) = users[0];
    check_auth(
        &verify_client,
        user,
        module_pass,
        AuthExpectedResult::Success,
    )?;

    Ok(())
}

#[test]
fn test_preload() -> Result<()> {
    let server = start_server_with_module("preload")?;
    // unload the module
    glide::cmd("MODULE")
        .arg(&["UNLOAD", "preload"])
        .exec(server.client())
        .with_context(|| "failed to unload module")?;

    Ok(())
}

#[test]
fn test_subcmd() -> Result<()> {
    let server = start_server_with_module("subcmd")?;

    // test cmd1
    let resp: Vec<String> = glide::cmd("cmd1")
        .query(server.client())
        .with_context(|| "failed execute cmd1")?;
    // array([simple-string("cmd1 - top level command"), simple-string("cmd1 s1 - first level subcommand"), simple-string("cmd1 s1 s1 - second level command"), simple-string("cmd1 s1 s1 s1 - third level command"), simple-string("cmd1 help - display this message")]))
    assert_eq!(resp.len(), 5);
    // test cmd1 help
    let resp: Vec<String> = glide::cmd("cmd1")
        .arg(&["help"])
        .query(server.client())
        .with_context(|| "failed execute cmd1 help")?;
    assert_eq!(resp.len(), 5);
    // test cmd1 info key
    let resp: Vec<String> = glide::cmd("cmd1")
        .arg(&["info", "key"])
        .query(server.client())
        .with_context(|| "failed execute cmd1 info")?;
    assert!(resp == vec!["key", "value"]);
    // test cmd1 info array
    let resp: Vec<Vec<String>> = glide::cmd("cmd1")
        .arg(&["info", "array"])
        .query(server.client())
        .with_context(|| "failed execute cmd1 info")?;
    assert!(resp.len() == 2);
    assert!(resp[1] == vec!["a", "b", "c"]);
    // test cmd1 s1
    let resp: String = glide::cmd("cmd1")
        .arg(&["s1"])
        .query(server.client())
        .with_context(|| "failed execute cmd1 s1")?;
    assert_eq!(resp, "sub1");
    // test cmd1 s1 s1
    let resp: String = glide::cmd("cmd1")
        .arg(&["s1", "s1"])
        .query(server.client())
        .with_context(|| "failed execute cmd1 s1 s1")?;
    assert_eq!(resp, "sub11");
    // test cmd1 s1 s1 s1
    let resp: String = glide::cmd("cmd1")
        .arg(&["s1", "s1", "s1"])
        .query(server.client())
        .with_context(|| "failed execute cmd1 s1 s1 s1")?;
    assert_eq!(resp, "sub111");

    Ok(())
}

#[test]
fn test_data_type3() -> Result<()> {
    let server = start_server_with_module("data_type3")?;

    // check empty key
    glide::cmd("my-get")
        .arg(&["my-data-type1"])
        .exec(server.client())
        .with_context(|| "failed execute my-get")?;
    // write data to different key elements
    glide::cmd("my-set-string")
        .arg(&["my-data-type1", "string1"])
        .exec(server.client())?;
    glide::cmd("my-set-number")
        .arg(&["my-data-type1", "1"])
        .exec(server.client())?;
    glide::cmd("my-vec-push")
        .arg(&["my-data-type1", "a"])
        .exec(server.client())?;
    glide::cmd("my-map-insert")
        .arg(&["my-data-type1", "k1", "v1"])
        .exec(server.client())?;
    // TODO - how to test output when it returns vector of string, number, vector and map
    let _resp: () = glide::cmd("my-get")
        .arg(&["my-data-type1"])
        .query(server.client())
        .with_context(|| "failed execute my-get")?;
    //assert_eq!(resp, vec!["my_number", "1", "my_string", "string1"]);

    Ok(())
}

#[test]
fn test_crontab() -> Result<()> {
    let _server = start_server_with_module("crontab")?;
    // TODO - add more tests for crontab module, this just loads the module and checks that it doesn't crash
    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_master_link_change_event() -> Result<()> {
    let primary_server = start_server_with_module("server_events")?;
    let primary_port = primary_server.port;

    let replica_server = start_server_with_module("server_events")?;

    // set replicaof to primary_port
    println!("Setting up replication");
    let _: () = glide::cmd("replicaof")
        .arg("127.0.0.1")
        .arg(primary_port)
        .query(replica_server.client())?;

    wait_for_master_link_state(replica_server.client(), true, 1)?;

    // shut down server on primary port
    println!("Shutting down primary server");
    match glide::cmd("SHUTDOWN")
        .arg("NOSAVE")
        .query::<String>(primary_server.client())
    {
        Ok(_) => {
            println!("Primary server shut down successfully")
        }
        Err(GlideError::Connection(_)) => {
            println!("Primary server shut down successfully")
        }
        Err(_) => {
            println!("Failed to shut down primary server")
        }
    }
    drop(primary_server);

    wait_for_master_link_state(replica_server.client(), false, 2)?;

    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_fork_child_event() -> Result<()> {
    let server = start_server_with_module("server_events")?;

    glide::cmd("bgsave")
        .exec(server.client())
        .with_context(|| "failed to run bgsave")?;

    wait_for_event_count(server.client(), "num_fork_child_events", 2)?;

    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_replica_change_event() -> Result<()> {
    let primary_server = start_server_with_module("server_events")?;
    let primary_port = primary_server.port;

    let replica_server = start_server_with_module("server_events")?;

    // setup replication
    let _: () = glide::cmd("replicaof")
        .arg("127.0.0.1")
        .arg(primary_port)
        .query(replica_server.client())?;
    wait_for_replica_change_events(primary_server.client(), 1)?;

    // disable replication
    let _: () = glide::cmd("replicaof")
        .arg("no")
        .arg("one")
        .query(replica_server.client())?;
    wait_for_replica_change_events(primary_server.client(), 2)?;

    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_repl_async_load_event() -> Result<()> {
    let primary_server = start_server_with_module("server_events")?;
    let primary_port = primary_server.port;
    // repl-diskless-load swapdb
    let _: () = glide::cmd("config")
        .arg(&["set", "repl-diskless-load", "swapdb"])
        .exec(primary_server.client())
        .with_context(|| "failed to run config set repl-diskless-load")?;

    let replica_server = start_server_with_module("server_events")?;
    // repl-diskless-load swapdb
    let _: () = glide::cmd("config")
        .arg(&["set", "repl-diskless-load", "swapdb"])
        .exec(replica_server.client())
        .with_context(|| "failed to run config set repl-diskless-load")?;

    // setup replication
    let _: () = glide::cmd("replicaof")
        .arg("127.0.0.1")
        .arg(primary_port)
        .query(replica_server.client())?;
    // The primary delays the diskless BGSAVE before the replica receives the
    // RDB. Wait for the started and completed callbacks instead of racing it.
    wait_for_repl_async_load_events(replica_server.client(), 2)?;

    Ok(())
}

#[test]
#[cfg(feature = "min-redis-compatibility-version-7-2")]
fn test_swapdb_event() -> Result<()> {
    let server = start_server_with_module("server_events")?;

    // run swapdb between db 0 and db 1
    let _: () = glide::cmd("swapdb")
        .arg(&["0", "1"])
        .query(server.client())?;
    // check swapdb event count
    let event_count1: i64 = glide::cmd("num_swapdb_events").query(server.client())?;
    assert_eq!(event_count1, 1);

    // run swapdb between db 1 and db 2
    let _: () = glide::cmd("swapdb")
        .arg(&["1", "2"])
        .query(server.client())?;
    // check swapdb event count
    let event_count2: i64 = glide::cmd("num_swapdb_events").query(server.client())?;
    assert_eq!(event_count2, 2);

    Ok(())
}
