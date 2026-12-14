//! Stores that publish a hash of each file in their own index: Hugging Face, GitHub
//! releases, PyPI and npm. A link to one of their download hosts is turned into the
//! address of that store's own API, and the answer is read for the one file.
//!
//! The answers are hostile text: size-limited by the caller, parsed as JSON, and a hash is
//! taken only from the entry whose file name is exactly the one downloaded.

use serde_json::Value;
use url::Url;

use crate::hash::{Algorithm, Checksum};

/// Which store, for the words under the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    HuggingFace,
    GitHub,
    PyPi,
    Npm,
}

impl Store {
    pub fn name(self) -> &'static str {
        match self {
            Store::HuggingFace => "Hugging Face",
            Store::GitHub => "GitHub",
            Store::PyPi => "PyPI",
            Store::Npm => "the npm registry",
        }
    }
}

/// What to ask a store, and what to look for in the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub store: Store,
    pub api: Url,
    /// The name the answer must give the file under.
    pub file: String,
    /// For Hugging Face: the whole path inside the repository.
    pub path: String,
}

fn segs(url: &Url) -> Vec<String> {
    url.path_segments()
        .map(|s| {
            s.map(|p| percent_encoding::percent_decode_str(p).decode_utf8_lossy().into_owned()).collect()
        })
        .unwrap_or_default()
}

const KEEP: &percent_encoding::AsciiSet =
    &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, KEEP).to_string()
}

fn plain(s: &str) -> bool {
    !s.is_empty() && s.len() <= 200 && !s.contains(['/', '\\', '?', '#', '\0']) && s != "." && s != ".."
}

