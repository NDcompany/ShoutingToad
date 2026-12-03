//! Safe, deterministic local mirror paths for downloaded Wayback captures.

use sha2::{Digest, Sha256};
use std::path::PathBuf;
use url::Url;

const MAX_SEGMENT_BYTES: usize = 120;
const CUT_SEGMENT_BYTES: usize = 100;
const MAX_PATH_BYTES: usize = 240;

/// Compute a safe, relative local path for `url` under a download directory.
///
/// Never returns an absolute path or any `..` component.
///
/// - When `timestamp` is `Some`, the sanitized timestamp precedes `<host>/...`.
/// - Empty or trailing-slash paths become `.../index.html`.
/// - Extensionless paths whose `mimetype` starts with `text/html` or is
///   `application/xhtml+xml` become `<segment>/index.html`.
/// - Query strings are hashed into the last segment as `name~<8hex>.ext`;
///   fragments are dropped.
/// - Unsafe characters, trailing dots/spaces, Windows reserved names, segments
///   over 120 bytes and paths over 240 bytes are neutralized deterministically.
pub fn local_path(url: &str, timestamp: Option<&str>, mimetype: &str) -> PathBuf {
    let parsed = Url::parse(url).ok();
    let host_raw = host_from_parsed(parsed.as_ref());
    let host = sanitize_segment(&host_raw);

    let raw_path = parsed.as_ref().map(|u| u.path()).unwrap_or(url);
    let ends_with_slash = raw_path.is_empty() || raw_path.ends_with('/');

    let mut segments: Vec<String> = Vec::new();
    for part in raw_path.split('/') {
        let decoded = percent_decode_lossy(part);
        if decoded.is_empty() || decoded == "." || decoded == ".." {
            continue;
        }
        segments.push(decoded);
    }

    let is_html = is_html_mime(mimetype);
    if segments.is_empty() || ends_with_slash {
        segments.push("index.html".to_string());
    } else if is_html {
        let last = segments.last().map(String::as_str).unwrap_or("");
        if split_extension(last).1.is_empty() {
            segments.push("index.html".to_string());
        }
    }

    if let Some(q) = parsed
        .as_ref()
        .and_then(|u| u.query())
        .filter(|q| !q.is_empty())
    {
        let q_hash = sha256_hex(q.as_bytes(), 8);
        if let Some(last) = segments.last_mut() {
            let (stem, ext) = split_extension(last);
            *last = format!("{stem}~{q_hash}{ext}");
        }
    }

    let mut parts: Vec<String> = Vec::with_capacity(segments.len() + 2);
    if let Some(ts) = timestamp.filter(|s| !s.is_empty()) {
        parts.push(sanitize_segment(ts));
    }
    parts.push(host.clone());
    for seg in segments {
        parts.push(sanitize_segment(&seg));
    }

    let total_bytes: usize =
        parts.iter().map(String::len).sum::<usize>() + parts.len().saturating_sub(1);
    if total_bytes > MAX_PATH_BYTES {
        let ext = parts
            .last()
            .map(|s| split_extension(s).1.to_string())
            .unwrap_or_default();
        let url_hash = sha256_hex(url.as_bytes(), 16);
        let mut long_parts = Vec::with_capacity(4);
        if let Some(ts) = timestamp.filter(|s| !s.is_empty()) {
            long_parts.push(sanitize_segment(ts));
        }
        long_parts.push(host);
        long_parts.push("_long".to_string());
        long_parts.push(format!("{url_hash}{ext}"));
        return parts_to_path(&long_parts);
    }

    parts_to_path(&parts)
}

/// Sanitized `<host>` folder name extracted from `url` (used for default `--dir`
/// and conflict fallback paths).
pub(crate) fn host_dir(url: &str) -> String {
    let parsed = Url::parse(url).ok().or_else(|| {
        if !url.contains("://") {
            Url::parse(&format!("https://{url}")).ok()
        } else {
            None
        }
    });
    sanitize_segment(&host_from_parsed(parsed.as_ref()))
}

