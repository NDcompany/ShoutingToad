//! Per-host DNS record lookup (`A`, `AAAA`, `CNAME` chain, `NS`, `MX`) and hosting inference.

use crate::dns::{build_name_server_group, udp_and_tcp, DnsConfig};
use hickory_resolver::config::{LookupIpStrategy, ResolveHosts, ResolverConfig, ResolverOpts};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::net::NetError;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use hickory_resolver::system_conf::read_system_conf;
use hickory_resolver::{Hosts, TokioResolver};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::str::FromStr;
use std::sync::{Arc, Mutex, Once};
use std::thread;
use std::time::Duration;

const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ATTEMPTS: usize = 1;
const MAX_THREADS: usize = 8;
const MAX_CNAME_HOPS: usize = 8;
const MAX_NS_TRIES: usize = 4;

/// Per-host DNS records and inferred CDN or hosting provider.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DnsInfo {
    /// Host key as written in `hosts.csv` (lowercase host, plus `:port` when present).
    pub host: String,
    /// IPv4 addresses returned by `A` lookups.
    pub a: Vec<String>,
    /// IPv6 addresses returned by `AAAA` lookups.
    pub aaaa: Vec<String>,
    /// CNAME targets followed from the host (up to 8 hops, stopping on loops).
    pub cname_chain: Vec<String>,
    /// Authoritative name servers found on the registrable domain.
    pub ns: Vec<String>,
    /// Mail exchangers found on the registrable domain (`"<pref> <host>"`).
    pub mx: Vec<String>,
    /// Best-effort CDN or hosting provider name, or empty when unknown.
    pub hosting_guess: String,
    /// Error summary when DNS lookups failed, or empty on success.
    pub error: String,
}

/// Look up `A`, `AAAA`, `CNAME` chain, `NS`, and `MX` records for each unique host, sorted by host.
pub fn lookup_hosts(hosts: &[String], cfg: &DnsConfig) -> Vec<DnsInfo> {
    lookup_hosts_with_timeout(hosts, cfg, QUERY_TIMEOUT)
}

pub(crate) fn lookup_hosts_with_timeout(
    hosts: &[String],
    cfg: &DnsConfig,
    timeout: Duration,
) -> Vec<DnsInfo> {
    let unique: Vec<String> = hosts
        .iter()
        .map(|h| h.trim())
        .filter(|h| !h.is_empty())
        .map(|h| h.to_string())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unique.is_empty() {
        return Vec::new();
    }

    let (config, opts) = match build_resolver_parts(cfg, timeout) {
        Ok(parts) => parts,
        Err(err) => {
            return unique
                .into_iter()
                .map(|host| DnsInfo {
                    host,
                    error: err.clone(),
                    ..Default::default()
                })
                .collect();
        }
    };

    let workers = unique.len().min(MAX_THREADS);
    let queue = Mutex::new(VecDeque::from(unique));
    let results = Mutex::new(Vec::new());

    thread::scope(|s| {
        for _ in 0..workers {
            let queue = &queue;
            let results = &results;
            let config = &config;
            let opts = &opts;
            s.spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                let built = TokioResolver::builder_with_config(
                    config.clone(),
                    TokioRuntimeProvider::default(),
                )
                .with_options(opts.clone())
                .build();
                let mut resolver = match built {
                    Ok(r) => r,
                    Err(e) => {
                        let left = std::mem::take(&mut *queue.lock().unwrap());
                        results
                            .lock()
                            .unwrap()
                            .extend(left.into_iter().map(|host| DnsInfo {
                                host,
                                error: format!("could not set up the DNS resolver: {e}"),
                                ..Default::default()
                            }));
                        return;
                    }
                };
                resolver.set_hosts(Arc::new(Hosts::default()));

                let mut local = Vec::new();
                loop {
                    let host = {
                        let mut q = queue.lock().unwrap();
                        q.pop_front()
                    };
                    let Some(host) = host else {
                        break;
                    };
                    local.push(rt.block_on(lookup_one(&resolver, &host)));
                }
                results.lock().unwrap().extend(local);
            });
        }
    });

    let mut out = results.into_inner().unwrap();
    out.sort_by(|a, b| a.host.cmp(&b.host));
    out
}

struct Rule {
    pattern: &'static str,
    provider: &'static str,
}

