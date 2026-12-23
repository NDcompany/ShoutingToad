//! Per-run caching DNS resolver with system, custom UDP/TCP and DoH backends.

use hickory_resolver::config::{
    ConnectionConfig, LookupIpStrategy, NameServerConfig, ResolveHosts, ResolverConfig,
    ResolverOpts,
};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::net::{DnsError as WireError, NetError};
use hickory_resolver::proto::op::ResponseCode;
use hickory_resolver::{Hosts, TokioResolver};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde::Serialize;
use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use url::Url;

const CACHE_CAP: usize = 200_000;

/// DNS resolver configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DnsConfig {
    /// Custom DNS servers (`"1.1.1.1"`, `"2606:4700:4700::1111"` or `"127.0.0.1:5353"`).
    /// Empty uses the system resolver.
    pub servers: Vec<String>,
    /// DNS-over-HTTPS server URL (must start with `https://`), or empty to disable.
    pub doh: String,
}

/// Lookup and cache counters collected during a run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DnsStats {
    /// Total `resolve` calls seen by this resolver.
    pub lookups: u64,
    /// Lookups answered from the in-memory cache (positive or negative).
    pub cache_hits: u64,
    /// Upstream lookups that returned NXDOMAIN or no records.
    pub nxdomain: u64,
    /// Upstream lookups that failed with a temporary error (never cached).
    pub temporary: u64,
}

/// Kind of DNS lookup failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DnsErrorKind {
    /// The host does not exist (NXDOMAIN) or has no address records.
    Nxdomain,
    /// Temporary resolution error (timeout, SERVFAIL, refused, I/O).
    Temporary,
}

/// Typed DNS resolution error returned by [`CachingResolver`].
#[derive(Clone, Debug)]
pub struct DnsError {
    /// Classification of the DNS failure.
    pub kind: DnsErrorKind,
    /// Human-readable error message.
    pub msg: String,
}

impl fmt::Display for DnsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl Error for DnsError {}

#[derive(Default)]
struct Counters {
    lookups: AtomicU64,
    cache_hits: AtomicU64,
    nxdomain: AtomicU64,
    temporary: AtomicU64,
}

#[derive(Clone)]
enum Entry {
    Ips(Vec<SocketAddr>),
    Nxdomain(String),
}

#[derive(Clone)]
enum Backend {
    System,
    Hickory(Box<TokioResolver>),
}

struct Inner {
    backend: Backend,
    cache: Mutex<HashMap<String, Entry>>,
    counters: Counters,
}

/// Per-run caching DNS resolver implementing [`reqwest::dns::Resolve`].
#[derive(Clone)]
pub struct CachingResolver {
    inner: Arc<Inner>,
}

impl CachingResolver {
    /// Build a caching resolver for `cfg`.
    pub fn new(cfg: &DnsConfig) -> Result<Self, String> {
        Self::with_options(cfg, Duration::from_secs(5), 2)
    }

    fn with_options(cfg: &DnsConfig, timeout: Duration, attempts: usize) -> Result<Self, String> {
        let doh = cfg.doh.trim();
        let has_servers = !cfg.servers.is_empty();
        let has_doh = !doh.is_empty();
        let backend = if has_servers || has_doh {
            let group = build_name_server_group(cfg)?;
            Backend::Hickory(Box::new(build_hickory(group, timeout, attempts)?))
        } else {
            Backend::System
        };

        Ok(Self {
            inner: Arc::new(Inner {
                backend,
                cache: Mutex::new(HashMap::new()),
                counters: Counters::default(),
            }),
        })
    }

    /// Return a snapshot of lookup and cache statistics so far.
    pub fn stats(&self) -> DnsStats {
        let c = &self.inner.counters;
        DnsStats {
            lookups: c.lookups.load(Ordering::Relaxed),
            cache_hits: c.cache_hits.load(Ordering::Relaxed),
            nxdomain: c.nxdomain.load(Ordering::Relaxed),
            temporary: c.temporary.load(Ordering::Relaxed),
        }
    }
}

