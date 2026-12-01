//! robots.txt parsing and matching (RFC 9309 / Google semantics).

#[derive(Clone, Debug, Default)]
struct Group {
    agents: Vec<String>,
    rules: Vec<(bool, String)>, // (allow, pattern)
    crawl_delay: Option<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct Robots {
    groups: Vec<Group>,
    pub sitemaps: Vec<String>,
    pub invalid_lines: usize,
    pub noindex_lines: usize,
}

impl Robots {
    pub fn parse(body: &str) -> Robots {
        let mut r = Robots::default();
        let mut current: Option<Group> = None;
        let mut last_was_agent = false;
        for line in body.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let Some((key, value)) = line.split_once(':') else {
                r.invalid_lines += 1;
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            match key.as_str() {
                "user-agent" => {
                    if !last_was_agent {
                        if let Some(g) = current.take() {
                            r.groups.push(g);
                        }
                        current = Some(Group::default());
                    }
                    if let Some(g) = current.as_mut() {
                        g.agents.push(value.to_ascii_lowercase());
                    }
                    last_was_agent = true;
                    continue;
                }
                "allow" | "disallow" => {
                    if let Some(g) = current.as_mut() {
                        if !value.is_empty() {
                            g.rules.push((key == "allow", value.to_string()));
                        }
                    } else {
                        r.invalid_lines += 1;
                    }
                }
                "crawl-delay" => {
                    if let Some(g) = current.as_mut() {
                        g.crawl_delay = value.parse().ok();
                    }
                }
                "sitemap" => r.sitemaps.push(value.to_string()),
                "noindex" | "nofollow" => r.noindex_lines += 1,
                // Unknown directives (Content-Signal, Host, Clean-param…) are ignored per RFC 9309.
                k if !k.is_empty()
                    && k.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => {}
                _ => r.invalid_lines += 1,
            }
            last_was_agent = false;
        }
        if let Some(g) = current {
            r.groups.push(g);
        }
        r
    }

    /// Groups for `agent` (lower-case product token), falling back to `*`. RFC 9309:
    /// several groups naming the same agent are combined.
    fn groups_for(&self, agent: &str) -> Vec<&Group> {
        self.groups_matching(|a| agent.contains(a))
    }

    /// Groups whose user-agent line satisfies `names` (lower-case), falling back to `*`.
    fn groups_matching(&self, names: impl Fn(&str) -> bool) -> Vec<&Group> {
        let named: Vec<&Group> = self
            .groups
            .iter()
            .filter(|g| {
                g.agents
                    .iter()
                    .any(|a| a != "*" && !a.is_empty() && names(a.as_str()))
            })
            .collect();
        if !named.is_empty() {
            return named;
        }
        self.groups
            .iter()
            .filter(|g| g.agents.iter().any(|a| a == "*"))
            .collect()
    }

    pub fn crawl_delay(&self, agent: &str) -> Option<f32> {
        self.groups_for(agent).iter().find_map(|g| g.crawl_delay)
    }

    /// Agent token of the group applying to `agent` (matched name, `*`, or empty if none),
    /// and the number of allow and disallow rules in those groups.
    pub fn group_summary(&self, agent: &str) -> (String, usize, usize) {
        let agent = agent.to_ascii_lowercase();
        let groups = self.groups_for(&agent);
        if groups.is_empty() {
            return (String::new(), 0, 0);
        }
        let token = groups
            .iter()
            .flat_map(|g| &g.agents)
            .find(|a| *a != "*" && !a.is_empty() && agent.contains(a.as_str()))
            .cloned()
            .unwrap_or_else(|| "*".to_string());
        let mut allow = 0;
        let mut disallow = 0;
        for g in groups {
            for (is_allow, _) in &g.rules {
                if *is_allow {
                    allow += 1;
                } else {
                    disallow += 1;
                }
            }
        }
        (token, allow, disallow)
    }

    /// True when `/` is disallowed for the agent.
    pub fn disallows_all(&self, agent: &str) -> bool {
        !self.is_allowed("/", agent)
    }

    /// `path` is the URL path plus query (e.g. `/a/b?c=1`).
    pub fn is_allowed(&self, path: &str, agent: &str) -> bool {
        Self::allowed_by(self.groups_for(agent), path)
    }

    /// Like [`Robots::is_allowed`] for an exact product token, as RFC 9309 matches it: a
    /// `GPTBot` group does not apply to `ChatGPT-User`, nor `Applebot` to `Applebot-Extended`.
    pub fn is_allowed_token(&self, path: &str, token: &str) -> bool {
        let token = token.to_ascii_lowercase();
        Self::allowed_by(self.groups_matching(|a| a == token), path)
    }

