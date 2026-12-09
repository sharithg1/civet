//! The browser tab's plain logic (`views::browser` is the WebKit side):
//! what the URL bar makes of what was typed, a tab's title, which load
//! errors to show.

/// What the URL bar loads for `input`, or None for nothing to load (blank,
/// or text with spaces: there is no search engine).
///
/// - A port alone (`3000`, `:3000`) is a dev server on this Mac:
///   `http://localhost:3000`.
/// - A URL with a scheme (`https://…`, `about:blank`) is loaded as typed.
/// - A loopback host (`localhost`, `127.0.0.1`, `0.0.0.0`, `[::1]`,
///   `*.localhost`), or any host with a port, gets `http://`: dev servers
///   rarely have certificates.
/// - Anything else that looks like a host (`example.com/a`) gets `https://`.
pub fn normalize_url_input(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() || s.chars().any(char::is_whitespace) {
        return None;
    }
    // `3000`, `:3000`, `3000/login/callback`.
    let bare = s.strip_prefix(':').unwrap_or(s);
    let at = bare.find(['/', '?', '#']).unwrap_or(bare.len());
    if let Some(p) = parse_port(&bare[..at]) {
        return Some(format!("http://localhost:{p}{}", &bare[at..]));
    }
    if has_scheme(s) {
        return Some(s.to_owned());
    }
    let authority = s.split(['/', '?', '#']).next().unwrap_or(s);
    let (host, port) = split_host_port(authority);
    if host.is_empty() {
        return None;
    }
    if is_loopback_host(host) || port.is_some() {
        return Some(format!("http://{s}"));
    }
    // A bare word is a host only with a dot in it ("intranet" is not).
    if host.contains('.') {
        return Some(format!("https://{s}"));
    }
    None
}

/// A TCP port number (1–65535) written alone.
fn parse_port(s: &str) -> Option<u16> {
    if s.is_empty() || s.len() > 5 || !s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse::<u16>().ok().filter(|p| *p > 0)
}

/// `scheme:` with the schemes a browser tab loads (`http://`, `about:`, …),
/// not `localhost:3000`.
fn has_scheme(s: &str) -> bool {
    if s.contains("://") {
        let scheme = s.split("://").next().unwrap_or("");
        return !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    }
    let lower = s.to_ascii_lowercase();
    ["about:", "data:", "file:", "blob:"]
        .iter()
        .any(|p| lower.starts_with(p))
}

/// `host:port` → (host, port); IPv6 in brackets (`[::1]:3000`).
fn split_host_port(authority: &str) -> (&str, Option<u16>) {
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((host, after)) = rest.split_once(']') else {
            return (authority, None);
        };
        let port = after.strip_prefix(':').and_then(parse_port);
        return (host, port);
    }
    match authority.rsplit_once(':') {
        Some((h, p)) if parse_port(p).is_some() => (h, parse_port(p)),
        _ => (authority, None),
    }
}

/// A host name that means this machine.
pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    let h = h.to_ascii_lowercase();
    h == "localhost"
        || h.ends_with(".localhost")
        || h == "0.0.0.0"
        || h == "::1"
        || h == "::"
        // 127.0.0.0/8 as an address: `127.example.com` is a public name.
        || h.parse::<std::net::Ipv4Addr>().is_ok_and(|a| a.is_loopback())
}

/// The parts of an `http(s)` URL the browser tab cares about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebUrl {
    /// `http` / `https`, lower case.
    pub scheme: String,
    /// Lower case, IPv6 without brackets.
    pub host: String,
    /// The port, the scheme's default when none is written.
    pub port: u16,
    /// Everything after the authority (`/a?b#c`), maybe empty.
    pub rest: String,
}

impl WebUrl {
    /// `scheme://host:port`, the default port left out.
    pub fn origin(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let default = matches!(
            (self.scheme.as_str(), self.port),
            ("http", 80) | ("https", 443)
        );
        if default {
            format!("{}://{host}", self.scheme)
        } else {
            format!("{}://{host}:{}", self.scheme, self.port)
        }
    }

    pub fn is_loopback(&self) -> bool {
        is_loopback_host(&self.host)
    }
}

