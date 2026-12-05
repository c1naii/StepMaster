//! Where a downloaded file came from. Browsers leave a "Zone.Identifier" mark next to the file
//! (HostUrl = the file's address, ReferrerUrl = the page); it is turned into a site key like
//! "pinterest.com" that auto-sort rules match. Telegram Desktop leaves no address, so its files
//! are recognised by their folder instead (see autosort.rs).
use std::path::Path;

pub const TELEGRAM: &str = "telegram";

/// Service addresses → the site people know (Pinterest serves pictures from pinimg.com…).
const ALIASES: &[(&str, &str)] = &[
    ("pinimg.com", "pinterest.com"),
    ("googleusercontent.com", "google.com"),
    ("gstatic.com", "google.com"),
    ("ggpht.com", "google.com"),
    ("usercontent.goog", "google.com"),
    ("ytimg.com", "youtube.com"),
    ("googlevideo.com", "youtube.com"),
    ("youtu.be", "youtube.com"),
    ("discordapp.com", "discord.com"),
    ("discordapp.net", "discord.com"),
    ("userapi.com", "vk.com"),
    ("vkuserphoto.ru", "vk.com"),
    ("vk.me", "vk.com"),
    ("vk.ru", "vk.com"),
    ("twimg.com", "x.com"),
    ("twitter.com", "x.com"),
    ("cdninstagram.com", "instagram.com"),
    ("tiktokcdn.com", "tiktok.com"),
    ("redd.it", "reddit.com"),
    ("telegram.org", TELEGRAM),
    ("t.me", TELEGRAM),
    ("telesco.pe", TELEGRAM),
];

const PRETTY: &[(&str, &str)] = &[
    ("pinterest.com", "Pinterest"),
    ("google.com", "Google"),
    ("youtube.com", "YouTube"),
    ("discord.com", "Discord"),
    ("vk.com", "VK"),
    ("x.com", "X"),
    ("instagram.com", "Instagram"),
    ("tiktok.com", "TikTok"),
    ("reddit.com", "Reddit"),
    (TELEGRAM, "Telegram"),
];

/// "cdn.i.pinimg.com" → "pinimg.com", "news.bbc.co.uk" → "bbc.co.uk".
fn registrable(host: &str) -> String {
    let labels: Vec<&str> = host.split('.').collect();
    let n = labels.len();
    if n <= 2 {
        return host.to_string();
    }
    let second = labels[n - 2];
    let keep = if labels[n - 1].len() == 2 && ["co", "com", "org", "net", "gov", "edu", "ac", "ne", "or", "go"].contains(&second) { 3 } else { 2 };
    labels[n - keep..].join(".")
}

fn canonical(host: &str) -> String {
    let r = registrable(host);
    ALIASES.iter().find(|(a, _)| *a == r).map(|(_, s)| s.to_string()).unwrap_or(r)
}

/// What the user typed or pasted → a site key. "https://www.Pinterest.com/pin/1", "pinterest.com",
/// "i.pinimg.com" → "pinterest.com". A bare word ("pinterest") stays a word: it matches any site
/// with that name (pinterest.com, pinterest.ru…). None = not a site.
pub fn normalize(input: &str) -> Option<String> {
    let s = input.trim().to_lowercase();
    if s == TELEGRAM || s == "телеграм" || s == "tg" {
        return Some(TELEGRAM.into());
    }
    let s = s.strip_prefix("blob:").unwrap_or(&s);
    if ["data:", "about:", "file:", "javascript:"].iter().any(|p| s.starts_with(p)) {
        return None;
    }
    let s = s.split_once("://").map(|(_, rest)| rest).unwrap_or(s);
    let host = s.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
    let host = host.split(':').next().unwrap_or("");
    let host = host.strip_prefix("www.").unwrap_or(host).trim_matches('.');
    let ok = !host.is_empty() && host.len() <= 100 && host.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '.') && !host.contains("..");
    if !ok {
        return None;
    }
    Some(if host.contains('.') { canonical(host) } else { host.to_string() })
}

/// Does a rule ("pinterest.com" or the bare word "pinterest") cover this site?
pub fn matches(rule: &str, site: &str) -> bool {
    if rule.contains('.') || rule == TELEGRAM {
        rule == site
    } else {
        site.split('.').next() == Some(rule)
    }
}

