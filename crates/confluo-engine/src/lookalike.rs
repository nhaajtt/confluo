//! Look-alike addresses: a name written with letters of other alphabets so that it reads like a
//! well-known one ("paypal" with a Cyrillic "a"). It speaks only for that: a name with letters
//! outside the Latin alphabet whose look-alike skeleton equals a well-known name it is not, or
//! differs from it by one letter when it mixes alphabets. Honest names in any alphabet, with
//! accents or without, pass in silence; so do plain ASCII names (a typo is not a disguise).

const WELL_KNOWN: &[&str] = &[
    "google",
    "youtube",
    "gmail",
    "facebook",
    "instagram",
    "whatsapp",
    "messenger",
    "twitter",
    "linkedin",
    "microsoft",
    "outlook",
    "office",
    "onedrive",
    "windows",
    "skype",
    "xbox",
    "bing",
    "apple",
    "icloud",
    "itunes",
    "amazon",
    "paypal",
    "ebay",
    "netflix",
    "spotify",
    "github",
    "gitlab",
    "bitbucket",
    "cloudflare",
    "dropbox",
    "adobe",
    "steampowered",
    "steamcommunity",
    "discord",
    "reddit",
    "wikipedia",
    "yahoo",
    "telegram",
    "signal",
    "tiktok",
    "twitch",
    "pinterest",
    "snapchat",
    "zoom",
    "slack",
    "notion",
    "openai",
    "anthropic",
    "mozilla",
    "firefox",
    "ubuntu",
    "debian",
    "nvidia",
    "intel",
    "samsung",
    "huawei",
    "binance",
    "coinbase",
    "blockchain",
    "metamask",
    "kraken",
    "stripe",
    "wellsfargo",
    "bankofamerica",
    "chase",
    "citibank",
    "capitalone",
    "americanexpress",
    "mastercard",
    "visa",
    "usps",
    "fedex",
    "dhl",
    "ups",
    "walmart",
    "target",
    "bestbuy",
    "alibaba",
    "aliexpress",
    "taobao",
    "baidu",
    "yandex",
    "vk",
    "ozon",
    "booking",
    "airbnb",
    "uber",
    "tesla",
    "oracle",
    "ibm",
    "cisco",
    "vmware",
    "docker",
    "npmjs",
    "pypi",
    "crates",
    "rust-lang",
    "python",
    "nodejs",
    "wordpress",
    "shopify",
    "godaddy",
    "namecheap",
    "protonmail",
    "tutanota",
    "paypalobjects",
    "epicgames",
    "roblox",
    "minecraft",
    "blizzard",
    "origin",
    "ubisoft",
    "playstation",
    "nintendo",
    "hbo",
    "disney",
    "hulu",
    "vimeo",
    "medium",
    "quora",
    "tumblr",
    "imgur",
    "stackoverflow",
    "stackexchange",
    "gitlab",
    "atlassian",
    "trello",
    "asana",
    "salesforce",
    "hubspot",
    "mailchimp",
    "zendesk",
    "intuit",
    "quickbooks",
    "turbotax",
    "irs",
    "gov",
    "paypay",
    "revolut",
    "wise",
    "monzo",
    "n26",
    "klarna",
    "venmo",
    "cashapp",
    "zelle",
    "robinhood",
];

/// What a look-alike was found to imitate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lookalike {
    /// The name as people see it.
    pub shown: String,
    /// The same name in plain letters and digits (`xn--...`), which cannot be mistaken for another.
    pub plain: String,
    /// The well-known name it reads like.
    pub imitates: &'static str,
}

