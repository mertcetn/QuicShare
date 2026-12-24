/// Returns the underlying `quicshare-core` version exposed through FFI.
pub fn core_version() -> &'static str {
    quicshare_core::version()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_version_matches_core_crate() {
        assert_eq!(core_version(), quicshare_core::version());
    }
}
