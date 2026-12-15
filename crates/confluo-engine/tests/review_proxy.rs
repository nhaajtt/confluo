//! Review: what the proxy settings do when the setting names a proxy Confluo cannot speak to.
//! A person who set a SOCKS or HTTPS proxy asked for "nothing leaves except through it".

use confluo_engine::proxy::{ProxyTarget, from_environment, from_list};
use url::Url;

fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    move |n| pairs.iter().find(|(k, _)| *k == n).map(|(_, v)| (*v).to_string())
}

/// `None` is what the engine reads as "connect directly". A setting that names a proxy that
/// cannot be used must not read the same as no setting at all (the typed-in setting is refused
/// outright: `Proxies::unusable`).
#[test]
fn review_a_socks_proxy_in_the_environment_is_taken_for_no_proxy() {
    let url = Url::parse("https://example.com/f.zip").unwrap();
    let nothing = from_environment(&url, env(&[]));
    for (name, value) in [
        ("ALL_PROXY", "socks5://127.0.0.1:9050"),
        ("HTTPS_PROXY", "socks5h://127.0.0.1:9050"),
        ("HTTPS_PROXY", "https://proxy.corp.example:8443"),
    ] {
        let got = from_environment(&url, |n| (n == name).then(|| value.to_string()));
        assert_ne!(got, nothing, "{name}={value} reads as no proxy: the download would leave directly");
    }
}

#[test]
fn review_a_socks_entry_in_the_windows_list_is_taken_for_no_proxy() {
    assert_ne!(
        from_list("socks=127.0.0.1:9050", true),
        from_list("", true),
        "a list that only names SOCKS reads as no proxy"
    );
}

/// The login of a proxy is kept inside `ProxyTarget`; its `Debug` text must not hold it.
#[test]
fn review_the_debug_text_of_a_proxy_holds_its_password() {
    let p = ProxyTarget::parse("http://alice:hunter2@proxy.corp.example:3128").unwrap();
    let shown = format!("{p:?}");
    // base64("alice:hunter2")
    assert!(!shown.contains("YWxpY2U6aHVudGVyMg=="), "Debug shows the login: {shown}");
}