/// The store a link belongs to and the address of its index, or `None`.
pub fn plan(url: &Url) -> Option<Plan> {
    if url.scheme() != "https" || url.port().is_some() {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let s = segs(url);
    match host.as_str() {
        "huggingface.co" => {
            // /{org}/{repo}/resolve/{rev}/{path...}, or /datasets/{org}/{repo}/resolve/..., /spaces/...
            let (kind, rest) = match s.first().map(String::as_str) {
                Some("datasets") => ("datasets", &s[1..]),
                Some("spaces") => ("spaces", &s[1..]),
                _ => ("models", &s[..]),
            };
            let parts: Vec<&str> = rest.iter().map(String::as_str).collect();
            // Old repositories have no owner: /gpt2/resolve/main/config.json.
            let (name, path, rev) = match parts.as_slice() {
                [org, repo, "resolve", rev, path @ ..] => (format!("{}/{}", enc(org), enc(repo)), path, *rev),
                [repo, "resolve", rev, path @ ..] => (enc(repo), path, *rev),
                _ => return None,
            };
            if path.is_empty()
                || !plain(rev)
                || !parts.iter().take_while(|p| **p != "resolve").all(|p| plain(p))
                || !path.iter().all(|p| plain(p))
            {
                return None;
            }
            let full = path.join("/");
            let dir = path[..path.len() - 1].join("/");
            let mut api = format!("https://huggingface.co/api/{kind}/{name}/tree/{}", enc(rev));
            if !dir.is_empty() {
                api.push('/');
                api.push_str(&path[..path.len() - 1].iter().map(|p| enc(p)).collect::<Vec<_>>().join("/"));
            }
            Some(Plan {
                store: Store::HuggingFace,
                api: Url::parse(&api).ok()?,
                file: path.last()?.to_string(),
                path: full,
            })
        }
        "github.com" => {
            let parts: Vec<&str> = s.iter().map(String::as_str).collect();
            // .../releases/download/<tag>/<file>, or .../releases/latest/download/<file>.
            let (owner, repo, tag, asset) = match parts.as_slice() {
                [owner, repo, "releases", "download", tag, asset] => (*owner, *repo, Some(*tag), *asset),
                [owner, repo, "releases", "latest", "download", asset] => (*owner, *repo, None, *asset),
                _ => return None,
            };
            if ![owner, repo, tag.unwrap_or("x"), asset].iter().all(|p| plain(p)) {
                return None;
            }
            let api = match tag {
                Some(tag) => format!(
                    "https://api.github.com/repos/{}/{}/releases/tags/{}",
                    enc(owner),
                    enc(repo),
                    enc(tag)
                ),
                None => format!("https://api.github.com/repos/{}/{}/releases/latest", enc(owner), enc(repo)),
            };
            Some(Plan {
                store: Store::GitHub,
                api: Url::parse(&api).ok()?,
                file: asset.into(),
                path: String::new(),
            })
        }
        "files.pythonhosted.org" => {
            let file = s.last()?.clone();
            if s.first().map(String::as_str) != Some("packages") || !plain(&file) {
                return None;
            }
            let (name, version) = pypi_name_version(&file)?;
            let api = format!("https://pypi.org/pypi/{}/{}/json", enc(&name), enc(&version));
            Some(Plan { store: Store::PyPi, api: Url::parse(&api).ok()?, file, path: String::new() })
        }
        "registry.npmjs.org" => {
            // /{name}/-/{base}-{version}.tgz or /@scope/{name}/-/{base}-{version}.tgz
            let parts: Vec<&str> = s.iter().map(String::as_str).collect();
            let (name, file) = match parts.as_slice() {
                [n, "-", f] => ((*n).to_string(), (*f).to_string()),
                [sc, n, "-", f] if sc.starts_with('@') => (format!("{sc}/{n}"), (*f).to_string()),
                _ => return None,
            };
            let base = name.rsplit('/').next()?;
            let version = file.strip_prefix(base)?.strip_prefix('-')?.strip_suffix(".tgz")?;
            if !plain(version) || name.len() > 214 || name.contains("..") {
                return None;
            }
            let api = format!("https://registry.npmjs.org/{}/{}", name.replacen('/', "%2F", 1), enc(version));
            Some(Plan { store: Store::Npm, api: Url::parse(&api).ok()?, file, path: String::new() })
        }
        _ => None,
    }
}

/// `(project, version)` from a wheel or source archive file name.
fn pypi_name_version(file: &str) -> Option<(String, String)> {
    if let Some(stem) = file.strip_suffix(".whl") {
        let mut p = stem.split('-');
        let (n, v) = (p.next()?, p.next()?);
        return Some((n.replace('_', "-").to_ascii_lowercase(), v.to_string()));
    }
    let stem = [".tar.gz", ".zip", ".tar.bz2", ".tar.xz"].iter().find_map(|e| file.strip_suffix(e))?;
    let (n, v) = stem.rsplit_once('-')?;
    Some((n.replace('_', "-").to_ascii_lowercase(), v.to_string()))
}

fn sha256_hex(s: &str) -> Option<Checksum> {
    let h = s.strip_prefix("sha256:").unwrap_or(s);
    (h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| Checksum { algorithm: Algorithm::Sha256, hex: h.to_ascii_lowercase() })
}

/// The hash the store's answer gives for the planned file.
pub fn hash_in(plan: &Plan, body: &[u8]) -> Option<Checksum> {
    let v: Value = serde_json::from_slice(body).ok()?;
    match plan.store {
        Store::HuggingFace => {
            let hits: Vec<&Value> = v
                .as_array()?
                .iter()
                .filter(|e| {
                    e["path"].as_str() == Some(plan.path.as_str()) && e["type"].as_str() == Some("file")
                })
                .collect();
            let [entry] = hits[..] else { return None };
            // Only a file kept in LFS has a SHA-256 of its content; the plain `oid` is a
            // git object id, which is not a hash of the file.
            sha256_hex(entry["lfs"]["oid"].as_str()?)
        }
        Store::GitHub => {
            let hits: Vec<&Value> = v["assets"]
                .as_array()?
                .iter()
                .filter(|a| a["name"].as_str() == Some(plan.file.as_str()))
                .collect();
            let [asset] = hits[..] else { return None };
            let d = asset["digest"].as_str()?;
            d.starts_with("sha256:").then(|| sha256_hex(d)).flatten()
        }
        Store::PyPi => {
            let hits: Vec<&Value> = v["urls"]
                .as_array()?
                .iter()
                .filter(|a| a["filename"].as_str() == Some(plan.file.as_str()))
                .collect();
            let [f] = hits[..] else { return None };
            sha256_hex(f["digests"]["sha256"].as_str()?)
        }
        Store::Npm => {
            let tarball = v["dist"]["tarball"].as_str()?;
            if !tarball.ends_with(&format!("/{}", plan.file)) {
                return None;
            }
            if let Some(i) = v["dist"]["integrity"].as_str()
                && let Some(b64) = i.split(' ').find_map(|p| p.strip_prefix("sha512-"))
            {
                use base64::Engine as _;
                let raw = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
                if raw.len() == 64 {
                    return Some(Checksum { algorithm: Algorithm::Sha512, hex: crate::hash::hex(&raw) });
                }
            }
            let s = v["dist"]["shasum"].as_str()?;
            (s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| Checksum { algorithm: Algorithm::Sha1, hex: s.to_ascii_lowercase() })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(u: &str) -> Option<Plan> {
        plan(&Url::parse(u).unwrap())
    }

    #[test]
    fn links_to_a_store_become_that_stores_own_address() {
        let g = p("https://github.com/o/r/releases/download/v1.0/tool-x64.zip").unwrap();
        assert_eq!(g.api.as_str(), "https://api.github.com/repos/o/r/releases/tags/v1.0");
        let h = p("https://huggingface.co/org/m/resolve/main/onnx/model.onnx?download=true").unwrap();
        assert_eq!(h.api.host_str(), Some("huggingface.co"));
        assert!(h.api.path().ends_with("/tree/main/onnx"), "{}", h.api);
        assert_eq!(h.path, "onnx/model.onnx");
        let y =
            p("https://files.pythonhosted.org/packages/ab/cd/ef/Some_Pkg-1.2.3-py3-none-any.whl").unwrap();
        assert_eq!(y.api.as_str(), "https://pypi.org/pypi/some-pkg/1.2.3/json");
        let l = p("https://github.com/o/r/releases/latest/download/tool.zip").unwrap();
        assert_eq!(l.api.as_str(), "https://api.github.com/repos/o/r/releases/latest");
        assert_eq!(l.file, "tool.zip");
        let g2 = p("https://huggingface.co/gpt2/resolve/main/config.json").unwrap();
        assert_eq!(g2.api.as_str(), "https://huggingface.co/api/models/gpt2/tree/main");
        assert_eq!(g2.path, "config.json");
        let d2 = p("https://huggingface.co/datasets/squad/resolve/main/data/x.parquet").unwrap();
        assert_eq!(d2.api.as_str(), "https://huggingface.co/api/datasets/squad/tree/main/data");
        assert!(p("https://huggingface.co/gpt2/resolve/main/").is_none());
        let n = p("https://registry.npmjs.org/@sc/pkg/-/pkg-2.0.1.tgz").unwrap();
        assert_eq!(n.api.as_str(), "https://registry.npmjs.org/@sc%2Fpkg/2.0.1");
    }

    #[test]
    fn other_hosts_and_odd_links_are_not_stores() {
        assert!(p("http://github.com/o/r/releases/download/v1/x.zip").is_none());
        assert!(p("https://github.com.evil.example/o/r/releases/download/v1/x.zip").is_none());
        assert!(p("https://github.com/o/r/archive/main.zip").is_none());
        assert!(p("https://github.com:8443/o/r/releases/download/v1/x.zip").is_none());
        assert!(p("https://registry.npmjs.org/pkg/-/other-1.0.0.tgz").is_none());
    }

    #[test]
    fn github_digest_is_read_for_the_named_asset_only() {
        let g = p("https://github.com/o/r/releases/download/v1/b.zip").unwrap();
        let body = br#"{"assets":[{"name":"a.zip","digest":"sha256:1111111111111111111111111111111111111111111111111111111111111111"},
            {"name":"b.zip","digest":"sha256:2222222222222222222222222222222222222222222222222222222222222222"}]}"#;
        assert_eq!(hash_in(&g, body).unwrap().hex, "2".repeat(64));
        let none = br#"{"assets":[{"name":"b.zip","digest":null}]}"#;
        assert!(hash_in(&g, none).is_none());
        let dup = br#"{"assets":[{"name":"b.zip","digest":"sha256:1111111111111111111111111111111111111111111111111111111111111111"},{"name":"b.zip","digest":"sha256:2222222222222222222222222222222222222222222222222222222222222222"}]}"#;
        assert!(hash_in(&g, dup).is_none());
    }

    #[test]
    fn hugging_face_uses_the_lfs_hash_and_never_the_git_object_id() {
        let h = p("https://huggingface.co/o/m/resolve/main/model.safetensors").unwrap();
        let body = br#"[{"type":"file","path":"config.json","oid":"abc"},
            {"type":"file","path":"model.safetensors","oid":"def","lfs":{"oid":"3333333333333333333333333333333333333333333333333333333333333333","size":5}}]"#;
        assert_eq!(hash_in(&h, body).unwrap().hex, "3".repeat(64));
        let small = br#"[{"type":"file","path":"model.safetensors","oid":"def"}]"#;
        assert!(hash_in(&h, small).is_none());
    }

    #[test]
    fn pypi_and_npm_answers() {
        let y = p("https://files.pythonhosted.org/packages/a/b/pkg-1.0.tar.gz").unwrap();
        let body = br#"{"urls":[{"filename":"pkg-1.0-py3-none-any.whl","digests":{"sha256":"4444444444444444444444444444444444444444444444444444444444444444"}},
            {"filename":"pkg-1.0.tar.gz","digests":{"sha256":"5555555555555555555555555555555555555555555555555555555555555555"}}]}"#;
        assert_eq!(hash_in(&y, body).unwrap().hex, "5".repeat(64));
        let n = p("https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz").unwrap();
        let ok = br#"{"dist":{"tarball":"https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz","shasum":"6666666666666666666666666666666666666666"}}"#;
        let c = hash_in(&n, ok).unwrap();
        assert_eq!((c.algorithm, c.hex.len()), (Algorithm::Sha1, 40));
        let other = br#"{"dist":{"tarball":"https://registry.npmjs.org/pkg/-/pkg-9.9.9.tgz","shasum":"6666666666666666666666666666666666666666"}}"#;
        assert!(hash_in(&n, other).is_none());
        assert!(hash_in(&n, b"not json").is_none());
    }
}
