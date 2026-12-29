use std::ffi::CStr;
use std::ptr::{self, NonNull};

use crate::utils::display_cstring;
use crate::Context;
use crate::{raw, ValkeyString};

pub struct ServerInfo {
    ctx: *mut raw::RedisModuleCtx,
    pub(crate) inner: *mut raw::RedisModuleServerInfoData,
}

impl Drop for ServerInfo {
    fn drop(&mut self) {
        unsafe { raw::RedisModule_FreeServerInfo.unwrap()(self.ctx, self.inner) };
    }
}

impl ServerInfo {
    /// Creates a new `ServerInfo` without requiring a context.
    ///
    /// The underlying Module API permits a NULL context for both
    /// `GetServerInfo` and `FreeServerInfo`.
    #[must_use]
    pub fn new(section: &str) -> Self {
        Self::with_context(ptr::null_mut(), section)
    }

    /// A NUL in a section or field name is written as in the `add_info_*` functions, so the names
    /// match after the prefix that the server adds.
    fn with_context(ctx: *mut raw::RedisModuleCtx, section: &str) -> Self {
        let section = display_cstring(section);
        let inner = unsafe { raw::RedisModule_GetServerInfo.unwrap()(ctx, section.as_ptr()) };
        Self { ctx, inner }
    }

    /// Returns a field value as a `ValkeyString`.
    ///
    /// This works both with and without a context. When no context is
    /// available, the returned `ValkeyString` will not be registered with the
    /// auto memory mechanism, but Rust's `Drop` ensures proper cleanup.
    pub fn field(&self, field: &str) -> Option<ValkeyString> {
        let field = display_cstring(field);
        let value = unsafe {
            raw::RedisModule_ServerInfoGetField.unwrap()(self.ctx, self.inner, field.as_ptr())
        };
        if value.is_null() {
            None
        } else {
            Some(ValkeyString::new(NonNull::new(self.ctx), value))
        }
    }

    /// Returns a field value as a `&str`. Does not require a context.
    ///
    /// The returned string borrows from the `ServerInfo` data and is valid
    /// for the lifetime of this `ServerInfo`.
    pub fn field_c(&self, field: &str) -> Option<&str> {
        let field = display_cstring(field);
        let value =
            unsafe { raw::RedisModule_ServerInfoGetFieldC.unwrap()(self.inner, field.as_ptr()) };
        if value.is_null() {
            None
        } else {
            unsafe { CStr::from_ptr(value) }.to_str().ok()
        }
    }

    /// Returns a field value as a signed integer. Does not require a context.
    pub fn field_signed(&self, field: &str) -> Option<i64> {
        let field = display_cstring(field);
        let mut err: std::os::raw::c_int = 0;
        let value = unsafe {
            raw::RedisModule_ServerInfoGetFieldSigned.unwrap()(self.inner, field.as_ptr(), &mut err)
        };
        if err != 0 {
            None
        } else {
            Some(value)
        }
    }

    /// Returns a field value as an unsigned integer. Does not require a context.
    pub fn field_unsigned(&self, field: &str) -> Option<u64> {
        let field = display_cstring(field);
        let mut err: std::os::raw::c_int = 0;
        let value = unsafe {
            raw::RedisModule_ServerInfoGetFieldUnsigned.unwrap()(
                self.inner,
                field.as_ptr(),
                &mut err,
            )
        };
        if err != 0 {
            None
        } else {
            Some(value)
        }
    }

    /// Returns a field value as a double. Does not require a context.
    pub fn field_double(&self, field: &str) -> Option<f64> {
        let field = display_cstring(field);
        let mut err: std::os::raw::c_int = 0;
        let value = unsafe {
            raw::RedisModule_ServerInfoGetFieldDouble.unwrap()(self.inner, field.as_ptr(), &mut err)
        };
        if err != 0 {
            None
        } else {
            Some(value)
        }
    }
}

impl Context {
    #[must_use]
    pub fn server_info(&self, section: &str) -> ServerInfo {
        ServerInfo::with_context(self.ctx, section)
    }
}
