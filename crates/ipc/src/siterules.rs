//! Per-site rules (#1778): settings for every download from the sites a pattern names, kept
//! in the app's settings (Options → Connection → Site rules...) and read by the app and the
//! command line alike.
//!
//! A pattern is a server's name, as the per-server exceptions take it (Options → Connection →
//! Exceptions): `example.com`, `dl.example.com`, `*.example.com`, `files*.example.net`; `*`
//! stands for any text, dots included, so `*.example.com` names example.com's subdomains and
//! not example.com itself. A scheme in front (`https://example.com`) limits it to that scheme;
//! a port after the name (`example.com:8080`) to that port; anything after a `/` is ignored.
//! The letters' case never matters.
//!
//! Every setting comes from the first rule, in the list's order, that matches the address and
//! sets it (the first match wins, not the most specific, as for the exceptions): put a
//! narrower rule before a wider one to give it its own value. (A site's number of connections
//! stays the Exceptions list's, under the same patterns.)
//!
//! A rule's proxy is the site's instead of Options → Proxy / Socks: none (straight to the
//! server) or one of its own, as typed (`host:port`, `http://…`, `socks5://…`, with an
//! optional login in it). A download's own proxy (its Properties → Connection...) still comes
//! first; Options' network adapter still holds every connection.

use serde::{Deserialize, Serialize};
use url::Url;

/// One rule: the sites it is for and what their downloads get.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteRule {
    /// The pattern (see the module's notes).
    pub site: String,
    /// The User-Agent sent to these sites; empty: the download's own (the browser's, the one
    /// set in Options, or the automatic one).
    pub user_agent: String,
    /// Ask these sites the way a browser connects from the first request, instead of only
    /// after one refused AIO's own connection.
    pub browser_like: bool,
    /// Request headers added to every request to these sites (name, value), in this order. One
    /// the download already has (a Referer, a Cookie) is replaced.
    pub headers: Vec<(String, String)>,
    /// How many connections these sites get at most; None: Options' (and its Exceptions).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connections: Option<u32>,
    /// The proxy for these sites: None, Options → Proxy / Socks; "" none (straight to the
    /// server); else its address as typed (`host:port`, `http://…`,
    /// `socks5://user:pass@host:port`, [`proxy_url`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
}

impl SiteRule {
    /// Whether the rule sets anything.
    pub fn sets_anything(&self) -> bool {
        !self.user_agent.trim().is_empty()
            || self.browser_like
            || !self.headers.is_empty()
            || self.connections.is_some()
            || self.proxy.is_some()
    }

    /// The rule's proxy, when it sets one a download can use (an address [`proxy_url`]
    /// takes; a hand-edited file can hold anything, and such a rule leaves the proxy to the
    /// next one).
    pub fn site_proxy(&self) -> Option<SiteProxy> {
        match self.proxy.as_deref()? {
            "" => Some(SiteProxy::Direct),
            typed => Some(SiteProxy::Through {
                url: proxy_url(typed)?,
                login: proxy_login(typed),
            }),
        }
    }
}

/// A site rule's proxy ([`SiteRule::site_proxy`]).
#[derive(Clone, PartialEq, Eq)]
pub enum SiteProxy {
    /// "No proxy": straight to the server, whatever Options says.
    Direct,
    /// Through this proxy (`http://host:port`, `socks5://…`, with its scheme and its login
    /// out of the address) if it needs one.
    Through {
        url: String,
        login: Option<(String, String)>,
    },
}

/// Never the password, in a log.
impl std::fmt::Debug for SiteProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SiteProxy::Direct => f.write_str("Direct"),
            SiteProxy::Through { url, login } => f
                .debug_struct("Through")
                .field("url", url)
                .field("user", &login.as_ref().map(|(u, _)| u))
                .finish(),
        }
    }
}

/// The login in a typed proxy address (`socks5://user:pass@host`), when it has one.
fn proxy_login(typed: &str) -> Option<(String, String)> {
    let full = with_scheme(typed);
    let url = Url::parse(&full).ok()?;
    let user = url.username();
    if user.is_empty() {
        return None;
    }
    Some((
        percent_decode(user),
        percent_decode(url.password().unwrap_or("")),
    ))
}

