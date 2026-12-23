//! Machine-readable classification of failed fetches and HTTP errors.

use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fmt;
use std::io::ErrorKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    DnsNxdomain,
    DnsTemporary,
    LocalIo,
    ConnectRefused,
    Timeout,
    RemoteReset,
    TlsExpired,
    TlsNameMismatch,
    TlsUntrustedIssuer,
    TlsHandshake,
    RateLimited,
    BotCheck,
    Http,
    Other,
}

impl ErrorClass {
    pub fn label(self) -> &'static str {
        match self {
            ErrorClass::DnsNxdomain => "dns_nxdomain",
            ErrorClass::DnsTemporary => "dns_temporary",
            ErrorClass::LocalIo => "local_io",
            ErrorClass::ConnectRefused => "connect_refused",
            ErrorClass::Timeout => "timeout",
            ErrorClass::RemoteReset => "remote_reset",
            ErrorClass::TlsExpired => "tls_expired",
            ErrorClass::TlsNameMismatch => "tls_name_mismatch",
            ErrorClass::TlsUntrustedIssuer => "tls_untrusted_issuer",
            ErrorClass::TlsHandshake => "tls_handshake",
            ErrorClass::RateLimited => "rate_limited",
            ErrorClass::BotCheck => "bot_check",
            ErrorClass::Http => "http",
            ErrorClass::Other => "other",
        }
    }

    pub fn is_local(self) -> bool {
        matches!(self, ErrorClass::DnsTemporary | ErrorClass::LocalIo)
    }
}