impl Inner {
    async fn lookup_uncached(&self, host: &str) -> Result<Vec<SocketAddr>, DnsError> {
        match &self.backend {
            Backend::System => {
                let owned = host.to_string();
                let res = tokio::task::spawn_blocking(move || {
                    (owned.as_str(), 0u16)
                        .to_socket_addrs()
                        .map(|it| it.collect::<Vec<SocketAddr>>())
                })
                .await;
                match res {
                    Err(e) => Err(DnsError {
                        kind: DnsErrorKind::Temporary,
                        msg: format!("DNS lookup task failed: {e}"),
                    }),
                    Ok(Err(e)) => {
                        // Out of file handles, the system calls the host unknown or reports a stray
                        // "Invalid argument": never take that for a dead domain.
                        if let Err(limit) = crate::net::spare_file_handles() {
                            return Err(DnsError {
                                kind: DnsErrorKind::Temporary,
                                msg: format!("DNS lookup not possible: {limit}"),
                            });
                        }
                        let msg = e.to_string();
                        let kind = classify_known_dns_text(&msg.to_ascii_lowercase());
                        Err(DnsError { kind, msg })
                    }
                    Ok(Ok(addrs)) if addrs.is_empty() => Err(DnsError {
                        kind: DnsErrorKind::Nxdomain,
                        msg: format!("no addresses found for {host}"),
                    }),
                    Ok(Ok(addrs)) => Ok(addrs),
                }
            }
            Backend::Hickory(resolver) => match resolver.lookup_ip(host).await {
                Ok(lookup) => {
                    let addrs: Vec<SocketAddr> =
                        lookup.iter().map(|ip| SocketAddr::new(ip, 0)).collect();
                    if addrs.is_empty() {
                        Err(DnsError {
                            kind: DnsErrorKind::Nxdomain,
                            msg: format!("no addresses found for {host}"),
                        })
                    } else {
                        Ok(addrs)
                    }
                }
                Err(e) => {
                    let is_nx = matches!(
                        &e,
                        NetError::Dns(WireError::NoRecordsFound(n))
                            if matches!(n.response_code, ResponseCode::NXDomain | ResponseCode::NoError)
                    );
                    let kind = if is_nx {
                        DnsErrorKind::Nxdomain
                    } else {
                        DnsErrorKind::Temporary
                    };
                    Err(DnsError {
                        kind,
                        msg: e.to_string(),
                    })
                }
            },
        }
    }

    async fn resolve_host(&self, host: &str) -> Result<Vec<SocketAddr>, DnsError> {
        self.counters.lookups.fetch_add(1, Ordering::Relaxed);
        let key = host.to_ascii_lowercase();
        if let Some(entry) = self.cache.lock().unwrap().get(&key).cloned() {
            self.counters.cache_hits.fetch_add(1, Ordering::Relaxed);
            return match entry {
                Entry::Ips(ips) => Ok(ips),
                Entry::Nxdomain(msg) => Err(DnsError {
                    kind: DnsErrorKind::Nxdomain,
                    msg,
                }),
            };
        }

        match self.lookup_uncached(host).await {
            Ok(ips) => {
                let mut map = self.cache.lock().unwrap();
                if map.len() < CACHE_CAP {
                    map.entry(key).or_insert_with(|| Entry::Ips(ips.clone()));
                }
                Ok(ips)
            }
            Err(err) => {
                match err.kind {
                    DnsErrorKind::Nxdomain => {
                        self.counters.nxdomain.fetch_add(1, Ordering::Relaxed);
                        let mut map = self.cache.lock().unwrap();
                        if map.len() < CACHE_CAP {
                            map.entry(key)
                                .or_insert_with(|| Entry::Nxdomain(err.msg.clone()));
                        }
                    }
                    DnsErrorKind::Temporary => {
                        self.counters.temporary.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(err)
            }
        }
    }
}

impl Resolve for CachingResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let inner = Arc::clone(&self.inner);
        let host = name.as_str().to_string();
        Box::pin(async move {
            let ips = inner
                .resolve_host(&host)
                .await
                .map_err(|e| -> Box<dyn Error + Send + Sync> { Box::new(e) })?;
            Ok(Box::new(ips.into_iter()) as Addrs)
        })
    }
}

fn build_hickory(
    group: Vec<NameServerConfig>,
    timeout: Duration,
    attempts: usize,
) -> Result<TokioResolver, String> {
    let config = ResolverConfig::from_parts(None, Vec::new(), group);
    let mut opts = ResolverOpts::default();
    opts.ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
    opts.use_hosts_file = ResolveHosts::Never;
    opts.try_tcp_on_error = true;
    opts.cache_size = 0;
    opts.timeout = timeout;
    opts.attempts = attempts;

    let mut hosts = Hosts::default();
    let _ = hosts.read_hosts_conf("127.0.0.1 localhost\n::1 localhost\n".as_bytes());

    let mut resolver = TokioResolver::builder_with_config(config, TokioRuntimeProvider::default())
        .with_options(opts)
        .build()
        .map_err(|e| format!("could not set up the DNS resolver: {e}"))?;
    resolver.set_hosts(Arc::new(hosts));
    Ok(resolver)
}

