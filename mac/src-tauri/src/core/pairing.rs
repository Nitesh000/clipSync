//! One-time pairing: QR URI with a short-lived key, confirm, issue a device key.

use serde::Serialize;

use super::crypto::{b64url, random_key, KeyBytes};
use super::frame::now_ms;

pub const PAIRING_TTL_MS: i64 = 120_000;

pub struct PairingSession {
    pub key: KeyBytes,
    pub expires_at: i64,
    pub uri: String,
    /// A phone is mid-handshake with this key.
    pub busy: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingInfo {
    pub uri: String,
    pub expires_at: i64,
    /// `ip:port` strings for "connect by IP".
    pub addresses: Vec<String>,
}

impl PairingSession {
    /// `direct` = optional `(host, port)` appended as `&h=&p=`, so the phone
    /// can connect without mDNS (emulator, multicast-blocking networks).
    pub fn new(server_id: &str, name: &str, direct: Option<(&str, u16)>) -> Self {
        let key = random_key();
        let mut uri = format!(
            "clipsync://pair?v=1&id={}&n={}&k={}",
            percent_encode(server_id),
            percent_encode(name),
            b64url(&key)
        );
        if let Some((host, port)) = direct {
            uri.push_str(&format!("&h={}&p={port}", percent_encode(host)));
        }
        Self { key, expires_at: now_ms() + PAIRING_TTL_MS, uri, busy: false }
    }

    /// Also offer an IPv6 link-local address (`&h6=`, no zone): the phone
    /// tries it, on the same port, when `h` doesn't answer.
    pub fn with_v6(mut self, v6: Option<std::net::Ipv6Addr>) -> Self {
        if let Some(a) = v6 {
            self.uri.push_str(&format!("&h6={}", percent_encode(&a.to_string())));
        }
        self
    }

    pub fn expired(&self) -> bool {
        now_ms() > self.expires_at
    }
}

/// RFC 3986 percent-encoding of everything but unreserved characters
/// (spaces become `%20`, never `+`).
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_shape() {
        let s = PairingSession::new("abc-123", "Yuu's Mac", None);
        assert!(s.uri.starts_with("clipsync://pair?v=1&id=abc-123&n=Yuu%27s%20Mac&k="));
        let k = s.uri.split("k=").nth(1).unwrap().split('&').next().unwrap();
        assert_eq!(crate::core::crypto::b64url_decode(k).unwrap(), s.key);
        assert!(!s.expired());
        let s = PairingSession::new("a", "b", Some(("10.0.2.2", 5000)));
        let v6 = PairingSession::new("a", "b", Some(("192.168.1.6", 5000))).with_v6("fe80::141f:e0e8:48fe:ffd9".parse().ok());
        assert!(v6.uri.ends_with("&h=192.168.1.6&p=5000&h6=fe80%3A%3A141f%3Ae0e8%3A48fe%3Affd9"), "{}", v6.uri);
        assert!(s.uri.ends_with("&h=10.0.2.2&p=5000"));
    }
}