fn percent_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

/// A proxy's address as typed (`host:port`, `http://…`, `socks5://…`) with its scheme, or
/// None when it isn't one: http, https, socks5, socks5h, socks4 or socks4a, a host, no path.
pub fn proxy_url(typed: &str) -> Option<String> {
    let typed = typed.trim().trim_end_matches('/');
    if typed.is_empty() {
        return None;
    }
    let full = with_scheme(typed);
    let url = Url::parse(&full).ok()?;
    let schemes = ["http", "https", "socks5", "socks5h", "socks4", "socks4a"];
    (schemes.contains(&url.scheme())
        && url.host_str().is_some_and(|h| !h.is_empty())
        && matches!(url.path(), "" | "/"))
    .then(|| full)
}

fn with_scheme(typed: &str) -> String {
    let typed = typed.trim();
    if typed.contains("://") {
        typed.to_owned()
    } else {
        format!("http://{typed}")
    }
}

/// Whether two patterns are the same (case and blanks aside).
pub fn same_pattern(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// The host pattern in `pattern` (its scheme, port and path taken off), lower-case.
fn host_pattern(pattern: &str) -> &str {
    let p = pattern.trim();
    let p = p.split_once("://").map(|(_, rest)| rest).unwrap_or(p);
    let p = p.split('/').next().unwrap_or(p);
    p.rsplit_once(':')
        .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty())
        .map(|(host, _)| host)
        .unwrap_or(p)
        .trim()
}

/// Whether `pattern`'s host glob `*`s match `host` (the whole name, case aside).
fn glob(pattern: &str, host: &str) -> bool {
    let (p, h) = (pattern.to_ascii_lowercase(), host.to_ascii_lowercase());
    let (pb, hb) = (p.as_bytes(), h.as_bytes());
    let (mut pi, mut hi) = (0usize, 0usize);
    let (mut star, mut retry) = (usize::MAX, 0usize);
    while hi < hb.len() {
        if pi < pb.len() && pb[pi] == b'*' {
            star = pi;
            retry = hi;
            pi += 1;
        } else if pi < pb.len() && pb[pi] == hb[hi] {
            pi += 1;
            hi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            retry += 1;
            hi = retry;
        } else {
            return false;
        }
    }
    while pi < pb.len() && pb[pi] == b'*' {
        pi += 1;
    }
    pi == pb.len()
}

/// Whether `pattern` (see the module's notes) names `url`'s site.
pub fn matches(pattern: &str, url: &Url) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }
    if let Some((scheme, _)) = pattern.split_once("://")
        && !scheme.eq_ignore_ascii_case(url.scheme())
    {
        return false;
    }
    let host_part = host_pattern(pattern);
    if let Some((_, port)) = pattern
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(pattern)
        .split('/')
        .next()
        .unwrap_or("")
        .rsplit_once(':')
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
        && url
            .port_or_known_default()
            .map(|p| p.to_string())
            .as_deref()
            != Some(port)
    {
        return false;
    }
    match url.host_str() {
        Some(host) => glob(host_part, host),
        None => false,
    }
}

/// What the site rules give one address: each setting from the first rule that matches the
/// address and sets it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub user_agent: Option<String>,
    pub browser_like: bool,
    pub connections: Option<u32>,
    /// Headers added (name, value), the first rule's going first.
    pub headers: Vec<(String, String)>,
    pub proxy: Option<SiteProxy>,
}

