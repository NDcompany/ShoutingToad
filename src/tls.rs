//! Minimal X.509 DER reader for leaf certificates captured during TLS handshakes.

use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, Ipv6Addr};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TlsCert {
    pub host: String,
    pub issuer: String,
    pub subject: String,
    pub valid_from: String,
    pub valid_to: String,
    pub names: Vec<String>,
}

/// Parse a DER-encoded X.509 certificate, returning `None` on any malformed input.
pub fn parse_cert(der: &[u8]) -> Option<TlsCert> {
    let (tag, cert_seq, trailing) = read_tlv(der)?;
    if tag != 0x30 || !trailing.is_empty() {
        return None;
    }
    let (tag, tbs, _) = read_tlv(cert_seq)?;
    if tag != 0x30 {
        return None;
    }

    let (mut tag, mut val, mut rest) = read_tlv(tbs)?;
    if tag == 0xA0 {
        (tag, val, rest) = read_tlv(rest)?;
    }
    if tag != 0x02 {
        return None;
    }
    let _ = val;

    let (tag, _, rest) = read_tlv(rest)?;
    if tag != 0x30 {
        return None;
    }

    let (tag, issuer_bytes, rest) = read_tlv(rest)?;
    if tag != 0x30 {
        return None;
    }
    let (issuer_o, issuer_cn) = parse_name(issuer_bytes)?;
    let issuer = [issuer_o, issuer_cn]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ");

    let (tag, validity_bytes, rest) = read_tlv(rest)?;
    if tag != 0x30 {
        return None;
    }
    let (valid_from, valid_to) = parse_validity(validity_bytes)?;

    let (tag, subject_bytes, rest) = read_tlv(rest)?;
    if tag != 0x30 {
        return None;
    }
    let (_, subject_cn) = parse_name(subject_bytes)?;
    let subject = subject_cn.unwrap_or_default();

    let (tag, _, mut rest) = read_tlv(rest)?;
    if tag != 0x30 {
        return None;
    }

    let mut names = Vec::new();
    while !rest.is_empty() {
        let (tag, val, next) = read_tlv(rest)?;
        rest = next;
        if tag == 0xA3 {
            let (ext_tag, ext_seq, ext_rest) = read_tlv(val)?;
            if ext_tag != 0x30 || !ext_rest.is_empty() {
                return None;
            }
            names = parse_extensions(ext_seq)?;
        }
    }

    Some(TlsCert {
        host: String::new(),
        issuer,
        subject,
        valid_from,
        valid_to,
        names,
    })
}

fn read_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let &tag = input.first()?;
    if tag & 0x1f == 0x1f {
        return None;
    }
    let &len_byte = input.get(1)?;
    let (len, hdr) = if len_byte < 0x80 {
        (len_byte as usize, 2usize)
    } else {
        let n = (len_byte & 0x7f) as usize;
        if !(1..=4).contains(&n) {
            return None;
        }
        let len_bytes = input.get(2..2 + n)?;
        let mut len = 0usize;
        for &b in len_bytes {
            len = (len << 8) | (b as usize);
        }
        (len, 2 + n)
    };
    let end = hdr.checked_add(len)?;
    let val = input.get(hdr..end)?;
    let rest = input.get(end..)?;
    Some((tag, val, rest))
}

fn parse_name(mut input: &[u8]) -> Option<(Option<String>, Option<String>)> {
    const OID_CN: &[u8] = &[0x55, 0x04, 0x03];
    const OID_O: &[u8] = &[0x55, 0x04, 0x0A];
    let mut org = None;
    let mut cn = None;
    while !input.is_empty() {
        let (set_tag, mut rdn, rest) = read_tlv(input)?;
        input = rest;
        if set_tag != 0x31 {
            return None;
        }
        while !rdn.is_empty() {
            let (seq_tag, atv, rdn_rest) = read_tlv(rdn)?;
            rdn = rdn_rest;
            if seq_tag != 0x30 {
                return None;
            }
            let (oid_tag, oid, atv_rest) = read_tlv(atv)?;
            if oid_tag != 0x06 {
                return None;
            }
            let (val_tag, val, atv_end) = read_tlv(atv_rest)?;
            if !atv_end.is_empty() {
                return None;
            }
            if matches!(val_tag, 0x0C | 0x13 | 0x14 | 0x16) {
                let s = String::from_utf8_lossy(val).into_owned();
                if oid == OID_O && org.is_none() {
                    org = Some(s);
                } else if oid == OID_CN && cn.is_none() {
                    cn = Some(s);
                }
            }
        }
    }
    Some((org, cn))
}

