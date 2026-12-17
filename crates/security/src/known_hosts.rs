//! Trust-on-first-use pinning of host certificates.
//!
//! A host code is only 40 bits of the certificate hash, so the code alone
//! is not enough to stop a determined impersonator. After the first
//! successful connection the client remembers the host's full
//! fingerprint; any later connection under the same key that presents a
//! different certificate is refused.

use std::path::Path;

use anyhow::{Result, bail};

use crate::identity::{Fingerprint, hex};

/// Outcome of a successful [`check_or_pin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pin {
    /// First time we see `key`: the fingerprint is now remembered.
    New,
    /// `key` was pinned before and the fingerprint matches.
    Match,
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && !key.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Compares `fp` with what is pinned for `key` (a host id or a direct
/// address) in `<dir>/known_hosts.txt`, pinning it when `key` is new.
/// Errors when a different fingerprint is already pinned.
pub fn check_or_pin(dir: &Path, key: &str, fp: &Fingerprint) -> Result<Pin> {
    if !valid_key(key) {
        bail!("invalid host key {key:?}");
    }
    let path = dir.join("known_hosts.txt");
    let want = hex(fp);
    if let Ok(text) = std::fs::read_to_string(&path) {
        for line in text.lines() {
            let mut it = line.split_whitespace();
            if it.next() == Some(key) {
                return match it.next() {
                    Some(have) if have.eq_ignore_ascii_case(&want) => Ok(Pin::Match),
                    _ => bail!(
                        "the certificate of {key} changed — refusing to connect \
                         (possible impersonation; remove its line from {} to re-pair)",
                        path.display()
                    ),
                };
            }
        }
    }
    std::fs::create_dir_all(dir)?;
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    writeln!(f, "{key} {want}")?;
    Ok(Pin::New)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_then_rejects_change() {
        let dir = std::env::temp_dir().join(format!("pt-kh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(check_or_pin(&dir, "abcd2345", &[1; 32]).unwrap(), Pin::New);
        assert_eq!(check_or_pin(&dir, "abcd2345", &[1; 32]).unwrap(), Pin::Match);
        assert!(check_or_pin(&dir, "abcd2345", &[2; 32]).is_err());
        assert_eq!(check_or_pin(&dir, "other", &[2; 32]).unwrap(), Pin::New);
        assert!(check_or_pin(&dir, "bad key", &[2; 32]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
