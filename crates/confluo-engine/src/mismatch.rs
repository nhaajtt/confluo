//! "Is it what it says?" A file is spoken about only when what its name calls it and what it is
//! contradict each other where opening it could hurt: a program behind the name of a picture, a
//! document, an archive or a film. Every other difference (a text format taken for a similar one,
//! a spreadsheet that is really a zip, a wrong guess among documents) stays silent. Nothing is
//! unpacked and nothing is run.
//!
//! Two more things are said, because a quiet "all well" would be a lie about them: a name that
//! hides a program behind a harmless ending (`invoice.pdf.lnk`, which Explorer shows as
//! `invoice.pdf`), and a look that could not be made (the file held by a scanner, the model
//! missing). Both are spoken about as plainly as the contradiction.

use crate::kind::{Detector, KindError, Mode, Prediction};
use std::path::Path;

/// What the name of a file says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    Picture,
    Document,
    Archive,
    Film,
    Sound,
    /// Plain text and tables: only a program behind such a name is spoken about, never a script.
    Text,
}

impl Claim {
    pub fn words(self) -> &'static str {
        match self {
            Claim::Picture => "a picture",
            Claim::Document => "a document",
            Claim::Archive => "an archive",
            Claim::Film => "a film",
            Claim::Sound => "a sound recording",
            Claim::Text => "a text file",
        }
    }

    /// The same, as a word for a window to put in its own language.
    pub fn code(self) -> &'static str {
        match self {
            Claim::Picture => "picture",
            Claim::Document => "document",
            Claim::Archive => "archive",
            Claim::Film => "film",
            Claim::Sound => "sound",
            Claim::Text => "text",
        }
    }
}

/// The claim of one ending (no dot, any case).
fn claim_of_ending(ext: &str) -> Option<Claim> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "gif" | "bmp" | "webp" | "ico" | "tif" | "tiff"
        | "heic" | "heif" | "avif" | "jxl" | "svg" | "psd" => Claim::Picture,
        "pdf" | "doc" | "docx" | "docm" | "xls" | "xlsx" | "xlsm" | "ppt" | "pptx" | "pptm" | "odt"
        | "ods" | "odp" | "rtf" | "epub" => Claim::Document,
        "csv" | "txt" => Claim::Text,
        "zip" | "rar" | "7z" | "gz" | "tgz" | "bz2" | "xz" | "tar" | "zst" | "cab" | "iso" => Claim::Archive,
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" | "flv" | "m4v" | "mpg" | "mpeg" | "3gp" | "ts"
        | "m2ts" | "ogv" => Claim::Film,
        "mp3" | "flac" | "wav" | "ogg" | "m4a" | "aac" | "opus" => Claim::Sound,
        _ => return None,
    })
}

/// What an ending that makes Windows run something is, in a word a window can translate:
/// `program`, `shortcut`, `script`, `installer` or `java`.
fn program_ending(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "exe" | "com" | "scr" | "dll" | "cpl" => "program",
        "lnk" | "url" | "scf" | "pif" => "shortcut",
        "bat" | "cmd" | "vbs" | "vbe" | "js" | "jse" | "wsf" | "wsh" | "hta" | "ps1" | "reg" => "script",
        "msi" | "msp" => "installer",
        "jar" => "java",
        _ => return None,
    })
}

/// How a kind of program ending is said in English.
fn kind_words(kind: &str) -> &'static str {
    match kind {
        "program" => "a Windows program",
        "shortcut" => "a shortcut that starts something",
        "script" => "a script",
        "installer" => "an installer",
        _ => "a Java program",
    }
}

/// A program or shortcut ending behind a harmless one: `invoice.pdf.lnk`, `photo.jpg.exe`.
/// Explorer never shows `.lnk`, `.url`, `.scf` or `.pif`, and by default hides the ending of a
/// kind of file it knows, so the person sees only `invoice.pdf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hidden {
    /// What the name looks like it is.
    pub claim: Claim,
    /// The ending that really decides, without the dot.
    pub ending: String,
    /// `program`, `shortcut`, `script`, `installer` or `java`.
    pub kind: &'static str,
}

/// Looks at the last two endings of a name.
pub fn hidden_ending(name: &str) -> Option<Hidden> {
    let (rest, last) = name.rsplit_once('.')?;
    let kind = program_ending(last)?;
    let claim = claim_of_ending(rest.rsplit_once('.')?.1)?;
    Some(Hidden { claim, ending: last.to_ascii_lowercase(), kind })
}

/// The claim of a file name, by its last ending; or, when the last ending is a program or a
/// shortcut, by the harmless one in front of it.
pub fn claim_of(name: &str) -> Option<Claim> {
    let ext = name.rsplit_once('.')?.1;
    claim_of_ending(ext).or_else(|| hidden_ending(name).map(|h| h.claim))
}