fn parse_validity(input: &[u8]) -> Option<(String, String)> {
    let (t1, b1, rest) = read_tlv(input)?;
    let (t2, b2, end) = read_tlv(rest)?;
    if !end.is_empty() {
        return None;
    }
    Some((parse_time(t1, b1)?, parse_time(t2, b2)?))
}

fn parse_time(tag: u8, bytes: &[u8]) -> Option<String> {
    let (year, rest) = match tag {
        0x17 => {
            if bytes.len() != 13 || bytes[12] != b'Z' {
                return None;
            }
            let yy = parse_digits(&bytes[0..2])?;
            let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            (year, &bytes[2..12])
        }
        0x18 => {
            if bytes.len() != 15 || bytes[14] != b'Z' {
                return None;
            }
            let year = parse_digits(&bytes[0..4])?;
            (year, &bytes[4..14])
        }
        _ => return None,
    };
    let month = parse_digits(&rest[0..2])?;
    let day = parse_digits(&rest[2..4])?;
    let hour = parse_digits(&rest[4..6])?;
    let min = parse_digits(&rest[6..8])?;
    let sec = parse_digits(&rest[8..10])?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z"
    ))
}

fn parse_digits(b: &[u8]) -> Option<u32> {
    if !b.iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    std::str::from_utf8(b).ok()?.parse().ok()
}

fn parse_extensions(mut input: &[u8]) -> Option<Vec<String>> {
    const OID_SAN: &[u8] = &[0x55, 0x1D, 0x11];
    let mut names = Vec::new();
    while !input.is_empty() {
        let (seq_tag, ext, rest) = read_tlv(input)?;
        input = rest;
        if seq_tag != 0x30 {
            return None;
        }
        let (oid_tag, oid, ext_rest) = read_tlv(ext)?;
        if oid_tag != 0x06 {
            return None;
        }
        let (mut val_tag, mut val, mut ext_end) = read_tlv(ext_rest)?;
        if val_tag == 0x01 {
            (val_tag, val, ext_end) = read_tlv(ext_end)?;
        }
        if val_tag != 0x04 || !ext_end.is_empty() {
            return None;
        }
        if oid == OID_SAN {
            let (san_tag, mut san_seq, san_rest) = read_tlv(val)?;
            if san_tag != 0x30 || !san_rest.is_empty() {
                return None;
            }
            while !san_seq.is_empty() {
                let (gn_tag, gn_val, gn_rest) = read_tlv(san_seq)?;
                san_seq = gn_rest;
                match gn_tag {
                    0x82 => names.push(String::from_utf8_lossy(gn_val).into_owned()),
                    0x87 => match gn_val.len() {
                        4 => names.push(
                            Ipv4Addr::new(gn_val[0], gn_val[1], gn_val[2], gn_val[3]).to_string(),
                        ),
                        16 => {
                            let octets: [u8; 16] = gn_val.try_into().ok()?;
                            names.push(Ipv6Addr::from(octets).to_string());
                        }
                        _ => return None,
                    },
                    _ => {}
                }
            }
        }
    }
    Some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_expired_fixture_cert() {
        let der = include_bytes!("../tests/fixtures/tls/expired.crt.der");
        let cert = parse_cert(der).expect("expired.crt.der should parse");
        assert_eq!(cert.subject, "localhost");
        assert_eq!(cert.issuer, "localhost");
        assert_eq!(cert.valid_from, "2020-01-01T00:00:00Z");
        assert_eq!(cert.valid_to, "2020-02-01T00:00:00Z");
        assert_eq!(
            cert.names,
            vec!["localhost".to_string(), "127.0.0.1".to_string()]
        );
    }

    #[test]
    fn parses_selfsigned_fixture_cert() {
        let der = include_bytes!("../tests/fixtures/tls/selfsigned.crt.der");
        let cert = parse_cert(der).expect("selfsigned.crt.der should parse");
        assert_eq!(cert.valid_from, "2026-01-01T00:00:00Z");
        assert_eq!(cert.valid_to, "2036-01-01T00:00:00Z");
        assert!(!cert.subject.is_empty());
        assert!(!cert.issuer.is_empty());
    }

    #[test]
    fn rejects_truncated_and_garbage_input() {
        assert!(parse_cert(&[]).is_none());
        assert!(parse_cert(b"not a certificate at all").is_none());
        assert!(parse_cert(&[0x30, 0x80, 0x00, 0x00]).is_none());
        assert!(parse_cert(&[0x30, 0x85, 0x00, 0x00, 0x00, 0x00, 0x01]).is_none());

        let der = include_bytes!("../tests/fixtures/tls/expired.crt.der");
        for len in [1, 5, 20, der.len() / 2, der.len() - 1] {
            assert!(
                parse_cert(&der[..len]).is_none(),
                "truncated at {len} bytes should return None"
            );
        }
    }
}
