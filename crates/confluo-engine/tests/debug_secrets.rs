//! A panic message or a log line may print any value with `{:?}`: none of the types that carry a
//! login, a cookie or a password writes it out.

use confluo_engine::Spec;
use confluo_engine::http::RequestOptions;
use confluo_engine::manager::{NewDownload, ProxySettings};
use confluo_engine::proxy::{Choice, Proxies, ProxyTarget};

const COOKIE: &str = "session=hunter2-cookie";
const BEARER: &str = "Bearer hunter2-token";
const LOGIN: &str = "hunter2-login";

fn headers() -> Vec<(String, String)> {
    vec![("Cookie".into(), COOKIE.into()), ("Authorization".into(), BEARER.into())]
}

fn clean(text: &str) {
    for secret in [COOKIE, BEARER, LOGIN, "hunter2", "aHVudGVyMg", "YWxpY2U6"] {
        assert!(!text.contains(secret), "{secret} is in: {text}");
    }
}

#[test]
fn no_type_that_holds_a_login_writes_it_out() {
    let url = format!("https://alice:{LOGIN}@files.example.com/a.zip?token=hunter2-query");
    let spec = Spec {
        urls: vec![url::Url::parse(&url).unwrap()],
        dir: ".".into(),
        file_name: None,
        headers: headers(),
        checksum: None,
        minisign_key: None,
    };
    let shown = format!("{spec:?}");
    clean(&shown);
    assert!(
        shown.contains("Cookie") && shown.contains("files.example.com"),
        "still says what it is: {shown}"
    );

    let new = NewDownload { urls: vec![url.clone()], headers: headers(), ..Default::default() };
    clean(&format!("{new:?}"));

    let options = RequestOptions {
        headers: headers(),
        secrets_for: Some(url::Url::parse(&url).unwrap()),
        ..RequestOptions::default()
    };
    clean(&format!("{options:?}"));

    let proxy = ProxySettings {
        url: format!("http://alice:{LOGIN}@proxy.example:3128"),
        sealed_password: Some("aHVudGVyMg==".into()),
        ..Default::default()
    };
    clean(&format!("{proxy:?}"));

    // The proxy itself, alone and inside what holds it.
    let target = ProxyTarget::parse(&format!("http://alice:{LOGIN}@proxy.example:3128")).unwrap();
    clean(&format!("{target:?}"));
    clean(&format!("{:?}", Proxies::fixed(target.clone(), vec![])));
    clean(&format!("{:?}", Choice::Through(target)));
}
