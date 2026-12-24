fn banner() -> String {
    format!(
        "quicshare-cli {} (core {})",
        env!("CARGO_PKG_VERSION"),
        quicshare_core::version()
    )
}

fn main() {
    println!("{}", banner());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_includes_name_and_core_version() {
        let text = banner();
        assert!(text.contains("quicshare-cli"));
        assert!(text.contains(quicshare_core::version()));
    }
}
