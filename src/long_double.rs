use crate::{raw, Context, ValkeyError, ValkeyResult, ValkeyString};
use std::ffi::{c_char, c_int, c_void, CStr};
use std::mem::MaybeUninit;
use std::ptr;

/// A native C `long double`, obtained from [`ValkeyString::parse_long_double`]
/// or [`load_long_double`]. Its representation is local to this target; use
/// the server's string or RDB APIs for interchange.
#[derive(Clone, Copy)]
pub struct LongDouble {
    // Native padding may be indeterminate, even after a successful conversion.
    bytes: [MaybeUninit<u8>; raw::VALKEY_RS_LONG_DOUBLE_SIZE as usize],
}

extern "C" {
    fn Export_StringToLongDouble(s: *const c_void, out: *mut c_void, size: usize) -> *const c_char;
    fn Export_CreateStringFromLongDouble(
        ctx: *mut c_void,
        value: *const c_void,
        human: c_int,
        out: *mut *mut c_void,
    ) -> *const c_char;
    fn Export_ReplyWithLongDouble(ctx: *mut c_void, value: *const c_void) -> *const c_char;
    fn Export_SaveLongDouble(io: *mut c_void, value: *const c_void) -> *const c_char;
    fn Export_LoadLongDouble(io: *mut c_void, out: *mut c_void, size: usize) -> *const c_char;
}

fn check(error: *const c_char) -> ValkeyResult<()> {
    if error.is_null() {
        return Ok(());
    }
    // SAFETY: Each shim returns NULL or a static NUL-terminated error literal.
    Err(ValkeyError::Str(unsafe { CStr::from_ptr(error) }.to_str()?))
}

impl LongDouble {
    fn read(f: impl FnOnce(*mut c_void, usize) -> *const c_char) -> ValkeyResult<Self> {
        let mut bytes = [MaybeUninit::uninit(); raw::VALKEY_RS_LONG_DOUBLE_SIZE as usize];
        check(f(bytes.as_mut_ptr().cast(), bytes.len()))?;
        Ok(Self { bytes })
    }
}

impl ValkeyString {
    /// Parse using the server's native precision without converting through `f64`.
    pub fn parse_long_double(&self) -> ValkeyResult<LongDouble> {
        // SAFETY: The string stays live and read provides native-sized output storage.
        LongDouble::read(|out, size| unsafe {
            Export_StringToLongDouble(self.inner.cast(), out, size)
        })
    }
}

impl Context {
    /// Format using the server's human-friendly or automatic number format.
    pub fn create_string_from_long_double(
        &self,
        value: LongDouble,
        human_friendly: bool,
    ) -> ValkeyResult<ValkeyString> {
        let mut out = ptr::null_mut();
        // SAFETY: API initialization precedes command execution. The shim borrows
        // the context and value and transfers one string freed by ValkeyString.
        unsafe {
            raw::RedisModule_FreeString
                .ok_or(ValkeyError::Str("ERR FreeString API unavailable"))?;
            check(Export_CreateStringFromLongDouble(
                self.ctx.cast(),
                value.bytes.as_ptr().cast(),
                human_friendly.into(),
                &mut out,
            ))?;
        }
        Ok(ValkeyString::from_redis_module_string(self.ctx, out.cast()))
    }

    /// Send a native long double reply. Return `ValkeyValue::NoReply` afterwards.
    pub fn reply_with_long_double(&self, value: LongDouble) -> ValkeyResult<()> {
        // SAFETY: The server borrows this command context and the C-produced value.
        unsafe {
            check(Export_ReplyWithLongDouble(
                self.ctx.cast(),
                value.bytes.as_ptr().cast(),
            ))
        }
    }
}

/// Write one native long double to the current RDB save callback's stream.
pub fn save_long_double(io: &mut raw::RedisModuleIO, value: LongDouble) -> ValkeyResult<()> {
    // SAFETY: The stream is exclusively borrowed and the value was produced by C.
    unsafe {
        check(Export_SaveLongDouble(
            ptr::from_mut(io).cast(),
            value.bytes.as_ptr().cast(),
        ))
    }
}

/// Read one value written by the module API's `SaveLongDouble`, including from C.
///
/// Set [`raw::ModuleOptions::HANDLE_IO_ERRORS`] with [`Context::set_module_options`]
/// during initialization. Otherwise the server may abort on a read error before
/// this function can return `Err`. All module loaders must handle I/O errors.
pub fn load_long_double(io: &mut raw::RedisModuleIO) -> ValkeyResult<LongDouble> {
    // SAFETY: The stream is exclusively borrowed and read supplies native-sized storage.
    LongDouble::read(|out, size| unsafe {
        Export_LoadLongDouble(ptr::from_mut(io).cast(), out, size)
    })
}

#[cfg(test)]
mod tests {
    use crate::ValkeyString;

    #[test]
    fn unavailable_parser_is_an_error() {
        let value = ValkeyString::test("1.25");
        assert_eq!(
            value.parse_long_double().err().unwrap().to_string(),
            "ERR StringToLongDouble API unavailable"
        );
    }
}