/// A program label of the model and how to say it.
fn program(label: &str, claim: Claim) -> Option<(&'static str, &'static str)> {
    Some(match label {
        "pebin" => ("pebin", "a Windows program"),
        "elf" => ("elf", "a Linux program"),
        "macho" => ("macho", "a Mac program"),
        "msi" => ("msi", "a Windows installer"),
        "lnk" => ("lnk", "a Windows shortcut"),
        "jar" => ("jar", "a Java program"),
        // Scripts: a script behind the name of a text file is only text to look at, so only the
        // other kinds of name are held to them.
        _ if claim == Claim::Text => return None,
        "batch" => ("batch", "a Windows command script"),
        "powershell" => ("powershell", "a PowerShell script"),
        "javascript" => ("javascript", "a JavaScript"),
        "vbscript" => ("vbscript", "a VBScript"),
        "hta" => ("hta", "a program in a web page"),
        _ => return None,
    })
}

/// The model must be this sure of a program before it is spoken about.
pub const SURE: f32 = 0.95;

#[derive(Debug, Clone, PartialEq)]
pub struct Contradiction {
    pub claim: Claim,
    /// "a Windows program"
    pub is: &'static str,
    /// The model's label for it (`pebin`, `elf`, ...), for a window to put in words of its own.
    pub label: &'static str,
    pub score: f32,
}

impl Contradiction {
    /// One plain sentence.
    pub fn sentence(&self, name: &str) -> String {
        format!("{name} is named like {}, but it is {}.", self.claim.words(), self.is)
    }
}

/// Judges a prediction against the name.
pub fn judge(name: &str, p: &Prediction) -> Option<Contradiction> {
    let claim = claim_of(name)?;
    let (label, is) = program(&p.output, claim)?;
    (p.score >= SURE).then_some(Contradiction { claim, is, label, score: p.score })
}

/// What looking into a file came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Looked {
    /// The name claims nothing: the file is not looked into.
    NoClaim,
    /// Looked into: nothing contradicts the name.
    Clean,
    /// A program behind the name.
    Contradiction(Contradiction),
    /// The look could not be made; the text says why, briefly.
    NotLooked(String),
}

impl Looked {
    /// The contradiction, if that is what was found.
    pub fn contradiction(self) -> Option<Contradiction> {
        match self {
            Looked::Contradiction(c) => Some(c),
            _ => None,
        }
    }
}

/// Looks into a finished file. A look that cannot be made is `Looked::NotLooked`, never "clean".
/// `Err` is kept for the model itself failing to start.
pub fn check(path: &Path, name: &str) -> Result<Looked, KindError> {
    // The model is not even loaded for a name that claims nothing.
    if claim_of(name).is_none() {
        return Ok(Looked::NoClaim);
    }
    let detector = Detector::shared()?;
    match detector.identify_file(path, Mode::High) {
        Ok(p) => Ok(judge(name, &p).map_or(Looked::Clean, Looked::Contradiction)),
        Err(KindError::Read(e)) => Ok(Looked::NotLooked(format!("the file could not be read: {e}"))),
        Err(e) => Err(e),
    }
}

/// One thing to tell the person about a file, as words for any window: `code` is `program`
/// (a program behind the name), `hidden` (a program ending behind a harmless one) or `unlooked`
/// (the look could not be made); the other fields are codes for the window to put in its own
/// language (`claim`: picture, document, archive, film, sound, text; `kind`: program, shortcut,
/// script, installer or java for `hidden`, the model's label such as `pebin` for `program`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Notice {
    pub code: &'static str,
    pub claim: &'static str,
    pub kind: &'static str,
    pub ending: String,
    /// The same, in English, for the places that only speak English.
    pub sentence: String,
}

fn hidden_notice(name: &str, h: &Hidden) -> Notice {
    Notice {
        code: "hidden",
        claim: h.claim.code(),
        kind: h.kind,
        ending: h.ending.clone(),
        sentence: format!(
            "{name} looks like {}, but it really ends in .{}, which is {}: opening it starts something.",
            h.claim.words(),
            h.ending,
            kind_words(h.kind)
        ),
    }
}

/// What the name alone gives away, before anything has arrived.
pub fn notices_of_name(name: &str) -> Vec<Notice> {
    hidden_ending(name).iter().map(|h| hidden_notice(name, h)).collect()
}

/// Everything to say about a finished file: what the name hides, what is in it, and when the
/// look could not be made. Empty only when it was looked at and all is well (or the name claims
/// nothing).
pub fn notices_of_file(path: &Path, name: &str) -> Vec<Notice> {
    let mut out = notices_of_name(name);
    match check(path, name) {
        Ok(Looked::Contradiction(c)) => out.push(Notice {
            code: "program",
            claim: c.claim.code(),
            kind: c.label,
            ending: String::new(),
            sentence: c.sentence(name),
        }),
        Ok(Looked::NotLooked(why)) => out.push(unlooked_notice(name, &why)),
        Err(e) => out.push(unlooked_notice(name, &e.to_string())),
        Ok(Looked::NoClaim | Looked::Clean) => {}
    }
    out
}

/// The notice for a look that could not be made.
pub fn unlooked_notice(name: &str, why: &str) -> Notice {
    Notice {
        code: "unlooked",
        claim: "",
        kind: "",
        ending: String::new(),
        sentence: format!(
            "{name} could not be looked into ({why}), so nothing is said about whether it is what its name says."
        ),
    }
}