    fn allowed_by(groups: Vec<&Group>, path: &str) -> bool {
        let mut best: Option<(usize, bool)> = None;
        for (allow, pat) in groups.into_iter().flat_map(|g| &g.rules) {
            if pattern_matches(pat, path) {
                let len = pat.len();
                match best {
                    Some((l, a)) if l > len || (l == len && a) => {}
                    _ => best = Some((len, *allow)),
                }
            }
        }
        best.map(|(_, a)| a).unwrap_or(true)
    }
}

/// robots.txt pattern match: `*` = any sequence, trailing `$` = end anchor.
fn pattern_matches(pattern: &str, path: &str) -> bool {
    match pattern.strip_suffix('$') {
        Some(p) => glob(p.as_bytes(), path.as_bytes(), false),
        None => glob(pattern.as_bytes(), path.as_bytes(), true),
    }
}

/// Whole-string match where `*` matches any run of bytes. `prefix` acts as an implicit
/// trailing `*` (without allocating `pattern*` for every rule and URL).
fn glob(pat: &[u8], s: &[u8], prefix: bool) -> bool {
    let (mut p, mut i) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while i < s.len() {
        if prefix && p == pat.len() {
            return true;
        }
        if p < pat.len() && pat[p] == b'*' {
            star = Some((p, i));
            p += 1;
        } else if p < pat.len() && pat[p] == s[i] {
            p += 1;
            i += 1;
        } else if let Some((sp, si)) = star {
            p = sp + 1;
            i = si + 1;
            star = Some((sp, si + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_match_wins_and_allow_breaks_ties() {
        let r = Robots::parse(
            "User-agent: *\nDisallow: /private\nAllow: /private/public\nDisallow: /*.pdf$\nCrawl-delay: 2\nSitemap: https://e.com/s.xml\nContent-Signal: search=yes\nbogus line\nbad key: x\n",
        );
        assert!(!r.is_allowed("/private/x", "shoutingtoad"));
        assert!(r.is_allowed("/private/public/x", "shoutingtoad"));
        assert!(!r.is_allowed("/docs/a.pdf", "shoutingtoad"));
        assert!(r.is_allowed("/docs/a.pdf?x=1", "shoutingtoad"));
        assert!(r.is_allowed("/", "shoutingtoad"));
        assert_eq!(r.crawl_delay("shoutingtoad"), Some(2.0));
        assert_eq!(r.sitemaps, vec!["https://e.com/s.xml"]);
        assert_eq!(r.invalid_lines, 2);
    }

    #[test]
    fn specific_agent_group_overrides_star() {
        let r = Robots::parse("User-agent: *\nDisallow: /\n\nUser-agent: Googlebot\nUser-agent: shoutingtoad\nDisallow:\n");
        assert!(r.is_allowed("/page", "shoutingtoad"));
        assert!(r.disallows_all("otherbot"));
    }

    #[test]
    fn groups_for_the_same_agent_are_merged() {
        let r = Robots::parse(
            "User-agent: *
Disallow: /wp-admin/

Sitemap: https://e.com/s.xml

User-agent: *
Disallow: /private/
",
        );
        assert!(!r.is_allowed("/wp-admin/x", "shoutingtoad"));
        assert!(!r.is_allowed("/private/x", "shoutingtoad"));
        assert!(r.is_allowed("/blog/", "shoutingtoad"));
    }

    #[test]
    fn implicit_trailing_wildcard() {
        let r = Robots::parse(
            "User-agent: *
Disallow: /a*b
Disallow: /exact$
Disallow: /dir/
",
        );
        for (path, allowed) in [
            ("/axxb", false),
            ("/axxbzz", false),
            ("/ax", true),
            ("/exact", false),
            ("/exactly", true),
            ("/dir/x", false),
            ("/dir", true),
            ("/", true),
        ] {
            assert_eq!(r.is_allowed(path, "x"), allowed, "{path}");
        }
    }

    #[test]
    fn exact_tokens_for_ai_crawlers() {
        let r = Robots::parse(
            "User-agent: Applebot
Allow: /

User-agent: Applebot-Extended
User-agent: GPTBot
Disallow: /

User-agent: *
Disallow: /private
",
        );
        assert!(r.is_allowed_token("/", "Applebot"));
        assert!(!r.is_allowed_token("/", "Applebot-Extended"));
        assert!(!r.is_allowed_token("/", "GPTBot"));
        assert!(r.is_allowed_token("/", "ChatGPT-User"));
        assert!(!r.is_allowed_token("/private/x", "ChatGPT-User"));
    }

    #[test]
    fn empty_file_allows_everything() {
        assert!(Robots::parse("").is_allowed("/x", "shoutingtoad"));
    }

    #[test]
    fn group_summary_reports_token_and_rule_counts() {
        let star = Robots::parse("User-agent: *\nDisallow: /private\nAllow: /public\n");
        assert_eq!(star.group_summary("shoutingtoad"), ("*".into(), 1, 1));

        let specific = Robots::parse(
            "User-agent: *\nDisallow: /\n\nUser-agent: Googlebot\nUser-agent: ShoutingToad\nAllow: /\nDisallow: /a\nDisallow: /b\n",
        );
        assert_eq!(
            specific.group_summary("shoutingtoad"),
            ("shoutingtoad".into(), 1, 2)
        );

        let other = Robots::parse("User-agent: GPTBot\nDisallow: /\n");
        assert_eq!(other.group_summary("shoutingtoad"), (String::new(), 0, 0));
    }
}