/// One name server reached over UDP, then TCP, on the port given.
pub(crate) fn udp_and_tcp(addr: SocketAddr) -> NameServerConfig {
    let mut connections = vec![ConnectionConfig::udp(), ConnectionConfig::tcp()];
    for c in &mut connections {
        c.port = addr.port();
    }
    NameServerConfig::new(addr.ip(), true, connections)
}

pub(crate) fn build_name_server_group(cfg: &DnsConfig) -> Result<Vec<NameServerConfig>, String> {
    let doh = cfg.doh.trim();
    let has_servers = !cfg.servers.is_empty();
    let has_doh = !doh.is_empty();
    if has_servers && has_doh {
        return Err("--dns and --doh cannot be used together".into());
    }
    if has_servers {
        return cfg
            .servers
            .iter()
            .map(|raw| parse_server_addr(raw).map(udp_and_tcp))
            .collect();
    }
    if has_doh {
        validate_doh_url(doh)?;
        let parsed = Url::parse(doh).map_err(|e| format!("invalid --doh URL '{doh}': {e}"))?;
        let raw_host = parsed
            .host_str()
            .ok_or_else(|| format!("--doh URL '{doh}' has no host"))?;
        let host = raw_host.trim_start_matches('[').trim_end_matches(']');
        let port = parsed.port().unwrap_or(443);
        let addrs: Vec<SocketAddr> = (host, port)
            .to_socket_addrs()
            .map_err(|e| format!("could not resolve --doh host '{host}': {e}"))?
            .collect();
        if addrs.is_empty() {
            return Err(format!(
                "could not resolve --doh host '{host}': no addresses returned"
            ));
        }
        let path = parsed.path();
        let endpoint = if path == "/" && !doh[8..].contains('/') {
            "/dns-query".to_string()
        } else if let Some(q) = parsed.query() {
            format!("{path}?{q}")
        } else {
            path.to_string()
        };
        let mut https = ConnectionConfig::https(host.into(), Some(endpoint.into()));
        https.port = port;
        return Ok(addrs
            .into_iter()
            .map(|a| NameServerConfig::new(a.ip(), true, vec![https.clone()]))
            .collect());
    }
    Ok(Vec::new())
}

fn parse_server_addr(raw: &str) -> Result<SocketAddr, String> {
    let s = raw.trim();
    if let Ok(addr) = s.parse::<SocketAddr>() {
        return Ok(addr);
    }
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, 53));
    }
    Err(format!(
        "invalid DNS server '{raw}': expected IPv4, IPv6 or ip:port"
    ))
}

pub(crate) fn parse_server_list(raw: &str) -> Result<Vec<String>, String> {
    if raw.trim().is_empty() {
        return Err(format!(
            "invalid DNS server '{raw}': expected IPv4, IPv6 or ip:port"
        ));
    }
    let mut out = Vec::new();
    for item in raw.split(',') {
        let trimmed = item.trim();
        parse_server_addr(trimmed)?;
        out.push(trimmed.to_string());
    }
    Ok(out)
}

pub(crate) fn validate_doh_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("https://") {
        return Err(format!("--doh URL must start with https:// (got '{raw}')"));
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("invalid --doh URL '{raw}': {e}"))?;
    if parsed.host_str().is_none_or(|h| h.is_empty()) {
        return Err(format!("--doh URL '{raw}' has no host"));
    }
    Ok(())
}

/// Classify a lower-cased error chain string when it indicates a DNS lookup failure.
pub(crate) fn classify_dns_text(lower: &str) -> Option<DnsErrorKind> {
    let is_dns = lower.contains("dns error")
        || lower.contains("failed to lookup address")
        || lower.contains("os error 11001")
        || lower.contains("os error 11002")
        || lower.contains("os error 11004");
    if !is_dns {
        return None;
    }
    Some(classify_known_dns_text(lower))
}

fn classify_known_dns_text(lower: &str) -> DnsErrorKind {
    if lower.contains("temporary failure")
        || lower.contains("try again")
        || lower.contains("os error 11002")
    {
        DnsErrorKind::Temporary
    } else if lower.contains("name or service not known")
        || lower.contains("no such host is known")
        || lower.contains("nodename nor servname")
        || lower.contains("no address associated with hostname")
        || lower.contains("os error 11001")
        || lower.contains("os error 11004")
    {
        DnsErrorKind::Nxdomain
    } else {
        DnsErrorKind::Temporary
    }
}