impl Lookalike {
    pub fn sentence(&self) -> String {
        format!(
            "The address {} is written with letters of other alphabets and reads like {}; spelled out it is {}.",
            self.shown, self.imitates, self.plain
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Script {
    Latin,
    Other,
}

fn is_latin(c: char) -> bool {
    c.is_ascii_alphabetic()
        || matches!(c, '\u{00C0}'..='\u{024F}' | '\u{1E00}'..='\u{1EFF}') && c.is_alphabetic()
}

/// The letter a character looks like, for characters that are not plain ASCII.
fn looks_like(c: char) -> Option<char> {
    Some(match c {
        // Cyrillic
        'а' => 'a',
        'е' => 'e',
        'к' => 'k',
        'м' => 'm',
        'н' => 'h',
        'о' => 'o',
        'р' => 'p',
        'с' => 'c',
        'т' => 't',
        'у' => 'y',
        'х' => 'x',
        'і' => 'i',
        'ї' => 'i',
        'ј' => 'j',
        'ѕ' => 's',
        'ԁ' => 'd',
        'ԛ' => 'q',
        'ԝ' => 'w',
        'һ' => 'h',
        'ӏ' => 'l',
        'ԍ' => 'g',
        'ѵ' => 'v',
        'ғ' => 'f',
        'ӓ' => 'a',
        'ё' => 'e',
        'ү' => 'y',
        // Greek
        'α' => 'a',
        'ε' => 'e',
        'ι' => 'i',
        'κ' => 'k',
        'ν' => 'v',
        'ο' => 'o',
        'ρ' => 'p',
        'τ' => 't',
        'υ' => 'u',
        'χ' => 'x',
        'γ' => 'y',
        'ϲ' => 'c',
        'ϳ' => 'j',
        'ω' => 'w',
        'ӽ' => 'x',
        // Armenian and others
        'օ' => 'o',
        'ս' => 'u',
        'ո' => 'n',
        'ց' => 'g',
        'ք' => 'p',
        'հ' => 'h',
        'ա' => 'w',
        'ԑ' => 'e',
        'ѐ' => 'e',
        // Latin letters made to look different
        'ı' => 'i',
        'ɩ' => 'i',
        'ɡ' => 'g',
        'ℓ' => 'l',
        'ⅼ' => 'l',
        'ⅰ' => 'i',
        'ⅿ' => 'm',
        'ⅾ' => 'd',
        'ƒ' => 'f',
        'ɑ' => 'a',
        'ɢ' => 'g',
        'ʏ' => 'y',
        'ꞵ' => 'b',
        'ø' => 'o',
        'ł' => 'l',
        'đ' => 'd',
        'ħ' => 'h',
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'č' | 'ĉ' | 'ċ' => 'c',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ĩ' => 'i',
        'ñ' | 'ń' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ō' | 'ő' => 'o',
        'ś' | 'š' | 'ş' | 'ș' => 's',
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' | 'ų' => 'u',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ž' | 'ż' => 'z',
        'ď' => 'd',
        'ğ' => 'g',
        'ť' | 'ţ' | 'ț' => 't',
        'ř' | 'ŕ' => 'r',
        // Full-width letters and digits
        '\u{FF41}'..='\u{FF5A}' => char::from(b'a' + (c as u32 - 0xFF41) as u8),
        '\u{FF10}'..='\u{FF19}' => char::from(b'0' + (c as u32 - 0xFF10) as u8),
        _ => return None,
    })
}

fn script_of(c: char) -> Option<Script> {
    if !c.is_alphabetic() {
        return None;
    }
    Some(if is_latin(c) { Script::Latin } else { Script::Other })
}

fn distance_is_one(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > 1 || a == b {
        return false;
    }
    let (mut i, mut j, mut edits) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            i += 1;
            j += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return false;
        }
        match a.len().cmp(&b.len()) {
            std::cmp::Ordering::Greater => i += 1,
            std::cmp::Ordering::Less => j += 1,
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
            }
        }
    }
    edits + (a.len() - i) + (b.len() - j) == 1
}

/// Judges one label (the part between two dots, already in Unicode, lower case).
fn label_imitates(label: &str) -> Option<&'static str> {
    if label.is_ascii() {
        return None;
    }
    let mut scripts = label.chars().filter_map(script_of);
    let first = scripts.next();
    let mixed = scripts.any(|s| Some(s) != first);
    let skeleton: String =
        label.chars().map(|c| if c.is_ascii() { c } else { looks_like(c).unwrap_or(c) }).collect();
    // A name that still holds letters with no look-alike is not a disguise of a plain Latin name.
    if !skeleton.is_ascii() {
        return None;
    }
    WELL_KNOWN
        .iter()
        .copied()
        .find(|k| *k == skeleton || (mixed && skeleton.chars().count() >= 6 && distance_is_one(&skeleton, k)))
}

/// Looks at a host name (as written in an address, possibly in punycode).
pub fn check_host(host: &str) -> Option<Lookalike> {
    let host = host.trim().trim_matches(['[', ']']).trim_end_matches('.');
    if host.is_empty() || host.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    let (shown, status) = idna::domain_to_unicode(&host.to_lowercase());
    if status.is_err() {
        return None;
    }
    if shown.is_ascii() {
        return None;
    }
    let labels: Vec<&str> = shown.split('.').collect();
    // The last label is the top-level domain.
    let upto = labels.len().saturating_sub(1).max(1);
    labels[..upto].iter().find_map(|l| label_imitates(l)).map(|imitates| Lookalike {
        shown: shown.clone(),
        plain: idna::domain_to_ascii(&host.to_lowercase()).unwrap_or_default(),
        imitates,
    })
}