const HOST_RULES: &[Rule] = &[
    Rule {
        pattern: "cloudflare.com",
        provider: "Cloudflare",
    },
    Rule {
        pattern: "cloudflare.net",
        provider: "Cloudflare",
    },
    Rule {
        pattern: "myshopify.com",
        provider: "Shopify",
    },
    Rule {
        pattern: "wixdns.net",
        provider: "Wix",
    },
    Rule {
        pattern: "wix.com",
        provider: "Wix",
    },
    Rule {
        pattern: "squarespace.com",
        provider: "Squarespace",
    },
    Rule {
        pattern: "wordpress.com",
        provider: "WordPress.com",
    },
    Rule {
        pattern: "wpengine.com",
        provider: "WP Engine",
    },
    Rule {
        pattern: "kinsta.cloud",
        provider: "Kinsta",
    },
    Rule {
        pattern: "pantheonsite.io",
        provider: "Pantheon",
    },
    Rule {
        pattern: "netlify.app",
        provider: "Netlify",
    },
    Rule {
        pattern: "vercel-dns.com",
        provider: "Vercel",
    },
    Rule {
        pattern: "vercel.app",
        provider: "Vercel",
    },
    Rule {
        pattern: "github.io",
        provider: "GitHub Pages",
    },
    Rule {
        pattern: "herokudns.com",
        provider: "Heroku",
    },
    Rule {
        pattern: "azurewebsites.net",
        provider: "Azure",
    },
    Rule {
        pattern: "cloudfront.net",
        provider: "CloudFront",
    },
    Rule {
        pattern: "fastly.net",
        provider: "Fastly",
    },
    Rule {
        pattern: "akamai",
        provider: "Akamai",
    },
    Rule {
        pattern: "awsdns",
        provider: "AWS Route 53",
    },
    Rule {
        pattern: "googledomains",
        provider: "Google Domains",
    },
    Rule {
        pattern: "domaincontrol.com",
        provider: "GoDaddy",
    },
    Rule {
        pattern: "hostinger",
        provider: "Hostinger",
    },
    Rule {
        pattern: "one.com",
        provider: "One.com",
    },
    Rule {
        pattern: "transip",
        provider: "TransIP",
    },
    Rule {
        pattern: "antagonist",
        provider: "Antagonist",
    },
];

const HEADER_RULES: &[Rule] = &[
    Rule {
        pattern: "cloudflare",
        provider: "Cloudflare",
    },
    Rule {
        pattern: "cf-ray",
        provider: "Cloudflare",
    },
    Rule {
        pattern: "cloudfront",
        provider: "CloudFront",
    },
    Rule {
        pattern: "fastly",
        provider: "Fastly",
    },
    Rule {
        pattern: "akamai",
        provider: "Akamai",
    },
    Rule {
        pattern: "vercel",
        provider: "Vercel",
    },
    Rule {
        pattern: "netlify",
        provider: "Netlify",
    },
    Rule {
        pattern: "github",
        provider: "GitHub Pages",
    },
    Rule {
        pattern: "shopify",
        provider: "Shopify",
    },
    Rule {
        pattern: "squarespace",
        provider: "Squarespace",
    },
    Rule {
        pattern: "wix",
        provider: "Wix",
    },
    Rule {
        pattern: "wpengine",
        provider: "WP Engine",
    },
    Rule {
        pattern: "wp engine",
        provider: "WP Engine",
    },
    Rule {
        pattern: "kinsta",
        provider: "Kinsta",
    },
    Rule {
        pattern: "pantheon",
        provider: "Pantheon",
    },
    Rule {
        pattern: "heroku",
        provider: "Heroku",
    },
    Rule {
        pattern: "azure",
        provider: "Azure",
    },
    Rule {
        pattern: "bunnycdn",
        provider: "BunnyCDN",
    },
];

/// Infer a hosting or CDN provider name from DNS records and `Server`/`Via` headers.
pub fn hosting_guess(
    cname_chain: &[String],
    ns: &[String],
    _a: &[String],
    server_header: &str,
    via_header: &str,
) -> String {
    if let Some(provider) = match_host_list(cname_chain) {
        return provider.to_string();
    }
    if let Some(provider) = match_host_list(ns) {
        return provider.to_string();
    }
    let server = server_header.to_ascii_lowercase();
    let via = via_header.to_ascii_lowercase();
    for rule in HEADER_RULES {
        if server.contains(rule.pattern) || via.contains(rule.pattern) {
            return rule.provider.to_string();
        }
    }
    String::new()
}