/// Folder name for a site: "Pinterest" for the well-known ones, the address for the rest.
pub fn pretty(site: &str) -> String {
    PRETTY.iter().find(|(s, _)| *s == site).map(|(_, p)| p.to_string()).unwrap_or_else(|| site.to_string())
}

/// A folder name that is safe on Windows; None if nothing usable is left.
pub fn folder_name(s: &str) -> Option<String> {
    let clean: String = s.chars().map(|c| if "<>:\"/\\|?*".contains(c) || c.is_control() { ' ' } else { c }).collect();
    let clean = clean.trim().trim_end_matches(['.', ' ']).chars().take(60).collect::<String>().trim().to_string();
    let base = clean.split('.').next().unwrap_or("").to_lowercase();
    let reserved = ["con", "prn", "aux", "nul"].contains(&base.as_str())
        || (base.len() == 4 && (base.starts_with("com") || base.starts_with("lpt")) && base.ends_with(|c: char| c.is_ascii_digit()));
    (!clean.is_empty() && !reserved).then_some(clean)
}

/// Sites a file came from, the page first, then the file's own address. Empty = unknown.
pub fn of_file(path: &Path) -> Vec<String> {
    let mut ads = path.as_os_str().to_os_string();
    ads.push(":Zone.Identifier");
    let Ok(text) = std::fs::read_to_string(&ads) else { return Vec::new() };
    let field = |name: &str| text.lines().find_map(|l| l.trim().strip_prefix(name)).and_then(normalize);
    let mut out: Vec<String> = Vec::new();
    for s in [field("ReferrerUrl="), field("HostUrl=")].into_iter().flatten() {
        if s.contains('.') && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_what_people_type() {
        let n = |s: &str| normalize(s);
        assert_eq!(n("https://www.Pinterest.com/pin/123?x=1").as_deref(), Some("pinterest.com"));
        assert_eq!(n("i.pinimg.com").as_deref(), Some("pinterest.com"));
        assert_eq!(n("pinterest").as_deref(), Some("pinterest"));
        assert_eq!(n("https://lh3.googleusercontent.com/a.jpg").as_deref(), Some("google.com"));
        assert_eq!(n("news.bbc.co.uk").as_deref(), Some("bbc.co.uk"));
        assert_eq!(n("blob:https://web.telegram.org/abc").as_deref(), Some("telegram"));
        assert_eq!(n("Телеграм").as_deref(), Some("telegram"));
        assert_eq!(n("https://user:pw@site.ru:8080/x").as_deref(), Some("site.ru"));
        assert_eq!(n("госуслуги.рф").as_deref(), Some("госуслуги.рф"));
        assert_eq!(n("data:image/png;base64,AAA"), None);
        assert_eq!(n("   "), None);
        assert_eq!(n("a b"), None);
    }

    #[test]
    fn rules_match_sites() {
        assert!(matches("pinterest", "pinterest.com"));
        assert!(matches("pinterest", "pinterest.ru"));
        assert!(matches("pinterest.com", "pinterest.com"));
        assert!(!matches("pinterest.com", "pinterest.ru"));
        assert!(!matches("google", "googlesyndication.com"));
        assert!(matches("telegram", "telegram"));
    }

    #[test]
    fn folder_names_are_safe() {
        assert_eq!(folder_name("Pinterest").as_deref(), Some("Pinterest"));
        assert_eq!(folder_name(" a/b:c? ").as_deref(), Some("a b c"));
        assert_eq!(folder_name("..."), None);
        assert_eq!(folder_name("CON"), None);
        assert_eq!(folder_name("com1.txt"), None);
        assert_eq!(folder_name("convertio.co").as_deref(), Some("convertio.co"));
    }

    #[test]
    fn reads_the_zone_mark() {
        let p = std::env::temp_dir().join(format!("sm-zone-{}.jpg", std::process::id()));
        std::fs::write(&p, b"x").unwrap();
        let mut ads = p.as_os_str().to_os_string();
        ads.push(":Zone.Identifier");
        std::fs::write(&ads, "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://www.pinterest.com/pin/1/\r\nHostUrl=https://i.pinimg.com/x.jpg\r\n").unwrap();
        assert_eq!(of_file(&p), vec!["pinterest.com".to_string()]);
        let _ = std::fs::remove_file(&p);
    }
}
