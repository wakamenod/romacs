//! The libcef ABI the helper is built for, and the line it prints when the
//! libcef it found serves another.
//!
//! The bindings are cef-rs's at CEF 151, cut to the API floor (15100), so
//! a newer libcef serves them as long as it still offers that version.
//! `cef_api_hash(API, 0)` is the first call into libcef in every process:
//! it fixes the version the library serves, and returns the platform hash of
//! that version's API, or NULL when the library does not know it.

/// The CEF API version the helper's bindings describe.
pub const API: i32 = 15100;

/// `cef_api_hash(API, 0)` on Linux: the platform hash of [`API`]'s API.
#[cfg(not(target_os = "macos"))]
pub const HASH: &str = "c1421cb32d35fc3837f9996ede08e224de9db4eb";

/// `cef_api_hash(API, 0)` on macOS (`cef_api_versions.h`).
#[cfg(target_os = "macos")]
pub const HASH: &str = "de1b0fb37f18f9ff7ee1d7b1e323247c559a3bf8";

/// The library's CEF and Chromium versions, from its eight
/// `cef_version_info` entries: CEF major, minor, patch and commit number,
/// then Chromium major, minor, build and patch.
#[must_use]
pub fn versions(info: [i32; 8]) -> (String, String) {
    let [major, minor, patch, _commit, c_major, c_minor, c_build, c_patch] = info;
    (format!("{major}.{minor}.{patch}"), format!("{c_major}.{c_minor}.{c_build}.{c_patch}"))
}

/// Why the library is refused, given the hash it returned (FOUND) and its
/// version INFO; `None` when it serves [`API`].
#[must_use]
pub fn refusal(found: Option<&str>, info: [i32; 8]) -> Option<String> {
    let (cef, chromium) = versions(info);
    let what = format!("the libcef found (CEF {cef}, Chromium {chromium})");
    match found {
        Some(hash) if hash == HASH => None,
        Some(hash) => Some(format!("romacs-browser: {what} serves CEF API {API} with hash {hash}, not {HASH}")),
        None => Some(format!("romacs-browser: {what} does not serve CEF API {API}; a CEF from 151 on is needed")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_floor_hash_is_accepted() { assert_eq!(refusal(Some(HASH), [158, 0, 6, 0, 158, 0, 1, 2]), None) }

    #[test]
    fn a_refusal_says_what_was_found() {
        let line = refusal(None, [0; 8]).expect("refused");
        assert!(line.contains("CEF 0.0.0") && line.contains("15100"), "{line}");
        let line = refusal(Some("ab"), [140, 1, 2, 3, 140, 0, 7000, 1]).expect("refused");
        assert!(line.contains("CEF 140.1.2, Chromium 140.0.7000.1") && line.contains("hash ab"), "{line}");
    }
}