fn match_host_list(items: &[String]) -> Option<&'static str> {
    for rule in HOST_RULES {
        if items
            .iter()
            .any(|item| matches_host_rule(item, rule.pattern))
        {
            return Some(rule.provider);
        }
    }
    None
}

fn matches_host_rule(raw: &str, pattern: &str) -> bool {
    let name = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if name.is_empty() {
        return false;
    }
    if pattern.contains('.') {
        name == pattern || name.ends_with(&format!(".{pattern}"))
    } else {
        name.contains(pattern)
    }
}

fn build_resolver_parts(
    cfg: &DnsConfig,
    timeout: Duration,
) -> Result<(ResolverConfig, ResolverOpts), String> {
    let has_custom = !cfg.servers.is_empty() || !cfg.doh.trim().is_empty();
    let (config, mut opts) = if has_custom {
        let group = build_name_server_group(cfg)?;
        (
            ResolverConfig::from_parts(None, Vec::new(), group),
            ResolverOpts::default(),
        )
    } else {
        match read_system_conf() {
            Ok((c, o)) if !c.name_servers().is_empty() => (c, o),
            _ => {
                static FALLBACK_NOTED: Once = Once::new();
                FALLBACK_NOTED.call_once(|| {
                    eprintln!(
                        "note: could not read system DNS configuration; falling back to 1.1.1.1 and 9.9.9.9"
                    );
                });
                (fallback_resolver_config(), ResolverOpts::default())
            }
        }
    };
    opts.ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
    opts.use_hosts_file = ResolveHosts::Never;
    opts.try_tcp_on_error = true;
    opts.cache_size = 0;
    opts.timeout = timeout;
    opts.attempts = MAX_ATTEMPTS;
    Ok((config, opts))
}

fn fallback_resolver_config() -> ResolverConfig {
    let group = [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(9, 9, 9, 9)]
        .map(|ip| udp_and_tcp(SocketAddr::new(IpAddr::V4(ip), 53)))
        .to_vec();
    ResolverConfig::from_parts(None, Vec::new(), group)
}

fn strip_port(host_key: &str) -> &str {
    let s = host_key.trim();
    if let Some(rest) = s.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(s);
    }
    if let Ok(addr) = s.parse::<SocketAddr>() {
        let _ = addr;
        if let Some((h, _)) = s.rsplit_once(':') {
            return h;
        }
    }
    if let Some((h, port)) = s.rsplit_once(':') {
        if !h.contains(':') && port.chars().all(|c| c.is_ascii_digit()) {
            return h;
        }
    }
    s
}

fn clean_dns_name(name: &Name) -> String {
    name.to_utf8().trim_end_matches('.').to_ascii_lowercase()
}

fn fqdn(host: &str) -> Result<Name, String> {
    let mut name = Name::from_str(host).map_err(|e| format!("invalid host '{host}': {e}"))?;
    name.set_fqdn(true);
    Ok(name)
}

fn is_timeout_err(err: &NetError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("timed out") || lower.contains("timeout")
}