#[derive(Clone, Debug)]
pub struct FetchError {
    pub msg: String,
    pub class: ErrorClass,
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

pub fn classify(e: &reqwest::Error) -> ErrorClass {
    if e.is_timeout() {
        ErrorClass::Timeout
    } else {
        classify_chain(e)
    }
}

pub fn classify_chain(e: &(dyn Error + 'static)) -> ErrorClass {
    if let Some(c) = visit_error(e, &mut classify_typed) {
        return c;
    }
    if says_slow_down(e) {
        return ErrorClass::RateLimited;
    }
    if let Some(c) = classify_dns_chain(e) {
        return c;
    }
    ErrorClass::Other
}

fn visit_error<T>(
    e: &(dyn Error + 'static),
    f: &mut impl FnMut(&(dyn Error + 'static)) -> Option<T>,
) -> Option<T> {
    let mut cur: Option<&(dyn Error + 'static)> = Some(e);
    while let Some(err) = cur {
        if let Some(res) = visit_io_refs(err, f) {
            return Some(res);
        }
        cur = err.source();
    }
    None
}

fn visit_io_refs<T>(
    err: &(dyn Error + 'static),
    f: &mut impl FnMut(&(dyn Error + 'static)) -> Option<T>,
) -> Option<T> {
    if let Some(res) = f(err) {
        return Some(res);
    }
    if let Some(io) = err.downcast_ref::<std::io::Error>() {
        if let Some(inner) = io.get_ref() {
            return visit_io_refs(inner, f);
        }
    }
    None
}

fn classify_typed(err: &(dyn Error + 'static)) -> Option<ErrorClass> {
    if let Some(dns) = err.downcast_ref::<crate::dns::DnsError>() {
        return Some(match dns.kind {
            crate::dns::DnsErrorKind::Nxdomain => ErrorClass::DnsNxdomain,
            crate::dns::DnsErrorKind::Temporary => ErrorClass::DnsTemporary,
        });
    }
    if let Some(tls) = err.downcast_ref::<rustls::Error>() {
        return Some(classify_rustls(tls));
    }
    if let Some(io) = err.downcast_ref::<std::io::Error>() {
        return classify_io(io);
    }
    None
}

fn classify_rustls(tls: &rustls::Error) -> ErrorClass {
    use rustls::CertificateError;
    match tls {
        rustls::Error::InvalidCertificate(c) => match c {
            CertificateError::Expired
            | CertificateError::ExpiredContext { .. }
            | CertificateError::NotValidYet
            | CertificateError::NotValidYetContext { .. } => ErrorClass::TlsExpired,
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
                ErrorClass::TlsNameMismatch
            }
            CertificateError::UnknownIssuer
            | CertificateError::BadSignature
            | CertificateError::UnknownRevocationStatus
            | CertificateError::Revoked => ErrorClass::TlsUntrustedIssuer,
            CertificateError::Other(o) if format!("{o:?}").contains("CaUsedAsEndEntity") => {
                ErrorClass::TlsUntrustedIssuer
            }
            _ => ErrorClass::TlsHandshake,
        },
        _ => ErrorClass::TlsHandshake,
    }
}

fn classify_io(io: &std::io::Error) -> Option<ErrorClass> {
    match io.kind() {
        ErrorKind::ConnectionRefused => return Some(ErrorClass::ConnectRefused),
        ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::UnexpectedEof
        | ErrorKind::BrokenPipe => return Some(ErrorClass::RemoteReset),
        ErrorKind::TimedOut => return Some(ErrorClass::Timeout),
        ErrorKind::InvalidInput
        | ErrorKind::AddrNotAvailable
        | ErrorKind::AddrInUse
        | ErrorKind::NetworkDown
        | ErrorKind::NetworkUnreachable
        | ErrorKind::OutOfMemory => return Some(ErrorClass::LocalIo),
        _ => {}
    }
    if matches!(io.raw_os_error(), Some(24 | 105 | 10024 | 10055)) {
        return Some(ErrorClass::LocalIo);
    }
    None
}

/// Raise this process's own open-file limit as far as the system allows, up to 10,240: a list
/// crawl holds a connection per recent host, and the usual limit is 1,024 (256 on macOS).
pub fn raise_open_file_limit() {
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: both calls only read or write the struct passed in. A failure keeps the old limit.
        unsafe {
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
                let want = limit.rlim_max.min(10_240);
                if limit.rlim_cur < want {
                    limit.rlim_cur = want;
                    libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
                }
            }
        }
    }
}

/// An error when fewer than five more files can be opened, which is what a name lookup needs.
pub(crate) fn spare_file_handles() -> std::io::Result<()> {
    let probes: std::io::Result<Vec<_>> = (0..5)
        .map(|_| std::net::UdpSocket::bind("127.0.0.1:0"))
        .collect();
    probes.map(drop)
}

/// HTTP/2 ENHANCE_YOUR_CALM: the server drops the connection because we ask too much of it.
// ponytail: h2 is not a direct dependency, so this reads its message, not its type.
fn says_slow_down(e: &(dyn Error + 'static)) -> bool {
    visit_error(e, &mut |err| {
        err.to_string()
            .contains("excessive load generating behavior")
            .then_some(())
    })
    .is_some()
}

fn classify_dns_chain(e: &(dyn Error + 'static)) -> Option<ErrorClass> {
    let mut combined = String::new();
    visit_error(e, &mut |err| {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&err.to_string().to_ascii_lowercase());
        None::<()>
    });
    crate::dns::classify_dns_text(&combined).map(|kind| match kind {
        crate::dns::DnsErrorKind::Nxdomain => ErrorClass::DnsNxdomain,
        crate::dns::DnsErrorKind::Temporary => ErrorClass::DnsTemporary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_rustls_errors_inside_io_error() {
        for (cert_err, expected) in [
            (rustls::CertificateError::Expired, ErrorClass::TlsExpired),
            (
                rustls::CertificateError::NotValidForName,
                ErrorClass::TlsNameMismatch,
            ),
            (
                rustls::CertificateError::UnknownIssuer,
                ErrorClass::TlsUntrustedIssuer,
            ),
        ] {
            let io = std::io::Error::new(
                ErrorKind::InvalidData,
                rustls::Error::InvalidCertificate(cert_err),
            );
            assert_eq!(classify_chain(&io), expected);
        }
    }

    #[test]
    fn classifies_io_errors() {
        let refused = std::io::Error::from(ErrorKind::ConnectionRefused);
        assert_eq!(classify_chain(&refused), ErrorClass::ConnectRefused);

        let invalid = std::io::Error::from(ErrorKind::InvalidInput);
        assert_eq!(classify_chain(&invalid), ErrorClass::LocalIo);
    }

    #[test]
    fn http2_calm_is_rate_limiting() {
        let calm = std::io::Error::other(
            "http2 error: connection error received: detected excessive load generating behavior",
        );
        assert_eq!(classify_chain(&calm), ErrorClass::RateLimited);
    }

    #[test]
    fn classifies_dns_text_errors() {
        let temp = std::io::Error::other(
            "failed to lookup address information: Temporary failure in name resolution",
        );
        assert_eq!(classify_chain(&temp), ErrorClass::DnsTemporary);

        let nx = std::io::Error::other(
            "failed to lookup address information: Name or service not known",
        );
        assert_eq!(classify_chain(&nx), ErrorClass::DnsNxdomain);

        let win_nx = std::io::Error::other("No such host is known. (os error 11001)");
        assert_eq!(classify_chain(&win_nx), ErrorClass::DnsNxdomain);
    }

    #[test]
    fn dns_error_is_classified() {
        #[derive(Debug)]
        struct ReqwestLike(Box<dyn Error + Send + Sync>);
        impl fmt::Display for ReqwestLike {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("error trying to connect")
            }
        }
        impl Error for ReqwestLike {
            fn source(&self) -> Option<&(dyn Error + 'static)> {
                Some(&*self.0)
            }
        }

        let nx = ReqwestLike(Box::new(crate::dns::DnsError {
            kind: crate::dns::DnsErrorKind::Nxdomain,
            msg: "no such domain".into(),
        }));
        assert_eq!(classify_chain(&nx), ErrorClass::DnsNxdomain);

        let temp = ReqwestLike(Box::new(crate::dns::DnsError {
            kind: crate::dns::DnsErrorKind::Temporary,
            msg: "timed out".into(),
        }));
        assert_eq!(classify_chain(&temp), ErrorClass::DnsTemporary);
    }
}
