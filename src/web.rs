//! `web_fetch`: GET a URL and turn HTML into readable text.
use std::io::Read;
use std::net::IpAddr;
use std::time::Duration;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

const MAX_BODY: u64 = 3 * 1024 * 1024;

/// A fetched page: readable text for the model, and its title for people.
pub struct Page {
    pub text: String,
    pub title: Option<String>,
    pub source: String,
    pub body_limited: bool,
}

/// Finds where a site is, but not one on the user's own network: a page could
/// send the agent there (also by a redirect), and what's there may be private.
#[derive(Debug)]
struct Public(DefaultResolver);

impl Resolver for Public {
    fn resolve(&self, uri: &ureq::http::Uri, config: &ureq::config::Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let found = self.0.resolve(uri, config, timeout)?;
        if found.iter().any(|a| is_local(a.ip())) {
            return Err(ureq::Error::Other(format!("{} is on the user's own network, which web_fetch can't reach unless they set EZHARNESS_WEB_LOCAL=1", uri.host().unwrap_or("it")).into()));
        }
        Ok(found)
    }
}

pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            ip.is_private() || ip.is_loopback() || ip.is_link_local() || a == 0 || a >= 224
                || (a == 100 && (64..128).contains(&b)) || (a, b, c) == (192, 0, 0) || (a == 198 && matches!(b, 18 | 19))
        }
        IpAddr::V6(ip) => {
            let s = ip.segments();
            // One that stands for an IPv4 address.
            let v4 = ip.to_ipv4().or_else(|| (s[..6] == [0x64, 0xff9b, 0, 0, 0, 0]).then(|| ((u32::from(s[6]) << 16) | u32::from(s[7])).into()));
            ip.is_loopback() || ip.is_multicast() || s[0] & 0xfe00 == 0xfc00 || s[0] & 0xffc0 == 0xfe80 || v4.is_some_and(|ip| is_local(ip.into()))
        }
    }
}

pub fn fetch(url: &str, local: bool) -> Result<Page, String> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("only http:// and https:// URLs can be fetched".into());
    }
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .user_agent(concat!("Mozilla/5.0 (compatible; ezharness/", env!("CARGO_PKG_VERSION"), "; +terminal agent)"))
        .build();
    let agent = if local {
        config.into()
    } else {
        ureq::Agent::with_parts(config, DefaultConnector::default(), Public(DefaultResolver::default()))
    };
    let mut resp = agent.get(url).header("Accept", "text/html,application/xhtml+xml,text/plain,application/json;q=0.9,*/*;q=0.5").call().map_err(|e| format!("fetch failed: {e}"))?;
    let status = resp.status().as_u16();
    let ctype = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    let mut bytes = Vec::new();
    resp.body_mut().as_reader().take(MAX_BODY + 1).read_to_end(&mut bytes).map_err(|e| format!("reading body: {e}"))?;
    let body_limited = bytes.len() as u64 > MAX_BODY;
    bytes.truncate(MAX_BODY as usize);
    if bytes.iter().take(4096).filter(|b| **b == 0).count() > 2 && !ctype.contains("text") && !ctype.contains("json") {
        return Err(format!("{url} returned binary content ({ctype}); not shown"));
    }
    let raw = String::from_utf8_lossy(&bytes).into_owned();
    let looks_html = ctype.contains("html") || raw.trim_start().get(..200).unwrap_or(raw.trim_start()).to_ascii_lowercase().contains("<html") || raw.trim_start().starts_with("<!");
    let title = if looks_html { page_title(&raw) } else { None };
    let text = if looks_html { html_to_text(&raw) } else { raw };
    let head = format!("{url} → HTTP {status}{}\n\n", if ctype.is_empty() { String::new() } else { format!(" ({})", ctype.split(';').next().unwrap_or("")) });
    if status >= 400 {
        return Err(format!("{head}{}", text.chars().take(2000).collect::<String>()));
    }
    Ok(Page { text, title, source: head, body_limited })
}