/// Fallback path `<host>/_other/<16hex><ext>` (or `<ts>/<host>/_other/...` when
/// `timestamp` is `Some`) when a path collides with an existing file or folder.
pub(crate) fn conflict_path(
    url: &str,
    ts_14: &str,
    all_timestamps: bool,
    mimetype: &str,
) -> PathBuf {
    let ts_arg = if all_timestamps { Some(ts_14) } else { None };
    let normal = local_path(url, ts_arg, mimetype);
    let ext = normal
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| split_extension(s).1.to_string())
        .unwrap_or_default();
    let host = host_dir(url);
    let mut material = Vec::with_capacity(url.len() + 1 + ts_14.len());
    material.extend_from_slice(url.as_bytes());
    material.push(0);
    material.extend_from_slice(ts_14.as_bytes());
    let hash = sha256_hex(&material, 16);

    let mut parts = Vec::with_capacity(4);
    if all_timestamps && !ts_14.is_empty() {
        parts.push(sanitize_segment(ts_14));
    }
    parts.push(host);
    parts.push("_other".to_string());
    parts.push(format!("{hash}{ext}"));
    parts_to_path(&parts)
}

fn host_from_parsed(parsed: Option<&Url>) -> String {
    let Some(u) = parsed else {
        return "_".to_string();
    };
    let Some(host) = u.host_str().filter(|h| !h.is_empty()) else {
        return "_".to_string();
    };
    let lower = host.to_ascii_lowercase();
    match u.port() {
        Some(port) => format!("{lower}_{port}"),
        None => lower,
    }
}

fn is_html_mime(mimetype: &str) -> bool {
    let mime = mimetype.trim().to_ascii_lowercase();
    mime.starts_with("text/html")
        || mime == "application/xhtml+xml"
        || mime.starts_with("application/xhtml+xml;")
}

fn percent_decode_lossy(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let (Some(h), Some(l)) = (
                b.get(i + 1).and_then(|&c| hex_val(c)),
                b.get(i + 2).and_then(|&c| hex_val(c)),
            ) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn sha256_hex(data: &[u8], chars: usize) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(chars);
    for b in digest.iter() {
        if out.len() >= chars {
            break;
        }
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out.truncate(chars);
    out
}

fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    }
}

fn sanitize_segment(raw: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\' | '/') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    while cleaned.ends_with(['.', ' ']) {
        cleaned.pop();
    }
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        cleaned = "_".to_string();
    }
    let base = cleaned.split('.').next().unwrap_or(&cleaned);
    if is_windows_reserved(base) {
        cleaned.insert(0, '_');
    }
    if cleaned.len() > MAX_SEGMENT_BYTES {
        let seg_hash = sha256_hex(cleaned.as_bytes(), 8);
        let (stem, ext) = split_extension(&cleaned);
        let (use_stem, use_ext) = if !ext.is_empty() && ext.len() <= 20 {
            (stem, ext)
        } else {
            (cleaned.as_str(), "")
        };
        let cut = cut_utf8(use_stem, CUT_SEGMENT_BYTES.saturating_sub(use_ext.len()));
        cleaned = format!("{cut}~{seg_hash}{use_ext}");
    }
    cleaned
}

