use valkey_module::alloc::ValkeyAlloc;
use valkey_module::{
    valkey_module, AclCheckError, AclPermissions, Context, NextArg, ValkeyError, ValkeyResult,
    ValkeyString, ValkeyValue, VALKEY_OK,
};

fn verify_key_access_for_user(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    let mut args = args.into_iter().skip(1);
    let user = args.next_arg()?;
    let key = args.next_arg()?;
    let res = ctx.acl_check_key_permission(&user, &key, &AclPermissions::all());
    if let Err(err) = res {
        return Err(ValkeyError::String(format!("Err {err}")));
    }
    Ok(ValkeyValue::SimpleStringStatic("OK"))
}

fn get_current_user(ctx: &Context, _args: Vec<ValkeyString>) -> ValkeyResult {
    Ok(ValkeyValue::BulkValkeyString(ctx.get_current_user()))
}

fn acl_check_result(res: Result<(), AclCheckError>) -> ValkeyResult {
    match res {
        Ok(()) => Ok(ValkeyValue::SimpleStringStatic("OK")),
        Err(AclCheckError::Denied(reason)) => {
            Err(ValkeyError::String(format!("NOPERM denied by {reason}")))
        }
        Err(err) => Err(ValkeyError::String(format!("ERR {err}"))),
    }
}

/// verify_command_access_for_user <user> <dbid> <command> [arg ...]
fn verify_command_access_for_user(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    if args.len() < 4 {
        return Err(ValkeyError::WrongArity);
    }
    let mut args = args.into_iter().skip(1);
    let user = args.next_arg()?;
    let db_id = args.next_i64()?;
    let db_id = i32::try_from(db_id).map_err(|_| ValkeyError::Str("ERR invalid database id"))?;
    let command: Vec<ValkeyString> = args.collect();
    acl_check_result(ctx.acl_check_permissions(&user, &command, db_id))
}

/// verify_key_prefix_access_for_user <user> <prefix> <R|W|RW|INVALID>
fn verify_key_prefix_access_for_user(ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    let mut args = args.into_iter().skip(1);
    let user = args.next_arg()?;
    let prefix = args.next_arg()?;
    let mode = args.next_string()?;
    let permissions = match mode.to_ascii_uppercase().as_str() {
        "R" => AclPermissions::ACCESS,
        "W" => AclPermissions::INSERT | AclPermissions::DELETE | AclPermissions::UPDATE,
        "RW" => AclPermissions::all(),
        // Bits outside the documented key flags, to exercise the server's input validation.
        _ => AclPermissions::from_bits_retain(1 << 30),
    };
    acl_check_result(ctx.acl_check_key_prefix_permissions(&user, prefix.as_slice(), &permissions))
}

fn custom_category(_ctx: &Context, _args: Vec<ValkeyString>) -> ValkeyResult {
    VALKEY_OK
}
fn custom_categories(_ctx: &Context, _args: Vec<ValkeyString>) -> ValkeyResult {
    VALKEY_OK
}
fn existing_categories(_ctx: &Context, _args: Vec<ValkeyString>) -> ValkeyResult {
    VALKEY_OK
}

//////////////////////////////////////////////////////

valkey_module! {
    name: "acl",
    version: 1,
    allocator: (ValkeyAlloc, ValkeyAlloc),
    data_types: [],
    acl_categories: [
        "custom_acl_one",
        "custom_acl_two"
    ]
    commands: [
        ["verify_key_access_for_user", verify_key_access_for_user, "", 0, 0, 0],
        ["get_current_user", get_current_user, "", 0, 0, 0],
        ["verify_command_access_for_user", verify_command_access_for_user, "", 0, 0, 0],
        ["verify_key_prefix_access_for_user", verify_key_prefix_access_for_user, "", 0, 0, 0],
        ["custom_category", custom_category, "write",  0, 0, 0, "custom_acl_one"],
        ["custom_categories", custom_categories, "", 0, 0, 0, "custom_acl_one custom_acl_two"],
        ["existing_categories", existing_categories, "write", 0, 0, 0, "read fast admin"],
    ],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_current_user() {
        let mut context = Context::test();
        context.expect_get_current_user("alice");

        let result = get_current_user(&context, Vec::new())
            .expect("configured current user should be returned");

        assert_eq!(
            result,
            ValkeyValue::BulkValkeyString(ValkeyString::test("alice"))
        );
    }
}
