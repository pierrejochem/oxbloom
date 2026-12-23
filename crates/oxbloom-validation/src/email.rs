//! The `email` rule: a documented simple check, hand-written and linear, with no regex.
//!
//! An address has exactly one `@`; a local part of 1 to 64 bytes of ASCII letters, digits and
//! ``!#$%&'*+/=?^_`{|}~-`` with single dots not at either end; a domain of 1 to 253 bytes with at
//! least two labels, each 1 to 63 ASCII letters, digits or hyphens not at either end; and 254
//! bytes at most in all. Quoted local parts, IP literals, comments and Unicode are refused; a
//! punycode `xn--` domain passes.

/// The most bytes of a whole address.
const MAX_ADDRESS: usize = 254;
/// The most bytes of the local part.
const MAX_LOCAL: usize = 64;
/// The most bytes of the domain.
const MAX_DOMAIN: usize = 253;
/// The most bytes of one domain label.
const MAX_LABEL: usize = 63;

/// Returns `true` when `value` is an address by the rules of this module.
pub(crate) fn is_valid(value: &str) -> bool {
    if value.len() > MAX_ADDRESS || !value.is_ascii() {
        return false;
    }
    let bytes = value.as_bytes();
    let mut at = None;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'@' {
            if at.is_some() {
                return false;
            }
            at = Some(i);
        }
    }
    let Some(at) = at else {
        return false;
    };
    is_local_part(&bytes[..at]) && is_domain(&bytes[at + 1..])
}

fn is_local_part(local: &[u8]) -> bool {
    (1..=MAX_LOCAL).contains(&local.len())
        && local
            .split(|&b| b == b'.')
            .all(|atom| !atom.is_empty() && atom.iter().all(|&b| is_atom_byte(b)))
}

fn is_atom_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+/=?^_`{|}~-".contains(&b)
}

fn is_domain(domain: &[u8]) -> bool {
    if !(1..=MAX_DOMAIN).contains(&domain.len()) {
        return false;
    }
    let mut labels = 0usize;
    for label in domain.split(|&b| b == b'.') {
        if !is_label(label) {
            return false;
        }
        labels += 1;
    }
    labels >= 2
}

fn is_label(label: &[u8]) -> bool {
    (1..=MAX_LABEL).contains(&label.len())
        && label.first() != Some(&b'-')
        && label.last() != Some(&b'-')
        && label
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_accepts_and_refuses_the_documented_table() {
        let local_64 = format!("{}@example.com", "a".repeat(64));
        let label_63 = format!("a@{}.com", "b".repeat(63));
        // 64 + 1 + (63 + 1 + 63 + 1 + 61) = 254 bytes.
        let full_254 = format!(
            "{}@{}.{}.{}",
            "a".repeat(64),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(61)
        );
        assert_eq!(full_254.len(), 254);
        let accepted = [
            "a@b.co",
            "first.last@example.com",
            "x+tag@sub.example.org",
            "!#$%&'*+/=?^_`{|}~-@example.com",
            "a@xn--bcher-kva.example",
            &local_64,
            &label_63,
            &full_254,
        ];
        for address in accepted {
            assert!(is_valid(address), "refused {address}");
        }

        let local_65 = format!("{}@example.com", "a".repeat(65));
        let label_64 = format!("a@{}.com", "b".repeat(64));
        let full_255 = format!(
            "{}@{}.{}.{}",
            "a".repeat(64),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(62)
        );
        assert_eq!(full_255.len(), 255);
        let huge = format!("{}@example.com", "a".repeat(1 << 20));
        let refused = [
            "",
            "@b.co",
            "a@",
            "a@b",
            "a@@b.co",
            "a@b@c.co",
            ".a@b.co",
            "a.@b.co",
            "a..b@c.co",
            "a@-b.co",
            "a@b-.co",
            "a@b..co",
            "a@.b.co",
            "\"a\"@b.co",
            "a@[127.0.0.1]",
            "a(c)@b.co",
            "é@b.co",
            "a@bü.co",
            &local_65,
            &label_64,
            &full_255,
            &huge,
        ];
        for address in refused {
            assert!(!is_valid(address), "accepted {address}");
        }
    }
}