fn is_windows_reserved(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn cut_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut i = max_bytes;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

fn parts_to_path(parts: &[String]) -> PathBuf {
    let mut p = PathBuf::new();
    for part in parts {
        p.push(part);
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Component;

    #[test]
    fn index_and_extensionless_html() {
        assert_eq!(
            local_path("https://Example.COM", None, "text/html"),
            PathBuf::from("example.com/index.html")
        );
        assert_eq!(
            local_path("https://example.com/", None, "text/html; charset=utf-8"),
            PathBuf::from("example.com/index.html")
        );
        assert_eq!(
            local_path("https://example.com/blog/", None, "text/html"),
            PathBuf::from("example.com/blog/index.html")
        );
        assert_eq!(
            local_path(
                "https://example.com/about",
                None,
                "text/html; charset=utf-8"
            ),
            PathBuf::from("example.com/about/index.html")
        );
        assert_eq!(
            local_path("https://example.com/about", None, "application/xhtml+xml"),
            PathBuf::from("example.com/about/index.html")
        );
        assert_eq!(
            local_path("https://example.com/about/team", None, "text/html"),
            PathBuf::from("example.com/about/team/index.html")
        );
        assert_eq!(
            local_path("https://example.com/about.html", None, "text/html"),
            PathBuf::from("example.com/about.html")
        );
        assert_eq!(
            local_path("https://example.com/api/data", None, "application/json"),
            PathBuf::from("example.com/api/data")
        );
        assert_eq!(
            local_path(
                "http://example.com:8080/app.js",
                None,
                "application/javascript"
            ),
            PathBuf::from("example.com_8080/app.js")
        );
    }

    #[test]
    fn query_becomes_hash_suffix() {
        let p_root = local_path("https://example.com/?page=2#top", None, "text/html");
        let root_name = p_root.file_name().unwrap().to_str().unwrap();
        assert!(root_name.starts_with("index~"), "{p_root:?}");
        assert!(root_name.ends_with(".html"), "{p_root:?}");
        assert_eq!(root_name.len(), "index~".len() + 8 + ".html".len());

        let p_css = local_path("https://example.com/style.css?v=3", None, "text/css");
        let css_name = p_css.file_name().unwrap().to_str().unwrap();
        assert!(css_name.starts_with("style~"), "{p_css:?}");
        assert!(css_name.ends_with(".css"), "{p_css:?}");

        let p_extless = local_path("https://example.com/api?v=3", None, "application/json");
        let extless_name = p_extless.file_name().unwrap().to_str().unwrap();
        assert!(extless_name.starts_with("api~"), "{p_extless:?}");
        assert_eq!(extless_name.len(), "api~".len() + 8);

        let p_same_no_frag = local_path("https://example.com/?page=2", None, "text/html");
        assert_eq!(p_root, p_same_no_frag);
    }

    #[test]
    fn no_dotdot_no_absolute() {
        let nasty = [
            "https://example.com/../etc/passwd",
            "https://example.com/a/%2e%2e/b",
            "https://example.com/a/%2Fetc%2Fpasswd",
            "https://example.com/%2Fetc%2Fpasswd",
            "https://example.com/a\\b\\..\\c",
            "https://example.com/C:/Windows/System32",
            "C:\\Windows\\System32",
            "/etc/passwd",
        ];
        for url in nasty {
            let p = local_path(url, None, "text/html");
            assert!(!p.is_absolute(), "absolute path for {url}: {p:?}");
            assert!(
                !p.components().any(|c| matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )),
                "unsafe component in {p:?} for {url}"
            );
        }
    }

    #[test]
    fn reserved_and_trailing_dot() {
        assert_eq!(
            local_path("https://example.com/CON", None, "text/plain"),
            PathBuf::from("example.com/_CON")
        );
        assert_eq!(
            local_path("https://example.com/nul.txt", None, "text/plain"),
            PathBuf::from("example.com/_nul.txt")
        );
        assert_eq!(
            local_path("https://example.com/Com1.html", None, "text/html"),
            PathBuf::from("example.com/_Com1.html")
        );
        assert_eq!(
            local_path("https://example.com/lpt9", None, "text/plain"),
            PathBuf::from("example.com/_lpt9")
        );
        assert_eq!(
            local_path("https://example.com/file.%20.", None, "text/plain"),
            PathBuf::from("example.com/file")
        );
        assert_eq!(
            local_path("https://example.com/...", None, "text/plain"),
            PathBuf::from("example.com/_")
        );
    }

    #[test]
    fn long_segment_is_cut_with_hash() {
        let long_slug = "a".repeat(150);
        let url = format!("https://example.com/{long_slug}.html");
        let p = local_path(&url, None, "text/html");
        let name = p.file_name().unwrap().to_str().unwrap();
        assert!(name.len() <= 120, "name too long ({}): {name}", name.len());
        assert!(name.contains('~'), "{name}");
        assert!(name.ends_with(".html"), "{name}");

        let deep = format!(
            "https://example.com/{}/{}/page.html",
            "x".repeat(115),
            "y".repeat(115)
        );
        let p_long = local_path(&deep, None, "text/html");
        let parts: Vec<&str> = p_long
            .components()
            .filter_map(|c| c.as_os_str().to_str())
            .collect();
        assert_eq!(parts[0], "example.com");
        assert_eq!(parts[1], "_long");
        assert!(parts[2].ends_with(".html"));
        assert_eq!(parts[2].len(), 16 + ".html".len());
    }

    #[test]
    fn timestamp_prefix() {
        let p = local_path(
            "https://example.com/about",
            Some("20230501123456"),
            "text/html",
        );
        assert_eq!(
            p,
            PathBuf::from("20230501123456/example.com/about/index.html")
        );
    }

    #[test]
    fn same_url_same_path() {
        let a = local_path("https://example.com/dir/page?b=2&a=1", None, "text/html");
        let b = local_path("https://example.com/dir/page?b=2&a=1", None, "text/html");
        assert_eq!(a, b);
    }
}