/// An `http` / `https` URL's parts, None for anything else.
pub fn parse_web_url(url: &str) -> Option<WebUrl> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, after) = rest.split_at(end);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    // Strict, unlike `split_host_port`: a port that doesn't parse
    // ("host:99999") is not a URL we can load.
    let (host, port_text) = match authority.strip_prefix('[') {
        Some(v6) => {
            let (h, after) = v6.split_once(']')?;
            (h, after.strip_prefix(':'))
        }
        None => match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        },
    };
    let port = match port_text {
        Some("") | None => None,
        Some(p) => Some(parse_port(p)?),
    };
    if host.is_empty() {
        return None;
    }
    Some(WebUrl {
        scheme,
        host: host.to_ascii_lowercase(),
        port: port.unwrap_or(default_port),
        rest: after.to_owned(),
    })
}

/// The URL's `scheme://host[:port]`, or None for a non-web URL.
pub fn origin_of(url: &str) -> Option<String> {
    parse_web_url(url).map(|u| u.origin())
}

/// A browser tab's fallback label: the URL's host and port
/// (`localhost:3000`), or the URL itself when it has no host.
pub fn host_label(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if host.is_empty() {
        url.to_owned()
    } else {
        host.to_owned()
    }
}

/// A browser tab's label: the page's title, else [`host_label`].
pub fn tab_title(title: Option<&str>, url: &str) -> String {
    match title.map(str::trim) {
        Some(t) if !t.is_empty() => t.to_owned(),
        _ => host_label(url),
    }
}

/// How a Civet browser tab reaches port `remote` of a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardPlan {
    /// The host is this Mac: the port is local already.
    Direct,
    /// Already forwarded to the same local port.
    Reuse,
    /// Forward it, to the same local port.
    Forward,
    /// Already forwarded, to another local port (`local`): a page there
    /// would have another origin than on the host (an OAuth redirect to
    /// `localhost:<remote>` would miss it), so don't open it.
    Conflict { local: u16 },
}

/// The [`ForwardPlan`] for `remote` on a host (`local_host`: this Mac),
/// given the local port it is forwarded to already, if any. The local port
/// must equal the remote one: the page's origin (`localhost:3000`) is then
/// the same as on the host, which logins that redirect to
/// `window.location.origin` depend on.
pub fn forward_plan(local_host: bool, existing_local: Option<u16>, remote: u16) -> ForwardPlan {
    if local_host {
        return ForwardPlan::Direct;
    }
    match existing_local {
        Some(l) if l == remote => ForwardPlan::Reuse,
        Some(l) => ForwardPlan::Conflict { local: l },
        None => ForwardPlan::Forward,
    }
}

/// A loopback URL as this Mac's browser tab loads it: the same port (see
/// [`forward_plan`]), the wildcard addresses (`0.0.0.0`, `::`, which a
/// server prints when it listens everywhere) as `localhost`. When the port
/// is `forwarded` from a remote host, any loopback host but `localhost` and
/// `127.0.0.1` becomes `localhost` too: the forward listens on 127.0.0.1
/// only, so `[::1]` or `127.0.0.2` would find nothing.
pub fn local_browser_url(u: &WebUrl, forwarded: bool) -> String {
    let host = match u.host.as_str() {
        "0.0.0.0" | "::" => "localhost".to_owned(),
        h if forwarded && h != "localhost" && h != "127.0.0.1" => "localhost".to_owned(),
        h if h.contains(':') => format!("[{h}]"),
        h => h.to_owned(),
    };
    let rest = if u.rest.is_empty() { "/" } else { &u.rest };
    format!("{}://{host}:{}{rest}", u.scheme, u.port)
}

/// Whether a terminal link opens in a Civet browser tab: an `http(s)` URL
/// on a loopback host (a dev server on the pane's host). Others go to the
/// system browser.
pub fn opens_in_civet(url: &str) -> bool {
    parse_web_url(url).is_some_and(|u| u.is_loopback())
}

/// The browser tab (of `tabs`, id and current URL) already on `url`'s
/// origin, if any.
pub fn tab_on_same_origin<T: Copy>(tabs: &[(T, &str)], url: &str) -> Option<T> {
    let origin = origin_of(url)?;
    tabs.iter()
        .find(|(_, u)| origin_of(u).as_deref() == Some(origin.as_str()))
        .map(|(id, _)| *id)
}

