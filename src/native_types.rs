use std::cell::RefCell;
use std::ptr;

use crate::raw;
use crate::utils::registration_cstring;

pub struct ValkeyType {
    name: &'static str,
    version: i32,
    type_methods: raw::RedisModuleTypeMethods,
    pub raw_type: RefCell<*mut raw::RedisModuleType>,
}

// We want to be able to create static instances of this type,
// which means we need to implement Sync.
unsafe impl Sync for ValkeyType {}

impl ValkeyType {
    #[must_use]
    pub const fn new(
        name: &'static str,
        version: i32,
        type_methods: raw::RedisModuleTypeMethods,
    ) -> Self {
        Self {
            name,
            version,
            type_methods,
            raw_type: RefCell::new(ptr::null_mut()),
        }
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn create_data_type(&self, ctx: *mut raw::RedisModuleCtx) -> Result<(), &str> {
        let Ok(type_name) = registration_cstring(self.name) else {
            let msg = "The native type name must not contain a NUL";
            redis_log(ctx, msg);
            return Err(msg);
        };
        if self.name.len() != 9 {
            let msg = "Valkey requires the length of native type names to be exactly 9 characters";
            redis_log(ctx, format!("{msg}, name is: '{}'", self.name).as_str());
            return Err(msg);
        }

        let redis_type = unsafe {
            raw::RedisModule_CreateDataType.unwrap()(
                ctx,
                type_name.as_ptr(),
                self.version, // Encoding version
                &mut self.type_methods.clone(),
            )
        };

        if redis_type.is_null() {
            redis_log(ctx, "Error: created data type is null");
            return Err("Error: created data type is null");
        }

        *self.raw_type.borrow_mut() = redis_type;

        redis_log(
            ctx,
            format!("Created new data type '{}'", self.name).as_str(),
        );

        Ok(())
    }
}

/// Logs a notice message through the safe module logging API.
pub fn redis_log(ctx: *mut raw::RedisModuleCtx, msg: &str) {
    crate::logging::log_internal(ctx, crate::logging::ValkeyLogLevel::Notice, msg);
}
