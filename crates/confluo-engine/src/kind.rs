//! What a file is, from its bytes: the Magika model (Apache-2.0, see `assets/magika/LICENSE`) run on
//! the processor with `tract`. The model, its settings and its table of file types are part of the
//! program; the model is checked against its SHA-256 before it is used. Nothing is started, nothing
//! is unpacked, nothing is sent anywhere. Loaded only when a file is finished and not before.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tract_onnx::prelude::*;

const MODEL: &[u8] = include_bytes!("../assets/magika/model.onnx");
const MODEL_SHA256: &str = "fe2d2eb49c5f88a9e0a6c048e15d6ffdf86235519c2afc535044de433169ec8c";
const CONFIG: &str = include_str!("../assets/magika/config.min.json");
const KB: &str = include_str!("../assets/magika/content_types_kb.min.json");

/// Why there is no answer.
#[derive(Debug, thiserror::Error)]
pub enum KindError {
    #[error("the file type model does not match its checksum")]
    Model,
    #[error("the file type model could not be started: {0}")]
    Start(String),
    #[error("the file could not be read: {0}")]
    Read(#[from] std::io::Error),
}

#[derive(Deserialize)]
struct Settings {
    beg_size: usize,
    mid_size: usize,
    end_size: usize,
    medium_confidence_threshold: f32,
    min_file_size_for_dl: usize,
    padding_token: i32,
    block_size: usize,
    target_labels_space: Vec<String>,
    thresholds: HashMap<String, f32>,
    overwrite_map: HashMap<String, String>,
}

#[derive(Deserialize)]
struct Info {
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    group: Option<String>,
    is_text: bool,
}

/// How sure the answer must be before it is believed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The label's own threshold (0.5 for most, higher for look-alike text formats).
    High,
    Medium,
    /// Always the model's best guess.
    Best,
}

/// Why the final label is not the model's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overwrite {
    None,
    LowConfidence,
    OverwriteMap,
}

#[derive(Debug, Clone)]
pub struct Prediction {
    /// The model's own label ("undefined" when no model ran).
    pub dl: String,
    /// The label after the confidence rule.
    pub output: String,
    pub score: f32,
    pub overwrite: Overwrite,
}

/// The byte values the model sees: the start and the end of the file without surrounding white space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Features {
    pub beg: Vec<i32>,
    pub end: Vec<i32>,
}

/// Where a file's content comes from.
pub trait Source {
    fn size(&mut self) -> std::io::Result<u64>;
    fn read_at(&mut self, buf: &mut [u8], at: u64) -> std::io::Result<()>;
}

