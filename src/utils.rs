use regex::Regex;
use std::ffi::{CString, NulError};

/// Extracts regexp captures
///
/// Extract from `s` the captures defined in `reg_exp`
pub fn get_regexp_captures<'a>(s: &'a str, reg_exp: &str) -> Option<Vec<&'a str>> {
    Regex::new(reg_exp).map_or_else(
        |_| None,
        |re| {
            let mut res: Vec<&str> = Vec::new();
            re.captures_iter(s).for_each(|captures| {
                for i in 1..captures.len() {
                    res.push(captures.get(i).map_or_else(|| "", |m| m.as_str()));
                }
            });
            Some(res)
        },
    )
}

/// `text` as a C string for the server to display. A C string ends at its first NUL, so each NUL
/// in `text` becomes the two visible characters `\0`.
///
/// Only for text a person reads. A key, field or value goes to the server by length, unchanged,
/// as a [`crate::ValkeyString`].
#[allow(clippy::disallowed_methods)] // The one conversion that cannot fail: no NUL is left.
pub(crate) fn display_cstring(text: &str) -> CString {
    CString::new(text.replace('\0', "\\0")).expect("every NUL was replaced")
}

/// `name` as a C string for the server to look up, or `None` when it holds a NUL: the server knows
/// no such name, and a C string would make it look up the part before the NUL.
#[allow(clippy::disallowed_methods)] // Callers must handle `None`.
pub(crate) fn lookup_cstring(name: &str) -> Option<CString> {
    CString::new(name).ok()
}

/// `text`, which the module author wrote, as a C string to register with the server at load. A NUL
/// is a mistake in the module, so it is an error rather than a changed name.
#[allow(clippy::disallowed_methods)] // Callers must handle the error.
#[doc(hidden)]
pub fn registration_cstring<T: Into<Vec<u8>>>(text: T) -> Result<CString, NulError> {
    CString::new(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nul_is_shown_refused_or_reported() {
        assert_eq!(display_cstring("a\0b").as_c_str(), c"a\\0b");
        assert_eq!(display_cstring("héllo").as_c_str(), c"héllo");
        assert!(lookup_cstring("a\0b").is_none());
        assert_eq!(lookup_cstring("ab").unwrap().as_c_str(), c"ab");
        assert!(registration_cstring("a\0b").is_err());
    }
}