/// The site rules `rules` give `url` (see the module's notes).
pub fn applied(rules: &[SiteRule], url: &Url) -> Applied {
    let mut out = Applied::default();
    for rule in rules {
        if !matches(&rule.site, url) {
            continue;
        }
        if out.user_agent.is_none() && !rule.user_agent.trim().is_empty() {
            out.user_agent = Some(rule.user_agent.trim().to_owned());
        }
        if rule.browser_like {
            out.browser_like = true;
        }
        if out.connections.is_none()
            && let Some(n) = rule.connections
        {
            out.connections = Some(n);
        }
        for (name, value) in &rule.headers {
            if !out
                .headers
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(name))
            {
                out.headers.push((name.clone(), value.clone()));
            }
        }
        if out.proxy.is_none()
            && let Some(proxy) = rule.site_proxy()
        {
            out.proxy = Some(proxy);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        s.parse().unwrap()
    }

    #[test]
    fn patterns_name_sites() {
        assert!(matches("example.com", &u("https://example.com/a.zip")));
        assert!(matches("EXAMPLE.com", &u("https://example.com/a.zip")));
        assert!(matches("*.example.com", &u("https://dl.example.com/a.zip")));
        assert!(!matches("*.example.com", &u("https://example.com/a.zip")));
        assert!(matches(
            "files*.example.net",
            &u("https://files2.example.net/a")
        ));
        assert!(!matches("example.com", &u("https://badexample.com/a")));
        assert!(matches("https://example.com", &u("https://example.com/a")));
        assert!(!matches("https://example.com", &u("http://example.com/a")));
        assert!(matches("example.com:8080", &u("http://example.com:8080/a")));
        assert!(!matches("example.com:8080", &u("http://example.com/a")));
        assert!(matches("example.com/any/path", &u("https://example.com/a")));
        assert!(!matches("", &u("https://example.com/a")));
        assert!(!matches("*", &u("magnet:?xt=urn:btih:x")));
    }

    fn rule(site: &str) -> SiteRule {
        SiteRule {
            site: site.into(),
            ..Default::default()
        }
    }

    #[test]
    fn each_setting_comes_from_the_first_rule_that_sets_it() {
        let mut wide = rule("*.example.com");
        wide.user_agent = "Wide/1.0".into();
        wide.headers = vec![("X-One".into(), "1".into())];
        let mut narrow = rule("dl.example.com");
        narrow.headers = vec![
            ("x-one".into(), "narrow".into()),
            ("X-Two".into(), "2".into()),
        ];
        narrow.proxy = Some("127.0.0.1:1080".into());
        let got = applied(&[narrow, wide], &u("https://dl.example.com/a.zip"));
        assert_eq!(got.user_agent.as_deref(), Some("Wide/1.0"));
        assert_eq!(
            got.headers,
            [
                ("x-one".to_owned(), "narrow".to_owned()),
                ("X-Two".to_owned(), "2".into())
            ]
        );
        assert!(matches!(got.proxy, Some(SiteProxy::Through { .. })));
        // A rule past its port pattern doesn't apply at all.
        let mut ported = rule("dl.example.com:9999");
        ported.user_agent = "Nope/1.0".into();
        let got2 = applied(&[ported], &u("https://dl.example.com/a.zip"));
        assert_eq!(got2, Applied::default());
    }

    #[test]
    fn proxies_parse_as_typed() {
        assert_eq!(
            proxy_url("127.0.0.1:1080").as_deref(),
            Some("http://127.0.0.1:1080")
        );
        assert_eq!(
            proxy_url("socks5://user:p%40ss@h:1080").as_deref(),
            Some("socks5://user:p%40ss@h:1080")
        );
        assert_eq!(proxy_url(""), None);
        assert_eq!(proxy_url("http://h:8080/path"), None);
        assert_eq!(proxy_url("gopher://h:70"), None);
        let mut r = rule("x.test");
        r.proxy = Some("socks5://ann:p%40ss@127.0.0.1:1080".into());
        match r.site_proxy() {
            Some(SiteProxy::Through { url, login }) => {
                assert_eq!(url, "socks5://ann:p%40ss@127.0.0.1:1080");
                assert_eq!(login, Some(("ann".into(), "p@ss".into())));
                assert!(
                    !format!("{r:?}").contains("p@ss")
                        || !format!("{:?}", r.site_proxy().unwrap()).contains("p@ss")
                );
            }
            other => panic!("{other:?}"),
        }
        let mut direct = rule("x.test");
        direct.proxy = Some(String::new());
        assert_eq!(direct.site_proxy(), Some(SiteProxy::Direct));
        assert!(direct.sets_anything());
    }
}
