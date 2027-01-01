use std::fmt::Write;
use std::path::Path;

// Encode the existing host root independently of the server. Keep each
// fixture's URI suffix literal, including missing files, escapes and "..".
pub fn root(path: &Path) -> String {
    let path = path.canonicalize().unwrap();
    let path = path.to_str().unwrap();
    #[cfg(windows)]
    let path = {
        let drive = path.strip_prefix(r"\\?\").unwrap_or(path);
        assert!(drive.as_bytes()[0].is_ascii_alphabetic() && drive[1..].starts_with(":\\"));
        format!("/{}", drive.replace('\\', "/"))
    };
    let mut encoded = String::new();
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~:/".contains(&b) {
            encoded.push(b as char);
        } else {
            write!(&mut encoded, "%{b:02X}").unwrap();
        }
    }
    encoded
}
