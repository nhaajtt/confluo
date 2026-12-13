//! The folder this program is in, on the user's PATH: the installer puts it there, the uninstaller
//! takes it away again.

/// `old` with `folder` at the end, or without it; `None` when it already is that way.
#[cfg(any(windows, test))]
fn changed(old: &str, folder: &str, wanted: bool) -> Option<String> {
    let plain = |s: &str| s.trim().trim_matches('"').trim_end_matches('\\').to_lowercase();
    let ours = |entry: &&str| plain(entry) == plain(folder);
    if old.split(';').any(|entry| ours(&entry)) == wanted {
        return None;
    }
    if !wanted {
        return Some(old.split(';').filter(|entry| !ours(entry)).collect::<Vec<_>>().join(";"));
    }
    let old = old.trim_end_matches(';');
    Some(if old.is_empty() { folder.to_owned() } else { format!("{old};{folder}") })
}

/// Changes the user's PATH in the registry. New terminals see it once the caller has announced the
/// change (the installer does).
#[cfg(windows)]
pub fn set(wanted: bool) -> Result<(), String> {
    use windows_registry::{CURRENT_USER, Type};
    const NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let folder = program.parent().and_then(|f| f.to_str()).ok_or("this folder's name is not readable")?;
    if folder.contains(';') {
        return Err(format!("{folder} has a ; in its name, which a PATH cannot hold"));
    }
    let key = CURRENT_USER.create("Environment").map_err(|e| e.to_string())?;
    // Anything but "there is no PATH yet" stops here: writing over a PATH that could not be read would lose it.
    let (old, plain) = match key.get_type("Path") {
        Ok(kind) => (key.get_string("Path").map_err(|e| e.to_string())?, kind == Type::String),
        Err(e) if e.code().0 == NOT_FOUND => (String::new(), false),
        Err(e) => return Err(e.to_string()),
    };
    let Some(new) = changed(&old, folder, wanted) else { return Ok(()) };
    // Entries such as %USERPROFILE%\bin only work in the kind of value they were in.
    if plain { key.set_string("Path", new) } else { key.set_expand_string("Path", new) }
        .map_err(|e| e.to_string())
}

#[cfg(not(windows))]
pub fn set(_wanted: bool) -> Result<(), String> {
    Err("only needed on Windows".into())
}

#[cfg(test)]
mod tests {
    use super::changed;

    const OURS: &str = r"C:\Users\Thảo\AppData\Local\Confluo";

    #[test]
    fn adds_once_and_keeps_the_rest() {
        let old = r"%USERPROFILE%\bin;C:\Tools;";
        let new = changed(old, OURS, true).unwrap();
        assert_eq!(new, format!(r"%USERPROFILE%\bin;C:\Tools;{OURS}"));
        assert_eq!(changed(&new, OURS, true), None);
        assert_eq!(changed("", OURS, true).unwrap(), OURS);
    }

    #[test]
    fn takes_away_only_its_own_folder() {
        let old = format!(r#"C:\Tools;"{}\";C:\Confluo"#, OURS.to_uppercase());
        assert_eq!(changed(&old, OURS, false).unwrap(), r"C:\Tools;C:\Confluo");
        assert_eq!(changed(r"C:\Tools", OURS, false), None);
    }

    #[test]
    fn a_long_path_stays_whole() {
        let old = (0..400).map(|n| format!(r"C:\Programs\number {n}")).collect::<Vec<_>>().join(";");
        let new = changed(&old, OURS, true).unwrap();
        assert!(new.starts_with(&old) && new.ends_with(OURS));
        assert_eq!(changed(&new, OURS, false).unwrap(), old);
    }
}
