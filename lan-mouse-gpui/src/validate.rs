//! Checks what the user typed before anything is sent to the service.

use std::net::IpAddr;

/// Why an input cannot be used. The strings module turns it into a sentence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputError {
    AddressMissing,
    AddressInvalid,
    PortInvalid,
    NameMissing,
    FingerprintMissing,
    FingerprintInvalid,
    /// the fingerprint is the one of this device
    FingerprintOwn,
}

/// How a device is reached.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Address {
    Host(String),
    Ips(Vec<IpAddr>),
}

/// A host name, or one or more IP addresses separated by commas or spaces.
pub fn address(input: &str) -> Result<Address, InputError> {
    let parts: Vec<&str> = input
        .split(|c: char| c == ',' || c == '，' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(InputError::AddressMissing);
    }
    let mut ips: Vec<IpAddr> = Vec::new();
    for ip in parts.iter().map_while(|part| part.parse().ok()) {
        if !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    if parts.iter().all(|part| part.parse::<IpAddr>().is_ok()) {
        return Ok(Address::Ips(ips));
    }
    match parts[..] {
        [host] if is_host_name(host) => Ok(Address::Host(host.to_owned())),
        _ => Err(InputError::AddressInvalid),
    }
}

fn is_host_name(host: &str) -> bool {
    let name = host.strip_suffix('.').unwrap_or(host);
    let label_ok = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    // a number at the end is a mistyped IPv4 address
    let last_is_number = name
        .rsplit('.')
        .next()
        .is_some_and(|label| label.chars().all(|c| c.is_ascii_digit()));
    name.len() <= 253 && !last_is_number && name.split('.').all(label_ok)
}

pub fn port(input: &str) -> Result<u16, InputError> {
    match input.trim().parse() {
        Ok(0) | Err(_) => Err(InputError::PortInvalid),
        Ok(port) => Ok(port),
    }
}

pub fn name(input: &str) -> Result<String, InputError> {
    match input.trim() {
        "" => Err(InputError::NameMissing),
        name => Ok(name.to_owned()),
    }
}

/// Two lines of the same length, so that it can be compared by eye.
pub fn fingerprint_lines(fingerprint: &str) -> Vec<String> {
    let pairs: Vec<&str> = fingerprint.split(':').collect();
    pairs.chunks(16).map(|line| line.join(":")).collect()
}

/// A SHA-256 fingerprint in the form the service compares: 32 lower case hex
/// pairs separated by colons. Colons may be missing in the input.
pub fn fingerprint(input: &str, own: Option<&str>) -> Result<String, InputError> {
    let input = input.trim();
    if input.is_empty() {
        return Err(InputError::FingerprintMissing);
    }
    let pairs: Vec<&str> = if input.contains(':') {
        input.split(':').collect()
    } else if input.is_ascii() {
        (0..input.len().div_ceil(2))
            .map(|i| &input[2 * i..input.len().min(2 * i + 2)])
            .collect()
    } else {
        vec![]
    };
    let pair_ok = |pair: &&str| pair.len() == 2 && pair.chars().all(|c| c.is_ascii_hexdigit());
    if pairs.len() != 32 || !pairs.iter().all(pair_ok) {
        return Err(InputError::FingerprintInvalid);
    }
    let fingerprint = pairs.join(":").to_ascii_lowercase();
    if own == Some(fingerprint.as_str()) {
        return Err(InputError::FingerprintOwn);
    }
    Ok(fingerprint)
}

/// `None` for an empty command, which runs nothing.
pub fn command(input: &str) -> Option<String> {
    let command = input.trim();
    (!command.is_empty()).then(|| command.to_owned())
}

/// The ends of a fingerprint, for lists.
pub fn short_fingerprint(fingerprint: &str) -> String {
    let (start, end) = (
        fingerprint.get(..11),
        fingerprint.get(fingerprint.len().saturating_sub(11)..),
    );
    match (start, end) {
        (Some(start), Some(end)) if fingerprint.len() > 26 => format!("{start} … {end}"),
        _ => fingerprint.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(address("  "), Err(InputError::AddressMissing));
        assert_eq!(
            address(" studio.local "),
            Ok(Address::Host("studio.local".into()))
        );
        assert_eq!(
            address("192.168.1.21"),
            Ok(Address::Ips(vec![ip("192.168.1.21")]))
        );
        assert_eq!(
            address("10.0.0.1, fe80::1 10.0.0.1"),
            Ok(Address::Ips(vec![ip("10.0.0.1"), ip("fe80::1")]))
        );
        for bad in [
            "192.168.1",
            "192.168.1.300",
            "10.0.0.1:4242",
            "a b",
            "10.0.0.1 studio",
            "-x",
            "a..b",
            "http://studio",
        ] {
            assert_eq!(address(bad), Err(InputError::AddressInvalid), "{bad}");
        }
    }

    #[test]
    fn ports() {
        assert_eq!(port(" 4242 "), Ok(4242));
        for bad in ["", "0", "65536", "-1", "x"] {
            assert_eq!(port(bad), Err(InputError::PortInvalid), "{bad}");
        }
    }

    #[test]
    fn fingerprints() {
        let good = ["ab"; 32].join(":");
        assert_eq!(fingerprint(&good, None), Ok(good.clone()));
        assert_eq!(fingerprint(&"AB".repeat(32), None), Ok(good.clone()));
        assert_eq!(
            fingerprint(&good, Some(&good)),
            Err(InputError::FingerprintOwn)
        );
        assert_eq!(fingerprint(" ", None), Err(InputError::FingerprintMissing));
        for bad in [
            "ab:cd".to_owned(),
            ["ab"; 31].join(":"),
            ["ab"; 33].join(":"),
            "a".repeat(63),
            "zz".repeat(32),
            "指".repeat(32),
            format!("{good}:"),
        ] {
            assert_eq!(
                fingerprint(&bad, None),
                Err(InputError::FingerprintInvalid),
                "{bad}"
            );
        }
    }

    #[test]
    fn empty_commands_run_nothing() {
        assert_eq!(command("  "), None);
        assert_eq!(command(" echo hi "), Some("echo hi".into()));
    }

    #[test]
    fn fingerprints_are_shortened_in_the_middle() {
        let long = "a1:b2:c3:d4:00:00:00:00:00:00:e5:f6:a7:b8";
        assert_eq!(short_fingerprint(long), "a1:b2:c3:d4 … e5:f6:a7:b8");
        assert_eq!(short_fingerprint("ab:cd"), "ab:cd");
        assert_eq!(short_fingerprint("ä"), "ä");
    }
}