#[cfg(test)]
pub(crate) mod test_dns {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    pub(crate) enum TestRecord {
        A(Ipv4Addr),
        Aaaa(Ipv6Addr),
        Cname(String),
        Ns(String),
        Mx(u16, String),
    }

    pub(crate) enum TestReply {
        Drop,
        Nxdomain,
        Records(Vec<TestRecord>),
    }

    pub(crate) struct TestDnsServer {
        pub(crate) addr: SocketAddr,
        pub(crate) queries: Arc<AtomicUsize>,
        pub(crate) drop_all: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl TestDnsServer {
        pub(crate) fn start() -> Self {
            Self::start_with(|name, qtype| {
                if name.starts_with("nx.") {
                    TestReply::Nxdomain
                } else if qtype == 1 {
                    TestReply::Records(vec![TestRecord::A(Ipv4Addr::new(127, 0, 0, 1))])
                } else {
                    TestReply::Records(Vec::new())
                }
            })
        }

        pub(crate) fn start_with<F>(handler: F) -> Self
        where
            F: Fn(&str, u16) -> TestReply + Send + Sync + 'static,
        {
            let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            let addr = sock.local_addr().unwrap();
            sock.set_read_timeout(Some(Duration::from_millis(50)))
                .unwrap();
            let queries = Arc::new(AtomicUsize::new(0));
            let drop_all = Arc::new(AtomicBool::new(false));
            let stop = Arc::new(AtomicBool::new(false));

            let q = Arc::clone(&queries);
            let d = Arc::clone(&drop_all);
            let s = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                let mut buf = [0u8; 512];
                while !s.load(Ordering::Relaxed) {
                    let (len, peer) = match sock.recv_from(&mut buf) {
                        Ok(r) => r,
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    };
                    q.fetch_add(1, Ordering::Relaxed);
                    if d.load(Ordering::Relaxed) {
                        continue;
                    }
                    let pkt = &buf[..len];
                    if let Some((name, qtype, q_end)) = parse_qname_and_type(pkt) {
                        let reply = handler(&name, qtype);
                        if let Some(resp) = build_response(pkt, q_end, reply) {
                            let _ = sock.send_to(&resp, peer);
                        }
                    }
                }
            });
            Self {
                addr,
                queries,
                drop_all,
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for TestDnsServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn parse_qname_and_type(pkt: &[u8]) -> Option<(String, u16, usize)> {
        if pkt.len() < 12 {
            return None;
        }
        let mut pos = 12usize;
        let mut labels = Vec::new();
        loop {
            let len = *pkt.get(pos)? as usize;
            pos += 1;
            if len == 0 {
                break;
            }
            if len & 0xC0 != 0 || pos + len > pkt.len() {
                return None;
            }
            let label = std::str::from_utf8(&pkt[pos..pos + len]).ok()?;
            labels.push(label.to_ascii_lowercase());
            pos += len;
        }
        if pos + 4 > pkt.len() {
            return None;
        }
        let qtype = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        Some((labels.join("."), qtype, pos + 4))
    }

    fn encode_name(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for label in name.trim_end_matches('.').split('.') {
            if label.is_empty() {
                continue;
            }
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        out
    }

    fn build_response(pkt: &[u8], q_end: usize, reply: TestReply) -> Option<Vec<u8>> {
        let (is_nx, records) = match reply {
            TestReply::Drop => return None,
            TestReply::Nxdomain => (true, Vec::new()),
            TestReply::Records(r) => (false, r),
        };
        let mut out = Vec::with_capacity(q_end + 64);
        out.extend_from_slice(&pkt[0..2]);
        out.push(0x84 | (pkt[2] & 0x79));
        out.push(if is_nx { 0x83 } else { 0x80 });
        out.extend_from_slice(&[0, 1]);
        out.extend_from_slice(&(records.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&pkt[12..q_end]);
        for rec in records {
            out.extend_from_slice(&[0xC0, 0x0C]);
            let (rtype, rdata): (u16, Vec<u8>) = match rec {
                TestRecord::A(ip) => (1, ip.octets().to_vec()),
                TestRecord::Aaaa(ip) => (28, ip.octets().to_vec()),
                TestRecord::Cname(target) => (5, encode_name(&target)),
                TestRecord::Ns(ns) => (2, encode_name(&ns)),
                TestRecord::Mx(pref, ex) => {
                    let mut d = pref.to_be_bytes().to_vec();
                    d.extend_from_slice(&encode_name(&ex));
                    (15, d)
                }
            };
            out.extend_from_slice(&rtype.to_be_bytes());
            out.extend_from_slice(&1u16.to_be_bytes());
            out.extend_from_slice(&60u32.to_be_bytes());
            out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
            out.extend_from_slice(&rdata);
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::test_dns::TestDnsServer;
    use super::*;
    use std::str::FromStr;

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    #[test]
    fn custom_server_resolves() {
        let srv = TestDnsServer::start();
        let resolver = CachingResolver::new(&DnsConfig {
            servers: vec![srv.addr.to_string()],
            doh: String::new(),
        })
        .unwrap();

        let addrs: Vec<SocketAddr> = block_on(resolver.resolve(Name::from_str("a.test").unwrap()))
            .unwrap()
            .collect();
        assert!(
            addrs.contains(&SocketAddr::from(([127, 0, 0, 1], 0))),
            "{addrs:?}"
        );
    }

    #[test]
    fn nxdomain_is_typed_and_cached() {
        let srv = TestDnsServer::start();
        let resolver = CachingResolver::new(&DnsConfig {
            servers: vec![srv.addr.to_string()],
            doh: String::new(),
        })
        .unwrap();

        let err1 = block_on(resolver.inner.resolve_host("nx.test")).unwrap_err();
        assert_eq!(err1.kind, DnsErrorKind::Nxdomain);
        let q1 = srv.queries.load(Ordering::Relaxed);
        assert!(q1 >= 1);

        let err2 = block_on(resolver.inner.resolve_host("NX.test")).unwrap_err();
        assert_eq!(err2.kind, DnsErrorKind::Nxdomain);
        assert_eq!(srv.queries.load(Ordering::Relaxed), q1);
        assert_eq!(resolver.stats().nxdomain, 1);
        assert_eq!(resolver.stats().cache_hits, 1);
    }

    #[test]
    fn temporary_is_not_cached() {
        let srv = TestDnsServer::start();
        srv.drop_all.store(true, Ordering::Relaxed);
        let resolver = CachingResolver::with_options(
            &DnsConfig {
                servers: vec![srv.addr.to_string()],
                doh: String::new(),
            },
            Duration::from_millis(120),
            1,
        )
        .unwrap();

        let err = block_on(resolver.inner.resolve_host("temp.test")).unwrap_err();
        assert_eq!(err.kind, DnsErrorKind::Temporary);

        srv.drop_all.store(false, Ordering::Relaxed);
        let addrs = block_on(resolver.inner.resolve_host("temp.test")).unwrap();
        assert!(addrs.contains(&SocketAddr::from(([127, 0, 0, 1], 0))));
        assert_eq!(resolver.stats().temporary, 1);
    }

    #[test]
    fn cache_hits_counted() {
        let srv = TestDnsServer::start();
        let resolver = CachingResolver::new(&DnsConfig {
            servers: vec![srv.addr.to_string()],
            doh: String::new(),
        })
        .unwrap();

        for _ in 0..3 {
            let addrs = block_on(resolver.inner.resolve_host("cached.test")).unwrap();
            assert!(!addrs.is_empty());
        }
        let stats = resolver.stats();
        assert_eq!(stats.lookups, 3);
        assert_eq!(stats.cache_hits, 2);
        assert_eq!(stats.nxdomain, 0);
        assert_eq!(stats.temporary, 0);
    }

    #[test]
    fn servers_and_doh_conflict() {
        let err = CachingResolver::new(&DnsConfig {
            servers: vec!["1.1.1.1".into()],
            doh: "https://1.1.1.1/dns-query".into(),
        })
        .err()
        .unwrap();
        assert!(err.contains("--dns") && err.contains("--doh"), "{err}");
    }

    #[test]
    fn bad_server_item_is_rejected() {
        let err = CachingResolver::new(&DnsConfig {
            servers: vec!["1.1.1.1".into(), "bad-dns-host".into()],
            doh: String::new(),
        })
        .err()
        .unwrap();
        assert!(err.contains("bad-dns-host"), "{err}");
    }

    #[test]
    fn doh_needs_https() {
        let err = CachingResolver::new(&DnsConfig {
            servers: Vec::new(),
            doh: "http://1.1.1.1/dns-query".into(),
        })
        .err()
        .unwrap();
        assert!(err.contains("https://"), "{err}");
    }
}