/// Whether two URLs are the same (ignoring a trailing `/` on the origin),
/// so reusing a tab needn't send it anywhere. The fragment counts: hash
/// routes (`/#/login`) are pages of their own, and WebKit moves to another
/// fragment without reloading.
pub fn same_page(a: &str, b: &str) -> bool {
    let norm = |u: &str| -> Option<(String, String)> {
        let w = parse_web_url(u)?;
        let rest = match w.rest.as_str() {
            "" => "/".to_owned(),
            r if r.starts_with(['?', '#']) => format!("/{r}"),
            r => r.to_owned(),
        };
        Some((w.origin(), rest))
    };
    match (norm(a), norm(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// Where a host's browser tabs keep cookies and storage: one store per
/// Civet host (so `localhost:3000` on two hosts doesn't share a login),
/// named by a UUID ([`data_store_id`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DataStore {
    /// The store's identifier (`WKWebsiteDataStore dataStoreForIdentifier:`).
    pub id: [u8; 16],
    /// Kept on disk across launches; else in memory for this run (still
    /// shared by the host's tabs).
    pub persistent: bool,
}

/// A host's store: persistent, except in a dev run (background mode or a
/// scratch `$CIVET_STATE_DIR`), which never touches the real stores unless
/// `persist_opt_in` (`$CIVET_BROWSER_PERSIST`); its identifier comes from
/// the state dir anyway, so a dev run's store is never the installed app's.
pub fn data_store(
    dev_run: bool,
    persist_opt_in: bool,
    state_dir: &str,
    host_id: &str,
) -> DataStore {
    DataStore {
        id: data_store_id(state_dir, host_id),
        persistent: !dev_run || persist_opt_in,
    }
}

/// A stable UUID (version 8, RFC 9562) for a host's store under a state
/// dir: FNV-1a (128-bit) of both, so it is the same on every launch and
/// differs between hosts and between state dirs (`~/.civet`,
/// `~/.civet-dev`, a scratch dir).
pub fn data_store_id(state_dir: &str, host_id: &str) -> [u8; 16] {
    const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut h = OFFSET;
    for b in "civet-browser"
        .bytes()
        .chain([0])
        .chain(state_dir.bytes())
        .chain([0])
        .chain(host_id.bytes())
    {
        h ^= u128::from(b);
        h = h.wrapping_mul(PRIME);
    }
    let mut id = h.to_be_bytes();
    // Version 8 (custom), variant 10.
    id[6] = (id[6] & 0x0f) | 0x80;
    id[8] = (id[8] & 0x3f) | 0x80;
    // Never all zero (WebKit throws on a nil UUID); FNV can't produce
    // that here, but be sure.
    if id == [0; 16] {
        id[15] = 1;
    }
    id
}

/// What a page asking for the microphone / camera (`getUserMedia`) gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaDecision {
    /// Granted (macOS still asks the user once for Civet itself).
    Grant,
    Deny,
}

/// The media-capture decision for a requesting origin (`WKSecurityOrigin`'s
/// protocol and host): granted to a loopback `http(s)` origin, which in a
/// Civet tab is a dev server, on this Mac or a host's port forwarded to the
/// same local port; denied to everything else (no prompt: the tab is for
/// dev servers, and a stray page never gets the microphone).
pub fn media_decision(protocol: &str, host: &str) -> MediaDecision {
    let web = matches!(protocol.to_ascii_lowercase().as_str(), "http" | "https");
    if web && is_loopback_host(host) {
        MediaDecision::Grant
    } else {
        MediaDecision::Deny
    }
}

/// `NSURLErrorDomain`.
pub const URL_ERROR_DOMAIN: &str = "NSURLErrorDomain";
/// `WebKitErrorDomain`.
pub const WEBKIT_ERROR_DOMAIN: &str = "WebKitErrorDomain";

/// A failed load as WebKit reports it (`NSError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadFailure {
    /// The URL that failed (`NSURLErrorFailingURLStringErrorKey`), if known.
    pub url: Option<String>,
    pub domain: String,
    pub code: i64,
    /// `localizedDescription`.
    pub message: String,
}