async fn lookup_one(resolver: &TokioResolver, host_key: &str) -> DnsInfo {
    let mut info = DnsInfo {
        host: host_key.to_string(),
        ..Default::default()
    };
    let bare = strip_port(host_key)
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if bare.is_empty() || bare.parse::<IpAddr>().is_ok() {
        return info;
    }

    let qname = match fqdn(&bare) {
        Ok(n) => n,
        Err(e) => {
            info.error = e;
            return info;
        }
    };

    let mut first_err: Option<String> = None;
    let mut nx_err: Option<String> = None;
    let mut a_timed_out = false;

    match resolver.lookup(qname.clone(), RecordType::A).await {
        Ok(lookup) => {
            for r in lookup.answers().iter().map(|r| &r.data) {
                if let RData::A(ip) = r {
                    let s = ip.0.to_string();
                    if !info.a.contains(&s) {
                        info.a.push(s);
                    }
                }
            }
        }
        Err(e) if e.is_no_records_found() => {
            if e.is_nx_domain() {
                nx_err = Some(e.to_string());
            }
        }
        Err(e) => {
            a_timed_out = is_timeout_err(&e);
            first_err = Some(e.to_string());
        }
    }

    match resolver.lookup(qname, RecordType::AAAA).await {
        Ok(lookup) => {
            for r in lookup.answers().iter().map(|r| &r.data) {
                if let RData::AAAA(ip) = r {
                    let s = ip.0.to_string();
                    if !info.aaaa.contains(&s) {
                        info.aaaa.push(s);
                    }
                }
            }
        }
        Err(e) if e.is_no_records_found() => {}
        Err(e) => {
            let aaaa_timed_out = is_timeout_err(&e);
            if first_err.is_none() {
                first_err = Some(e.to_string());
            }
            if a_timed_out && aaaa_timed_out {
                info.error = first_err.unwrap_or_default();
                return info;
            }
        }
    }

    let mut cur = bare.clone();
    let mut seen = HashSet::from([cur.clone()]);
    for _ in 0..MAX_CNAME_HOPS {
        let Ok(name) = fqdn(&cur) else {
            break;
        };
        match resolver.lookup(name, RecordType::CNAME).await {
            Ok(lookup) => {
                let Some(target) = lookup
                    .answers()
                    .iter()
                    .map(|r| &r.data)
                    .find_map(|r| match r {
                        RData::CNAME(c) => Some(clean_dns_name(&c.0)),
                        _ => None,
                    })
                else {
                    break;
                };
                if target.is_empty() || !seen.insert(target.clone()) {
                    break;
                }
                info.cname_chain.push(target.clone());
                cur = target;
            }
            Err(e) if e.is_no_records_found() => break,
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e.to_string());
                }
                break;
            }
        }
    }

    let mut reg_domain: Option<String> = None;
    let mut ns_transport_err = false;
    let mut candidate = bare.as_str();
    for _ in 0..MAX_NS_TRIES {
        let Ok(name) = fqdn(candidate) else {
            break;
        };
        match resolver.lookup(name, RecordType::NS).await {
            Ok(lookup) => {
                let mut found = Vec::new();
                for r in lookup.answers().iter().map(|r| &r.data) {
                    if let RData::NS(ns) = r {
                        let s = clean_dns_name(&ns.0);
                        if !s.is_empty() && !found.contains(&s) {
                            found.push(s);
                        }
                    }
                }
                if !found.is_empty() {
                    info.ns = found;
                    reg_domain = Some(candidate.to_string());
                    break;
                }
            }
            Err(e) if e.is_no_records_found() => {}
            Err(e) => {
                ns_transport_err = true;
                if first_err.is_none() {
                    first_err = Some(e.to_string());
                }
                break;
            }
        }
        let Some((_, rest)) = candidate.split_once('.') else {
            break;
        };
        if !rest.contains('.') {
            break;
        }
        candidate = rest;
    }

    if !ns_transport_err {
        let mx_domain = reg_domain.as_deref().unwrap_or(bare.as_str());
        if let Ok(name) = fqdn(mx_domain) {
            match resolver.lookup(name, RecordType::MX).await {
                Ok(lookup) => {
                    let mut items: Vec<(u16, String)> = Vec::new();
                    for r in lookup.answers().iter().map(|r| &r.data) {
                        if let RData::MX(mx) = r {
                            let ex = clean_dns_name(&mx.exchange);
                            if !ex.is_empty() {
                                items.push((mx.preference, ex));
                            }
                        }
                    }
                    items.sort();
                    items.dedup();
                    info.mx = items
                        .into_iter()
                        .map(|(p, ex)| format!("{p} {ex}"))
                        .collect();
                }
                Err(e) if e.is_no_records_found() => {}
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e.to_string());
                    }
                }
            }
        }
    }

    if let Some(err) = first_err {
        info.error = err;
    } else if info.a.is_empty()
        && info.aaaa.is_empty()
        && info.cname_chain.is_empty()
        && info.ns.is_empty()
        && info.mx.is_empty()
    {
        if let Some(err) = nx_err {
            info.error = err;
        }
    }

    info.hosting_guess = hosting_guess(&info.cname_chain, &info.ns, &info.a, "", "");
    info
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dns::test_dns::{TestDnsServer, TestRecord, TestReply};

    #[test]
    fn lookup_collects_a_cname_ns_mx() {
        use std::net::Ipv6Addr;

        let srv = TestDnsServer::start_with(|name, qtype| match (name, qtype) {
            ("www.example.test", 5) | ("www.example.test", 1) | ("www.example.test", 28) => {
                TestReply::Records(vec![TestRecord::Cname("cdn.host.test".into())])
            }
            ("cdn.host.test", 1) => {
                TestReply::Records(vec![TestRecord::A(Ipv4Addr::new(203, 0, 113, 10))])
            }
            ("cdn.host.test", 28) => TestReply::Records(vec![TestRecord::Aaaa(Ipv6Addr::new(
                0x2001, 0x0db8, 0, 0, 0, 0, 0, 1,
            ))]),
            ("example.test", 2) => {
                TestReply::Records(vec![TestRecord::Ns("ns1.cloudflare.com".into())])
            }
            ("example.test", 15) => {
                TestReply::Records(vec![TestRecord::Mx(10, "mail.example.test".into())])
            }
            _ => TestReply::Records(Vec::new()),
        });

        let cfg = DnsConfig {
            servers: vec![srv.addr.to_string()],
            doh: String::new(),
        };
        let out = lookup_hosts(&["www.example.test".into()], &cfg);
        assert_eq!(out.len(), 1);
        let d = &out[0];
        assert_eq!(d.host, "www.example.test");
        assert_eq!(d.a, vec!["203.0.113.10"]);
        assert_eq!(d.aaaa, vec!["2001:db8::1"]);
        assert_eq!(d.cname_chain, vec!["cdn.host.test"]);
        assert_eq!(d.ns, vec!["ns1.cloudflare.com"]);
        assert_eq!(d.mx, vec!["10 mail.example.test"]);
        assert_eq!(d.hosting_guess, "Cloudflare");
        assert_eq!(d.error, "");
    }

    #[test]
    fn cname_loop_stops() {
        let srv = TestDnsServer::start_with(|name, qtype| match (name, qtype) {
            ("a.loop.test", 5) => TestReply::Records(vec![TestRecord::Cname("b.loop.test".into())]),
            ("b.loop.test", 5) => TestReply::Records(vec![TestRecord::Cname("a.loop.test".into())]),
            _ => TestReply::Records(Vec::new()),
        });

        let cfg = DnsConfig {
            servers: vec![srv.addr.to_string()],
            doh: String::new(),
        };
        let out = lookup_hosts(&["a.loop.test".into()], &cfg);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].cname_chain, vec!["b.loop.test"]);
    }

    #[test]
    fn timeout_sets_error_and_keeps_going() {
        let srv = TestDnsServer::start_with(|name, qtype| match name {
            "slow.test" => TestReply::Drop,
            "ok.test" if qtype == 1 => {
                TestReply::Records(vec![TestRecord::A(Ipv4Addr::new(192, 0, 2, 1))])
            }
            _ => TestReply::Records(Vec::new()),
        });

        let cfg = DnsConfig {
            servers: vec![srv.addr.to_string()],
            doh: String::new(),
        };
        let out = lookup_hosts_with_timeout(
            &["slow.test".into(), "ok.test".into()],
            &cfg,
            Duration::from_millis(120),
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].host, "ok.test");
        assert_eq!(out[0].a, vec!["192.0.2.1"]);
        assert_eq!(out[0].error, "");
        assert_eq!(out[1].host, "slow.test");
        assert!(!out[1].error.is_empty(), "{:?}", out[1]);
    }

    #[test]
    fn hosting_guess_table() {
        assert_eq!(
            hosting_guess(&[], &["ns1.cloudflare.com".into()], &[], "", ""),
            "Cloudflare"
        );
        assert_eq!(
            hosting_guess(&["shops.myshopify.com".into()], &[], &[], "", ""),
            "Shopify"
        );
        assert_eq!(
            hosting_guess(&["example.github.io".into()], &[], &[], "", ""),
            "GitHub Pages"
        );
        assert_eq!(
            hosting_guess(
                &["shops.myshopify.com".into()],
                &["ns1.cloudflare.net".into()],
                &[],
                "",
                ""
            ),
            "Shopify"
        );
        assert_eq!(hosting_guess(&[], &[], &[], "cloudflare", ""), "Cloudflare");
        assert_eq!(hosting_guess(&[], &[], &[], "nginx", ""), "");
    }
}
