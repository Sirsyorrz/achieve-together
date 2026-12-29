//! The two things people paste: a relay link to host with, and an invite to join with.

use anyhow::{bail, Context, Result};
use reqwest::Url;
use sha2::{Digest, Sha256};

/// `https://relay.example#password`. Only hosts have it.
#[derive(Debug, Clone, PartialEq)]
pub struct RelayLink {
    pub url: String,
    pub password: String,
}

impl RelayLink {
    pub fn parse(text: &str) -> Result<Self> {
        let (address, password) = text
            .trim()
            .split_once('#')
            .filter(|(_, password)| !password.is_empty())
            .context("A relay link ends in # and a password.")?;
        if !password.bytes().all(|b| b.is_ascii_graphic()) {
            bail!("The password in this relay link has characters that can't be used.");
        }
        let url = base(address).context("This relay link has no valid address in it.")?;
        Ok(Self { url, password: password.into() })
    }
}

/// `relay.example/ABC123`. Never has the password, so players can't host with it.
pub fn make(relay_url: &str, code: &str) -> String {
    format!("{}/{code}", short(relay_url))
}

pub fn parse(text: &str) -> Result<(String, String)> {
    let wrong = "Paste the whole invite from the host. It looks like relay.example.com/ABC123.";
    let (address, code) = text.trim().rsplit_once('/').context(wrong)?;
    // The code becomes part of a file name and a web address.
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase()) {
        bail!(wrong);
    }
    Ok((base(address).context(wrong)?, code.into()))
}

pub fn short(relay_url: &str) -> &str {
    relay_url.strip_prefix("https://").unwrap_or(relay_url)
}

/// A relay sees the token players send it, so each gets its own. Otherwise one relay could pose
/// as its players on another.
pub fn token_for(relay_url: &str, token: &str) -> String {
    let hash = Sha256::digest(format!("{token} {relay_url}"));
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

fn base(address: &str) -> Option<String> {
    let address = address.trim_end_matches('/');
    let full = if address.contains("://") { address.into() } else { format!("https://{address}") };
    let url = Url::parse(&full).ok()?;
    let host = url.host_str()?;
    let local = host == "localhost" || host == "127.0.0.1";
    let plain = url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    let secure = url.scheme() == "https" || (url.scheme() == "http" && local);
    (plain && secure).then(|| url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_links() {
        let link = RelayLink::parse(" https://Relay.example/#s3cret ").unwrap();
        assert_eq!(link.url, "https://relay.example");
        assert_eq!(link.password, "s3cret");
        assert_eq!(RelayLink::parse("relay.example#s3cret").unwrap(), link);
        assert!(RelayLink::parse("http://127.0.0.1:8787#x").is_ok());
        for bad in [
            "",
            "#x",
            "https://relay.example",
            "https://relay.example#",
            "http://relay.example#x",
            "https://relay.example/a#x",
            "relay.example#a b",
        ] {
            assert!(RelayLink::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn invites() {
        for url in ["https://relay.example", "http://127.0.0.1:8787"] {
            let invite = make(url, "ABC123");
            assert_eq!(parse(&invite).unwrap(), (url.into(), "ABC123".into()));
        }
        assert_eq!(make("https://relay.example", "ABC123"), "relay.example/ABC123");
        for bad in [
            "",
            "ABC123",
            "/ABC123",
            "relay.example/abc123",
            "a@relay.example/ABC123",
            "relay.example/ABC1234",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn tokens_differ_per_relay() {
        let token = token_for("https://a.example", "secret");
        assert_eq!(token.len(), 64);
        assert_eq!(token, token_for("https://a.example", "secret"));
        assert_ne!(token, token_for("https://b.example", "secret"));
    }
}
