//! "Is it what it says?" speaks about a program behind the name of a picture, document, archive or
//! film, and about nothing else. The programs here are stubs that cannot run, and the pictures are the
//! makers' own test files.

use std::path::{Path, PathBuf};

use confluo_engine::mismatch::{
    Claim, Looked, check, claim_of, hidden_ending, notices_of_file, notices_of_name,
};

fn data(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/magika").join(rel)
}

/// A Windows program header and nothing else: no code, it cannot run.
fn program_stub() -> Vec<u8> {
    let mut b = vec![0u8; 64];
    b[..2].copy_from_slice(b"MZ");
    b[60..64].copy_from_slice(&64u32.to_le_bytes());
    b.extend_from_slice(b"PE\0\0");
    b.extend_from_slice(&[0x64, 0x86, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xf0, 0, 0x22, 0]);
    let mut opt = vec![0u8; 240];
    opt[..2].copy_from_slice(&0x20bu16.to_le_bytes());
    opt[16..20].copy_from_slice(&0x1000u32.to_le_bytes());
    opt[24..32].copy_from_slice(&0x1_4000_0000u64.to_le_bytes());
    opt[32..36].copy_from_slice(&0x1000u32.to_le_bytes());
    opt[36..40].copy_from_slice(&0x200u32.to_le_bytes());
    opt[56..60].copy_from_slice(&0x2000u32.to_le_bytes());
    opt[60..64].copy_from_slice(&0x200u32.to_le_bytes());
    opt[68..70].copy_from_slice(&3u16.to_le_bytes());
    opt[108..112].copy_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&opt);
    b.extend_from_slice(b".text\0\0\0");
    b.extend_from_slice(&[
        0x10, 0, 0, 0, 0, 0x10, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x20, 0, 0,
        0x60,
    ]);
    b.resize(0x400, 0);
    b[0x200] = 0xc3;
    b
}

fn put(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

#[test]
fn names_say_what_they_claim() {
    assert_eq!(claim_of("holiday.JPG"), Some(Claim::Picture));
    assert_eq!(claim_of("invoice.pdf"), Some(Claim::Document));
    assert_eq!(claim_of("backup.tar.gz"), Some(Claim::Archive));
    assert_eq!(claim_of("trip.mkv"), Some(Claim::Film));
    for plain in ["setup.exe", "data.json", "README", "script.py", "lib.dll"] {
        assert_eq!(claim_of(plain), None, "{plain}");
    }
}

#[test]
fn a_program_behind_such_a_name_is_spoken_about_once_and_plainly() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["invoice-2026.pdf", "holiday.jpg", "backup.zip", "trip.mp4", "slides.pptx"] {
        let f = put(dir.path(), name, &program_stub());
        let said = check(&f, name).unwrap().contradiction().unwrap_or_else(|| panic!("{name} not found"));
        assert_eq!(said.is, "a Windows program", "{name}");
        let sentence = said.sentence(name);
        assert!(
            sentence.starts_with(name) && sentence.ends_with("but it is a Windows program."),
            "{sentence}"
        );
        for loud in ["virus", "malware", "safe", "danger", "!"] {
            assert!(!sentence.to_lowercase().contains(loud), "{sentence}");
        }
    }
}

#[test]
fn honest_files_and_other_names_stay_silent() {
    let dir = tempfile::tempdir().unwrap();
    // The makers' own samples, each under a name that is right for it.
    for (rel, name) in [
        ("basic/png/magika_test.png", "photo.png"),
        ("basic/jpeg/magika_test.jpg", "photo.jpg"),
        ("basic/pdf/magika_test.pdf", "report.pdf"),
        ("basic/zip/magika_test.zip", "backup.zip"),
        ("basic/docx/magika_test.docx", "letter.docx"),
        ("basic/xlsx/magika_test.xlsx", "table.xlsx"),
        ("basic/mp3/test.mp3", "song.mp3"),
    ] {
        let f = put(dir.path(), name, &std::fs::read(data(rel)).unwrap());
        assert_eq!(check(&f, name).unwrap(), Looked::Clean, "{name}");
    }
    // A program under the name of a program, and text under a picture's name, are not this check's business.
    let f = put(dir.path(), "setup.exe", &program_stub());
    assert_eq!(check(&f, "setup.exe").unwrap(), Looked::NoClaim);
    let f = put(dir.path(), "notes.png", b"just some words in a file, nothing else to see here\n");
    assert_eq!(check(&f, "notes.png").unwrap(), Looked::Clean);
    let f = put(dir.path(), "empty.pdf", b"");
    assert_eq!(check(&f, "empty.pdf").unwrap(), Looked::Clean);
}

#[test]
fn a_program_ending_behind_a_harmless_one_is_a_warning_of_its_own() {
    for (name, ending, claim) in [
        ("invoice.pdf.lnk", "lnk", Claim::Document),
        ("photo.jpg.exe", "exe", Claim::Picture),
        ("Holiday.MP4.SCR", "scr", Claim::Film),
        ("x.zip.js", "js", Claim::Archive),
    ] {
        let h = hidden_ending(name).unwrap_or_else(|| panic!("{name}"));
        assert_eq!((h.ending.as_str(), h.claim), (ending, claim), "{name}");
        let n = notices_of_name(name);
        assert_eq!(n.len(), 1, "{name}");
        assert_eq!(n[0].code, "hidden");
        assert!(
            n[0].sentence.contains(&format!(".{ending}")),
            "the real ending is spelled out: {}",
            n[0].sentence
        );
    }
    // Honest names stay silent: a program under its own name, a shortcut with no disguise.
    for plain in ["setup.exe", "photo.jpg", "my.photos.zip", "readme.lnk", "a.exe.txt", "holiday.jpg.zip"] {
        assert!(hidden_ending(plain).is_none(), "{plain}");
        assert!(notices_of_name(plain).is_empty(), "{plain}");
    }
}

#[test]
fn a_look_that_cannot_be_made_is_said_and_never_clean() {
    let gone = std::path::Path::new("Z:/no/such/place/a.jpg");
    let n = notices_of_file(gone, "a.jpg");
    assert_eq!(n.len(), 1, "{n:?}");
    assert_eq!(n[0].code, "unlooked");
    assert!(n[0].sentence.contains("could not be looked into"), "{}", n[0].sentence);
    // A name that claims nothing is not looked into and says nothing.
    assert!(notices_of_file(gone, "a.json").is_empty());
}

#[test]
fn a_program_with_a_hidden_ending_is_told_twice_in_two_ways_and_an_honest_picture_not_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let f = put(dir.path(), "photo.jpg.exe", &program_stub());
    let codes: Vec<&str> = notices_of_file(&f, "photo.jpg.exe").iter().map(|n| n.code).collect();
    assert_eq!(codes, ["hidden", "program"]);
    let f = put(dir.path(), "photo.png", &std::fs::read(data("basic/png/magika_test.png")).unwrap());
    assert!(notices_of_file(&f, "photo.png").is_empty());
}
