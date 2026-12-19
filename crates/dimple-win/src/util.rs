//! Small shared helpers used across the platform layer.

/// Encodes a Rust string as a NUL-terminated UTF-16 buffer for Win32 APIs.
pub(crate) fn wide_string(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_string_is_nul_terminated() {
        let wide = wide_string("D");
        assert_eq!(wide, vec![b'D' as u16, 0]);
    }
}
