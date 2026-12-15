//! Review: names a stranger may send, and what the "is it what it says" warning looks at.

use confluo_engine::mismatch::claim_of;
use confluo_engine::name::sanitize;

/// Windows Explorer never shows the ending of a shortcut (`.lnk`, `.url`, `.scf`, `.pif`),
/// and by default hides the ending of a known type: `invoice.pdf.lnk` is shown as `invoice.pdf`.
/// Either the name is changed or the claim of the name is looked at.
#[test]
fn review_a_name_that_hides_its_real_ending_gets_no_warning() {
    let mut quiet = Vec::new();
    for raw in ["invoice.pdf.lnk", "photo.jpg.url", "photo.jpg.scr", "holiday.mp4.pif", "photo.jpg.exe"] {
        let name = sanitize(raw);
        if name == raw && claim_of(&name).is_none() {
            quiet.push(raw);
        }
    }
    assert!(quiet.is_empty(), "no change and no warning for: {quiet:?}");
}

/// The classes the warning knows are picture, document, archive, film. Common names of those
/// kinds that it does not know stay silent.
#[test]
fn review_common_endings_of_the_four_kinds_that_claim_nothing() {
    let missing: Vec<&str> = [
        "a.jfif",
        "a.jpe",
        "a.heif",
        "a.jxl",
        "a.svg",
        "a.psd", // pictures
        "a.docm",
        "a.xlsm",
        "a.pptm",
        "a.csv",
        "a.txt",
        "a.mp3",
        "a.flac",
        "a.wav", // documents / sound
        "a.zst",
        "a.cab",
        "a.iso",
        "a.tar.zst", // archives
        "a.3gp",
        "a.ts",
        "a.m2ts",
        "a.ogv", // films
    ]
    .into_iter()
    .filter(|n| claim_of(n).is_none())
    .collect();
    assert!(missing.is_empty(), "claims nothing: {missing:?}");
}

/// A check that could not run says nothing, the same as a check that found nothing.
#[test]
fn review_a_check_that_fails_is_not_told_apart_from_a_clean_file() {
    let r = confluo_engine::mismatch::check(std::path::Path::new("Z:/no/such/place/a.jpg"), "a.jpg");
    // The engine turns this `Err` into `None` (`hand::receive::finish`, `download::contradiction_of`):
    // the person is not told that the file was not looked at.
    assert!(r.is_ok(), "the check could not run and nobody is told: {r:?}");
}

/// Device names with a different dot or space habit.
#[test]
fn review_reserved_names_stay_reserved_in_every_spelling() {
    for raw in [
        "CON",
        "con.",
        "con.txt",
        "CoN .txt",
        "nul.tar.gz",
        "aux .",
        "COM1.",
        "lpt1 .x",
        "COM\u{b2}.txt",
        "CONOUT$.txt",
        "CON\u{200b}",
        "C\u{200b}ON.txt",
        "con\u{202e}.txt",
        "con:stream",
    ] {
        let n = sanitize(raw);
        let stem = n.split('.').next().unwrap().trim_end_matches([' ', '.']).to_uppercase();
        assert!(
            !["CON", "PRN", "AUX", "NUL", "COM1", "LPT1", "COM\u{b2}", "CONOUT$"].contains(&stem.as_str()),
            "{raw:?} became {n:?}"
        );
        assert!(!n.contains(':') && !n.ends_with(['.', ' ']) && !n.is_empty(), "{raw:?} became {n:?}");
    }
}