/// The `<title>` of an HTML page, tidied: entities decoded, whitespace collapsed.
pub fn page_title(html: &str) -> Option<String> {
    let head = &html[..crate::session::floor_char(html, 200_000)];
    let lower = head.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open_end = start + lower[start..].find('>')? + 1;
    let close = open_end + lower[open_end..].find("</title")?;
    let t = decode_entities(&head[open_end..close]).split_whitespace().collect::<Vec<_>>().join(" ");
    (!t.is_empty()).then_some(t)
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        let end = after.find(';').filter(|&e| e <= 10);
        let Some(end) = end else {
            out.push('&');
            rest = &after[1..];
            continue;
        };
        let ent = &after[1..end];
        let rep: Option<String> = match ent {
            "amp" => Some("&".into()),
            "lt" => Some("<".into()),
            "gt" => Some(">".into()),
            "quot" => Some("\"".into()),
            "apos" | "#39" => Some("'".into()),
            "nbsp" => Some(" ".into()),
            "mdash" => Some("—".into()),
            "ndash" => Some("–".into()),
            "hellip" => Some("…".into()),
            "copy" => Some("©".into()),
            "rsquo" | "lsquo" => Some("'".into()),
            "rdquo" | "ldquo" => Some("\"".into()),
            e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32).map(String::from),
            e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32).map(String::from),
            _ => None,
        };
        match rep {
            Some(r) => {
                out.push_str(&r);
                rest = &after[end + 1..];
            }
            None => {
                out.push('&');
                rest = &after[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A small, forgiving HTML → text converter: drops scripts/styles, keeps
/// headings, paragraphs, list items, links and preformatted blocks.
pub fn html_to_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    // Prefer <main> or <article> when present: far less navigation noise.
    let (start, end) = ["<main", "<article"]
        .iter()
        .find_map(|tag| {
            let s = lower.find(tag)?;
            let close = format!("</{}", &tag[1..]);
            let e = lower.rfind(&close)?;
            (e > s).then_some((s, e))
        })
        .unwrap_or((0, html.len()));
    let html = &html[start..end];
    let lower = &lower[start..end];
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() / 3);
    let mut i = 0;
    let mut pre = 0usize;
    let mut href_stack: Vec<String> = Vec::new();
    // `a < b` is text: a tag has a letter, `/`, `!` or `?` next.
    let tag = |i: usize| bytes[i] == b'<' && bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?'));
    while i < bytes.len() {
        if tag(i) {
            // comments
            if lower[i..].starts_with("<!--") {
                i = lower[i..].find("-->").map(|e| i + e + 3).unwrap_or(bytes.len());
                continue;
            }
            let Some(close) = lower[i..].find('>') else { break };
            let tag_full = &lower[i + 1..i + close];
            let tag_orig = &html[i + 1..i + close];
            let closing = tag_full.starts_with('/');
            let name: String = tag_full.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
            i += close + 1;
            match name.as_str() {
                "script" | "style" | "noscript" | "svg" | "template" | "iframe" | "head" if !closing => {
                    let endtag = format!("</{name}");
                    i = lower[i..].find(&endtag).map(|e| i + e).unwrap_or(bytes.len());
                    if let Some(gt) = lower[i..].find('>') {
                        i += gt + 1;
                    }
                }
                "br" => out.push('\n'),
                "p" | "div" | "section" | "header" | "footer" | "tr" | "table" | "blockquote" | "figure" | "nav" | "aside" | "form" | "dl" | "dt" | "dd" => {
                    if !out.ends_with("\n\n") {
                        out.push_str(if closing { "\n" } else { "\n\n" });
                    }
                }
                "li" if !closing => out.push_str("\n- "),
                "td" | "th" if !closing => out.push_str(" | "),
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    if closing {
                        out.push_str("\n\n");
                    } else {
                        let level = name[1..].parse::<usize>().unwrap_or(2);
                        out.push_str("\n\n");
                        out.push_str(&"#".repeat(level));
                        out.push(' ');
                    }
                }
                "pre" => {
                    if closing {
                        pre = pre.saturating_sub(1);
                        out.push_str("\n```\n");
                    } else {
                        pre += 1;
                        out.push_str("\n```\n");
                    }
                }
                "code" if pre == 0 => out.push('`'),
                "a" => {
                    if closing {
                        if let Some(h) = href_stack.pop()
                            && !h.is_empty() && !h.starts_with('#') && !h.starts_with("javascript:") {
                                out.push_str(&format!(" ({h})"));
                            }
                    } else {
                        let href = attr(tag_orig, "href").unwrap_or_default();
                        href_stack.push(decode_entities(&href));
                    }
                }
                "img" => {
                    if let Some(alt) = attr(tag_orig, "alt").filter(|a| !a.trim().is_empty()) {
                        out.push_str(&format!("[image: {}]", decode_entities(&alt)));
                    }
                }
                "hr" => out.push_str("\n---\n"),
                _ => {}
            }
        } else {
            let next = (i + 1..bytes.len()).find(|n| tag(*n)).unwrap_or(bytes.len());
            let chunk = decode_entities(&html[i..next]);
            if pre > 0 {
                out.push_str(&chunk);
            } else {
                let mut last_space = out.ends_with(' ') || out.ends_with('\n');
                for c in chunk.chars() {
                    if c.is_whitespace() {
                        if !last_space {
                            out.push(' ');
                            last_space = true;
                        }
                    } else {
                        out.push(c);
                        last_space = false;
                    }
                }
            }
            i = next;
        }
    }
    // Tidy: trim lines, collapse 3+ blank lines.
    let mut tidy = String::with_capacity(out.len());
    let mut blank = 0;
    let mut in_pre = false;
    for line in out.lines() {
        if line.trim() == "```" {
            in_pre = !in_pre;
        }
        let l = if in_pre { line.trim_end() } else { line.trim() };
        if l.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        tidy.push_str(l);
        tidy.push('\n');
    }
    tidy.trim().to_string()
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(name) {
        let at = from + pos;
        let before_ok = at == 0 || lower.as_bytes()[at - 1].is_ascii_whitespace();
        let rest = &tag[at + name.len()..];
        let rest_trim = rest.trim_start();
        if before_ok && rest_trim.starts_with('=') {
            let v = rest_trim[1..].trim_start();
            let (q, body) = match v.chars().next() {
                Some(c @ ('"' | '\'')) => (Some(c), &v[1..]),
                _ => (None, v),
            };
            let end = match q {
                Some(c) => body.find(c).unwrap_or(body.len()),
                None => body.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(body.len()),
            };
            return Some(body[..end].to_string());
        }
        from = at + name.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_html() {
        let html = r#"<html><head><title>x</title><style>.a{}</style></head><body><nav>menu</nav><main><h1>Title &amp; more</h1><p>Hello <b>world</b>, see <a href="https://x.dev/doc">the docs</a>.</p><script>alert(1)</script><ul><li>one</li><li>two</li></ul><pre><code>fn main() {
    println!("hi");
}</code></pre></main></body></html>"#;
        let t = html_to_text(html);
        assert!(t.contains("# Title & more"), "{t}");
        assert!(t.contains("Hello world, see the docs (https://x.dev/doc)."), "{t}");
        assert!(t.contains("- one") && t.contains("- two"));
        assert!(t.contains("    println!(\"hi\");"), "{t}");
        assert!(!t.contains("alert") && !t.contains("menu"));
    }

    #[test]
    fn entities_and_attrs() {
        assert_eq!(decode_entities("a &lt;b&gt; &#65;&#x42; &bogus; &"), "a <b> AB &bogus; &");
        assert_eq!(attr(r#"a class="x" href='/y'"#, "href").as_deref(), Some("/y"));
        assert_eq!(attr("img alt=hello src=x", "alt").as_deref(), Some("hello"));
    }

    #[test]
    fn finds_page_titles() {
        assert_eq!(page_title("<html><head><TITLE lang=en>\n AMD &amp; Gorgon\n Halo </TITLE></head>").as_deref(), Some("AMD & Gorgon Halo"));
        assert_eq!(page_title("<html><body>no title</body>"), None);
        assert_eq!(page_title("<title>  </title>"), None);
    }

    #[test]
    fn stays_off_the_users_own_network() {
        for ip in ["127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.100.1.1", "0.0.0.0", "::1", "fd00::1", "fe80::1", "::ffff:127.0.0.1", "64:ff9b::7f00:1"] {
            assert!(is_local(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "172.32.0.1", "100.128.0.1", "2606:4700::1111", "::ffff:8.8.8.8"] {
            assert!(!is_local(ip.parse().unwrap()), "{ip}");
        }
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        assert!(fetch(&url, false).err().unwrap().contains("own network"));
    }

    #[test]
    fn rejects_other_schemes() {
        assert!(fetch("file:///etc/passwd", true).is_err());
    }

    #[test]
    fn a_less_than_sign_is_text() {
        let t = html_to_text("<html><body><p>if a < b and b <3 then stop</p><p>next 1<2</p></body></html>");
        assert!(t.contains("if a < b and b <3 then stop") && t.contains("next 1<2"), "{t}");
    }
}
