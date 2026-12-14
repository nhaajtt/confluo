//! "Is it what it says?" A file is spoken about only when what its name calls it and what it is
//! contradict each other where opening it could hurt: a program behind the name of a picture, a
//! document, an archive or a film. Every other difference (a text format taken for a similar one,
//! a spreadsheet that is really a zip, a wrong guess among documents) stays silent. Nothing is
//! unpacked and nothing is run.

use crate::kind::{Detector, KindError, Mode, Prediction};
use std::path::Path;

/// What the name of a file says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    Picture,
    Document,
    Archive,
    Film,
}

impl Claim {
    pub fn words(self) -> &'static str {
        match self {
            Claim::Picture => "a picture",
            Claim::Document => "a document",
            Claim::Archive => "an archive",
            Claim::Film => "a film",
        }
    }
}

/// The claim of a file name, by its last extension.
pub fn claim_of(name: &str) -> Option<Claim> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "ico" | "tif" | "tiff" | "heic" | "avif" => {
            Claim::Picture
        }
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp" | "rtf" | "epub" => {
            Claim::Document
        }
        "zip" | "rar" | "7z" | "gz" | "tgz" | "bz2" | "xz" | "tar" => Claim::Archive,
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" | "flv" | "m4v" | "mpg" | "mpeg" => Claim::Film,
        _ => return None,
    })
}

/// A program label of the model and how to say it.
fn program(label: &str) -> Option<&'static str> {
    Some(match label {
        "pebin" => "a Windows program",
        "elf" => "a Linux program",
        "macho" => "a Mac program",
        "msi" => "a Windows installer",
        "lnk" => "a Windows shortcut",
        "batch" => "a Windows command script",
        "powershell" => "a PowerShell script",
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
    let is = program(&p.output)?;
    (p.score >= SURE).then_some(Contradiction { claim, is, score: p.score })
}

/// Looks into a finished file. `Ok(None)` is the usual answer.
pub fn check(path: &Path, name: &str) -> Result<Option<Contradiction>, KindError> {
    // The model is not even loaded for a name that claims nothing.
    if claim_of(name).is_none() {
        return Ok(None);
    }
    let p = Detector::shared()?.identify_file(path, Mode::High)?;
    Ok(judge(name, &p))
}