/// Whether a failure is worth an error page. Not: a load cancelled by
/// another (`NSURLErrorCancelled`, -999), "frame load interrupted" (102:
/// a download or a policy change), or a plug-in taking over (204).
pub fn shows_error(f: &LoadFailure) -> bool {
    match f.domain.as_str() {
        URL_ERROR_DOMAIN => f.code != -999,
        WEBKIT_ERROR_DOMAIN => !matches!(f.code, 102 | 204),
        _ => true,
    }
}

/// The error page's headline and hint for a failure.
pub fn error_text(f: &LoadFailure) -> (String, Option<&'static str>) {
    let place = f
        .url
        .as_deref()
        .map(host_label)
        .unwrap_or_else(|| "the page".into());
    if f.domain == URL_ERROR_DOMAIN {
        match f.code {
            // Cannot connect / connection lost / timed out / refused.
            -1004 | -1005 | -1001 => {
                return (
                    format!("Nothing answered at {place}"),
                    Some("Is the server running? A forwarded port needs it listening on the host."),
                );
            }
            -1003 => return (format!("Can't find {place}"), None),
            -1206..=-1200 => {
                return (
                    format!("Can't open {place} securely"),
                    Some("Dev servers usually serve http://, not https://."),
                );
            }
            -1009 => return ("You're offline".into(), None),
            _ => {}
        }
    }
    (format!("Couldn't load {place}"), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_and_dev_hosts_become_http_urls() {
        let n = |s| normalize_url_input(s);
        assert_eq!(n("3000").as_deref(), Some("http://localhost:3000"));
        assert_eq!(n(" :5173 ").as_deref(), Some("http://localhost:5173"));
        assert_eq!(
            n("3000/login/callback?code=1").as_deref(),
            Some("http://localhost:3000/login/callback?code=1")
        );
        assert_eq!(n(":3000#top").as_deref(), Some("http://localhost:3000#top"));
        assert_eq!(
            n("localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(
            n("localhost:3000/login?x=1").as_deref(),
            Some("http://localhost:3000/login?x=1")
        );
        assert_eq!(n("localhost").as_deref(), Some("http://localhost"));
        assert_eq!(
            n("127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(n("[::1]:3000").as_deref(), Some("http://[::1]:3000"));
        assert_eq!(n("app.localhost").as_deref(), Some("http://app.localhost"));
        assert_eq!(n("devbox:8000").as_deref(), Some("http://devbox:8000"));
    }

    #[test]
    fn urls_with_a_scheme_load_as_typed() {
        let n = |s| normalize_url_input(s);
        assert_eq!(
            n("https://example.com/a").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            n("http://localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(n("about:blank").as_deref(), Some("about:blank"));
    }

    #[test]
    fn other_hosts_get_https_and_words_are_nothing() {
        let n = |s| normalize_url_input(s);
        assert_eq!(n("example.com").as_deref(), Some("https://example.com"));
        assert_eq!(n("docs.rs/gpui").as_deref(), Some("https://docs.rs/gpui"));
        assert_eq!(n(""), None);
        assert_eq!(n("   "), None);
        assert_eq!(n("hello world"), None);
        assert_eq!(n("intranet"), None);
        assert_eq!(n("0"), None);
        assert_eq!(n("70000"), None);
    }

    #[test]
    fn web_urls_split_into_origin_parts() {
        let u = parse_web_url("http://LocalHost:3000/login/callback?code=1").unwrap();
        assert_eq!(u.scheme, "http");
        assert_eq!(u.host, "localhost");
        assert_eq!(u.port, 3000);
        assert_eq!(u.rest, "/login/callback?code=1");
        assert_eq!(u.origin(), "http://localhost:3000");
        assert!(u.is_loopback());
        assert_eq!(
            origin_of("https://example.com/").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            origin_of("http://example.com:80").as_deref(),
            Some("http://example.com")
        );
        assert_eq!(
            origin_of("http://[::1]:5173/").as_deref(),
            Some("http://[::1]:5173")
        );
        assert_eq!(parse_web_url("about:blank"), None);
        assert_eq!(parse_web_url("ftp://x"), None);
        assert_eq!(parse_web_url("http://"), None);
        assert_eq!(parse_web_url("http://host:99999/"), None);
    }

    #[test]
    fn loopback_hosts() {
        for h in [
            "localhost",
            "127.0.0.1",
            "127.1.2.3",
            "0.0.0.0",
            "::1",
            "[::1]",
            "a.localhost",
        ] {
            assert!(is_loopback_host(h), "{h}");
        }
        for h in [
            "example.com",
            "devbox",
            "10.0.0.1",
            "localhost.example.com",
            "127.attacker.example",
            "127.0.0.1.example.com",
            "127.0.0",
        ] {
            assert!(!is_loopback_host(h), "{h}");
        }
    }

    #[test]
    fn tabs_are_titled_by_the_page_else_host_and_port() {
        assert_eq!(tab_title(Some("Videa"), "http://localhost:3000"), "Videa");
        assert_eq!(
            tab_title(Some("  "), "http://localhost:3000"),
            "localhost:3000"
        );
        assert_eq!(
            tab_title(None, "http://localhost:5173/a/b?q#x"),
            "localhost:5173"
        );
        assert_eq!(host_label("https://example.com"), "example.com");
        assert_eq!(host_label("about:blank"), "about:blank");
    }

    #[test]
    fn the_local_port_must_equal_the_remote_one() {
        assert_eq!(forward_plan(true, None, 3000), ForwardPlan::Direct);
        assert_eq!(forward_plan(true, Some(3001), 3000), ForwardPlan::Direct);
        assert_eq!(forward_plan(false, None, 3000), ForwardPlan::Forward);
        assert_eq!(forward_plan(false, Some(3000), 3000), ForwardPlan::Reuse);
        assert_eq!(
            forward_plan(false, Some(3001), 3000),
            ForwardPlan::Conflict { local: 3001 }
        );
    }

    #[test]
    fn wildcard_hosts_load_as_localhost() {
        // On this Mac: as written, but the wildcards.
        let l = |u: &str| local_browser_url(&parse_web_url(u).unwrap(), false);
        assert_eq!(l("http://0.0.0.0:3000"), "http://localhost:3000/");
        assert_eq!(l("http://[::]:3000/a?b"), "http://localhost:3000/a?b");
        assert_eq!(l("http://localhost:5173/x"), "http://localhost:5173/x");
        assert_eq!(l("http://127.0.0.1:8080/"), "http://127.0.0.1:8080/");
        assert_eq!(l("https://[::1]:8443/"), "https://[::1]:8443/");
        assert_eq!(l("http://127.0.0.2:8080/"), "http://127.0.0.2:8080/");
        // Forwarded: where the forward listens (127.0.0.1).
        let f = |u: &str| local_browser_url(&parse_web_url(u).unwrap(), true);
        assert_eq!(f("http://0.0.0.0:3000"), "http://localhost:3000/");
        assert_eq!(f("http://localhost:3000/a"), "http://localhost:3000/a");
        assert_eq!(f("http://127.0.0.1:3000/"), "http://127.0.0.1:3000/");
        assert_eq!(f("https://[::1]:8443/x"), "https://localhost:8443/x");
        assert_eq!(f("http://127.0.0.2:8080/"), "http://localhost:8080/");
        assert_eq!(f("http://app.localhost:3000/"), "http://localhost:3000/");
    }

    #[test]
    fn only_dev_server_links_open_in_civet() {
        for u in [
            "http://localhost:3000/",
            "http://127.0.0.1:8080/x",
            "http://0.0.0.0:5173",
            "https://localhost:8443",
            "http://[::1]:3000/",
        ] {
            assert!(opens_in_civet(u), "{u}");
        }
        for u in [
            "https://example.com",
            "http://10.0.0.2:3000",
            "file:///tmp/x",
            "mailto:a@b.c",
            "localhost:3000",
        ] {
            assert!(!opens_in_civet(u), "{u}");
        }
    }

    #[test]
    fn tabs_are_reused_by_origin() {
        let tabs = [
            (1, "http://localhost:3000/login"),
            (2, "http://localhost:5173/"),
            (3, "about:blank"),
        ];
        assert_eq!(
            tab_on_same_origin(&tabs, "http://localhost:5173/a"),
            Some(2)
        );
        assert_eq!(tab_on_same_origin(&tabs, "http://LOCALHOST:3000"), Some(1));
        assert_eq!(tab_on_same_origin(&tabs, "https://localhost:3000"), None);
        assert_eq!(tab_on_same_origin(&tabs, "http://127.0.0.1:3000"), None);
        assert_eq!(tab_on_same_origin(&tabs, "about:blank"), None);
        assert!(same_page("http://localhost:3000", "http://localhost:3000/"));
        assert!(same_page(
            "http://localhost:3000#/home",
            "http://localhost:3000/#/home"
        ));
        assert!(!same_page(
            "http://localhost:3000/#/home",
            "http://localhost:3000/#/login"
        ));
        assert!(!same_page(
            "http://localhost:3000/a#x",
            "http://localhost:3000/a"
        ));
        assert!(!same_page(
            "http://localhost:3000/a",
            "http://localhost:3000/b"
        ));
        assert!(!same_page(
            "http://localhost:3000/?q=1",
            "http://localhost:3000/"
        ));
    }

    #[test]
    fn each_host_and_state_dir_has_its_own_store() {
        let a = data_store_id("/Users/me/.civet", "devbox");
        assert_eq!(a, data_store_id("/Users/me/.civet", "devbox"), "stable");
        assert_ne!(a, data_store_id("/Users/me/.civet", "local"));
        assert_ne!(a, data_store_id("/Users/me/.civet-dev", "devbox"));
        assert_ne!(a, data_store_id("/tmp/scratch/state", "devbox"));
        // No ambiguity between the parts.
        assert_ne!(data_store_id("a", "bc"), data_store_id("ab", "c"));
        // A version 8 UUID; the exact bytes never change between releases
        // (they name the store on disk).
        assert_eq!(a[6] >> 4, 8);
        assert_eq!(a[8] >> 6, 0b10);
        assert_eq!(
            data_store_id("/Users/me/.civet", "devbox"),
            data_store_id(&String::from("/Users/me/.civet"), &String::from("devbox"))
        );
    }

    #[test]
    fn dev_runs_keep_browser_data_in_memory() {
        let real = data_store(false, false, "/Users/me/.civet", "h");
        assert!(real.persistent);
        let dev = data_store(true, false, "/tmp/s/state", "h");
        assert!(!dev.persistent);
        assert_ne!(dev.id, real.id);
        let opted = data_store(true, true, "/tmp/s/state", "h");
        assert!(opted.persistent);
        assert_eq!(opted.id, dev.id);
    }

    #[test]
    fn only_dev_servers_get_the_microphone() {
        use MediaDecision::*;
        assert_eq!(media_decision("http", "localhost"), Grant);
        assert_eq!(media_decision("https", "127.0.0.1"), Grant);
        assert_eq!(media_decision("HTTP", "LOCALHOST"), Grant);
        assert_eq!(media_decision("http", "::1"), Grant);
        assert_eq!(media_decision("http", "app.localhost"), Grant);
        assert_eq!(media_decision("https", "example.com"), Deny);
        assert_eq!(media_decision("http", "10.0.0.5"), Deny);
        assert_eq!(media_decision("https", "127.attacker.example"), Deny);
        assert_eq!(media_decision("file", "localhost"), Deny);
        assert_eq!(media_decision("http", ""), Deny);
    }

    fn failure(domain: &str, code: i64) -> LoadFailure {
        LoadFailure {
            url: Some("http://localhost:3000/".into()),
            domain: domain.into(),
            code,
            message: "x".into(),
        }
    }

    #[test]
    fn cancelled_loads_get_no_error_page() {
        assert!(!shows_error(&failure(URL_ERROR_DOMAIN, -999)));
        assert!(!shows_error(&failure(WEBKIT_ERROR_DOMAIN, 102)));
        assert!(shows_error(&failure(URL_ERROR_DOMAIN, -1004)));
        assert!(shows_error(&failure("Other", 1)));
    }

    #[test]
    fn nothing_listening_reads_plainly() {
        let (title, hint) = error_text(&failure(URL_ERROR_DOMAIN, -1004));
        assert_eq!(title, "Nothing answered at localhost:3000");
        assert!(hint.is_some());
        let (title, _) = error_text(&failure(WEBKIT_ERROR_DOMAIN, 1));
        assert_eq!(title, "Couldn't load localhost:3000");
    }
}