impl Source for &[u8] {
    fn size(&mut self) -> std::io::Result<u64> {
        Ok((**self).len() as u64)
    }
    fn read_at(&mut self, buf: &mut [u8], at: u64) -> std::io::Result<()> {
        let at = usize::try_from(at).map_err(|_| std::io::ErrorKind::InvalidInput)?;
        let src = self.get(at..at + buf.len()).ok_or(std::io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

impl Source for std::fs::File {
    fn size(&mut self) -> std::io::Result<u64> {
        Ok(self.metadata()?.len())
    }
    fn read_at(&mut self, buf: &mut [u8], at: u64) -> std::io::Result<()> {
        self.seek(SeekFrom::Start(at))?;
        self.read_exact(buf)
    }
}

fn is_ws(b: u8) -> bool {
    b.is_ascii_whitespace() || b == 0x0b
}

/// The features of a file for a given window: the first `beg` and the last `end` bytes of the
/// first and last `block` bytes without white space around them, padded with `pad`.
pub fn features(
    src: &mut impl Source,
    beg: usize,
    end: usize,
    block: usize,
    pad: i32,
) -> std::io::Result<(Vec<u8>, Features)> {
    let len = src.size()?;
    let n = block.min(usize::try_from(len).unwrap_or(usize::MAX));
    let mut head = vec![0u8; n];
    let mut tail = vec![0u8; n];
    if n > 0 {
        src.read_at(&mut head, 0)?;
        src.read_at(&mut tail, len - n as u64)?;
    }
    let start = head.iter().take_while(|b| is_ws(**b)).count();
    let stop = tail.len() - tail.iter().rev().take_while(|b| is_ws(**b)).count();
    let (h, t) = (&head[start..], &tail[..stop]);
    let mut f = Features { beg: vec![pad; beg], end: vec![pad; end] };
    for (d, s) in f.beg.iter_mut().zip(h) {
        *d = i32::from(*s);
    }
    let k = t.len().min(end);
    for (d, s) in f.end[end - k..].iter_mut().zip(&t[t.len() - k..]) {
        *d = i32::from(*s);
    }
    Ok((head, f))
}

pub struct Detector {
    cfg: Settings,
    kb: HashMap<String, Info>,
    plan: std::sync::Arc<TypedRunnableModel>,
}

static SHARED: OnceLock<Result<Detector, String>> = OnceLock::new();

impl Detector {
    /// Loads the model once for the whole program, on first use.
    pub fn shared() -> Result<&'static Detector, KindError> {
        SHARED
            .get_or_init(|| Detector::load().map_err(|e| e.to_string()))
            .as_ref()
            .map_err(|e| KindError::Start(e.clone()))
    }

    pub fn load() -> Result<Self, KindError> {
        let sum = Sha256::digest(MODEL).iter().map(|b| format!("{b:02x}")).collect::<String>();
        if sum != MODEL_SHA256 {
            return Err(KindError::Model);
        }
        let cfg: Settings = serde_json::from_str(CONFIG).map_err(|e| KindError::Start(e.to_string()))?;
        let kb: HashMap<String, Info> =
            serde_json::from_str(KB).map_err(|e| KindError::Start(e.to_string()))?;
        let size = cfg.beg_size + cfg.mid_size + cfg.end_size;
        // Run as it is imported, without tract's graph optimiser: its fused fast kernels (tanh, exp,
        // reciprocal square root) moved scores by up to 0.006 from the makers' on near-empty inputs.
        let build = || -> TractResult<_> {
            let typed = tract_onnx::onnx()
                .model_for_read(&mut &MODEL[..])?
                .with_input_fact(0, InferenceFact::dt_shape(i32::datum_type(), tvec![1, size]))?
                .into_typed()?;
            typed.into_runnable()
        };
        let plan = build().map_err(|e| KindError::Start(e.to_string()))?;
        Ok(Self { cfg, kb, plan })
    }

    /// Whether files of this model label are text.
    pub fn is_text(&self, label: &str) -> bool {
        self.kb.get(label).is_some_and(|i| i.is_text)
    }

    /// The group ("executable", "image", "archive", ...) and MIME type of a label.
    pub fn group(&self, label: &str) -> (&str, &str) {
        self.kb
            .get(label)
            .map_or(("", ""), |i| (i.group.as_deref().unwrap_or(""), i.mime_type.as_deref().unwrap_or("")))
    }

    pub fn identify_file(&self, path: &Path, mode: Mode) -> Result<Prediction, KindError> {
        let mut f = std::fs::File::open(path)?;
        self.identify(&mut f, mode)
    }

    pub fn identify(&self, src: &mut impl Source, mode: Mode) -> Result<Prediction, KindError> {
        let c = &self.cfg;
        let len = src.size()?;
        let ruled = |output: &str, dl: &str| Prediction {
            dl: dl.to_owned(),
            output: output.to_owned(),
            score: 1.0,
            overwrite: Overwrite::None,
        };
        if len == 0 {
            return Ok(ruled("empty", "undefined"));
        }
        let (head, f) = features(src, c.beg_size, c.end_size, c.block_size, c.padding_token)?;
        if f.beg[c.min_file_size_for_dl - 1] == c.padding_token {
            // Too short for the model: text if it is UTF-8.
            let text = std::str::from_utf8(&head).is_ok();
            return Ok(ruled(if text { "txt" } else { "unknown" }, "undefined"));
        }
        let all: Vec<i32> = f.beg.iter().chain(&f.end).copied().collect();
        let input = tract_ndarray::Array2::from_shape_vec((1, all.len()), all)
            .map_err(|e| KindError::Start(e.to_string()))?;
        let out =
            self.plan.run(tvec!(Tensor::from(input).into())).map_err(|e| KindError::Start(e.to_string()))?;
        let scores: Vec<f32> = out[0]
            .to_plain_array_view::<f32>()
            .map_err(|e| KindError::Start(e.to_string()))?
            .iter()
            .copied()
            .collect();
        Ok(self.judge(&scores, mode))
    }

    fn judge(&self, scores: &[f32], mode: Mode) -> Prediction {
        let c = &self.cfg;
        let mut best = 0;
        for (i, &x) in scores.iter().enumerate() {
            if scores[best].max(x) == x {
                best = i;
            }
        }
        let score = scores[best];
        let dl = c.target_labels_space[best].clone();
        let threshold = match mode {
            Mode::High => c.thresholds.get(&dl).copied().unwrap_or(c.medium_confidence_threshold),
            Mode::Medium => c.medium_confidence_threshold,
            Mode::Best => 0.0,
        };
        let changed = if score < threshold {
            Some((if self.is_text(&dl) { "txt" } else { "unknown" }.to_owned(), Overwrite::LowConfidence))
        } else {
            c.overwrite_map.get(&dl).map(|o| (o.clone(), Overwrite::OverwriteMap))
        };
        // A change to the label the model already gave is no change.
        let (output, overwrite) = match changed {
            Some((o, why)) if o != dl => (o, why),
            _ => (dl.clone(), Overwrite::None),
        };
        Prediction { dl, output, score, overwrite }
    }
}
