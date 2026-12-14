//! The file type model's arithmetic, written out: one table lookup per byte, a layer norm over the
//! positions, one convolution, a global maximum, a second norm and one matrix. Its numbers come
//! from `assets/magika/weights.bin` (made from the pinned ONNX file by `scripts/kind-weights.py`).
//! No dependency, no unsafe code. The answers equal the model makers' published ones.

const TOKENS: usize = 2048; // bytes the model sees: 1024 from the start, 1024 from the end
const VOCAB: usize = 257; // 256 byte values and "no byte"
const EMB: usize = 64;
const POS: usize = TOKENS / 4; // four bytes are joined into one position
const CH: usize = EMB * 4;
const FILTERS: usize = 512;
const TAPS: usize = 5;
const SPAN: usize = POS - TAPS + 1;
const ROW: usize = POS + 8; // a row of the convolution's input, padded for the last tile
const TILE: usize = 8;
const CLASSES: usize = 214;
const EPS: f32 = 1e-6;

/// How many numbers each part has, in the order of the file.
const PARTS: [usize; 10] =
    [VOCAB * EMB, EMB, POS, POS, FILTERS * CH * TAPS, FILTERS, FILTERS, FILTERS, FILTERS * CLASSES, CLASSES];

pub struct Net {
    emb: Vec<f32>,
    emb_b: Vec<f32>,
    pos_scale: Vec<f32>,
    pos_shift: Vec<f32>,
    conv: Vec<f32>,
    conv_b: Vec<f32>,
    feat_scale: Vec<f32>,
    feat_shift: Vec<f32>,
    out: Vec<f32>,
    out_b: Vec<f32>,
}

impl Net {
    /// Reads the flat file; every size is checked against what the model needs.
    pub fn from_bytes(file: &[u8]) -> Result<Self, String> {
        let head = 12 + 4 * PARTS.len();
        if file.len() < head || &file[..4] != b"CFKW" {
            return Err("the weights file is not one of ours".into());
        }
        let word = |at: usize| u32::from_le_bytes([file[at], file[at + 1], file[at + 2], file[at + 3]]);
        if word(4) != 1 || word(8) as usize != PARTS.len() {
            return Err("the weights file has another layout".into());
        }
        let mut at = head;
        let mut parts = Vec::with_capacity(PARTS.len());
        for (i, want) in PARTS.iter().enumerate() {
            if word(12 + 4 * i) as usize != *want {
                return Err(format!("weights part {i} has {} numbers, not {want}", word(12 + 4 * i)));
            }
            let end = at + 4 * want;
            let bytes = file.get(at..end).ok_or("the weights file is cut short")?;
            parts.push(bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect::<Vec<_>>());
            at = end;
        }
        if at != file.len() {
            return Err("the weights file has extra bytes".into());
        }
        let mut p = parts.into_iter();
        let mut next = || p.next().unwrap_or_default();
        Ok(Self {
            emb: next(),
            emb_b: next(),
            pos_scale: next(),
            pos_shift: next(),
            conv: next(),
            conv_b: next(),
            feat_scale: next(),
            feat_shift: next(),
            out: next(),
            out_b: next(),
        })
    }

    /// The scores of the 214 file types for 2,048 byte values (0 to 255, or 256 for "no byte").
    pub fn run(&self, tokens: &[i32]) -> Result<Vec<f32>, String> {
        if tokens.len() != TOKENS || tokens.iter().any(|t| !(0..VOCAB as i32).contains(t)) {
            return Err("the input is not 2,048 byte values".into());
        }
        // Table lookup and shift, then the activation; four neighbours become one position.
        let mut h = vec![0f32; TOKENS * EMB];
        for (row, t) in h.as_chunks_mut::<EMB>().0.iter_mut().zip(tokens) {
            let e = &self.emb[*t as usize * EMB..][..EMB];
            for ((d, s), b) in row.iter_mut().zip(e).zip(&self.emb_b) {
                *d = gelu(s + b);
            }
        }
        // First norm: per channel over the 512 positions; the result is kept channel by channel.
        let mut mean = [0f32; CH];
        let mut sq = [0f32; CH];
        for row in h.as_chunks::<CH>().0 {
            for ((m, s), x) in mean.iter_mut().zip(sq.iter_mut()).zip(row) {
                *m += x;
                *s += x * x;
            }
        }
        let inv = 1.0 / POS as f32;
        let mut rs = [0f32; CH];
        for ch in 0..CH {
            mean[ch] *= inv;
            let var = (sq[ch] * inv - mean[ch] * mean[ch]).max(0.0);
            rs[ch] = 1.0 / (var + EPS).sqrt();
        }
        let mut x = vec![0f32; CH * ROW];
        for (p, row) in h.as_chunks::<CH>().0.iter().enumerate() {
            let (sc, sh) = (self.pos_scale[p], self.pos_shift[p]);
            for ch in 0..CH {
                x[ch * ROW + p] = (row[ch] - mean[ch]) * (rs[ch] * sc) + sh;
            }
        }
        // Convolution over the positions, four filters and eight positions at a time; only the
        // largest value of each filter after the activation is needed. The activation falls and
        // then rises, so that value is at the largest or at the smallest input.
        let mut pooled = vec![0f32; FILTERS];
        for (ob, w) in self.conv.as_chunks::<{ CH * TAPS * 4 }>().0.iter().enumerate() {
            let mut hi = [f32::NEG_INFINITY; 4];
            let mut lo = [f32::INFINITY; 4];
            for j0 in (0..SPAN).step_by(TILE) {
                let mut acc = [[0f32; TILE]; 4];
                for c in 0..CH {
                    for k in 0..TAPS {
                        let wk = &w[(c * TAPS + k) * 4..][..4];
                        let xs = &x[c * ROW + j0 + k..][..TILE];
                        for (a, wv) in acc.iter_mut().zip(wk) {
                            for (v, xv) in a.iter_mut().zip(xs) {
                                *v += wv * xv;
                            }
                        }
                    }
                }
                for (fi, a) in acc.iter().enumerate() {
                    let b = self.conv_b[ob * 4 + fi];
                    for v in a.iter().take(SPAN - j0) {
                        let v = v + b;
                        hi[fi] = hi[fi].max(v);
                        lo[fi] = lo[fi].min(v);
                    }
                }
            }
            for fi in 0..4 {
                pooled[ob * 4 + fi] = gelu(hi[fi]).max(gelu(lo[fi]));
            }
        }
        // Second norm over the 512 values, then the matrix and the softmax.
        let mean = pooled.iter().sum::<f32>() * (1.0 / FILTERS as f32);
        let sq = pooled.iter().map(|v| v * v).sum::<f32>() * (1.0 / FILTERS as f32);
        let rs = 1.0 / ((sq - mean * mean).max(0.0) + EPS).sqrt();
        let mut logits = self.out_b.clone();
        for (f, v) in pooled.iter().enumerate() {
            let n = (v - mean) * (rs * self.feat_scale[f]) + self.feat_shift[f];
            for (l, w) in logits.iter_mut().zip(&self.out[f * CLASSES..][..CLASSES]) {
                *l += n * w;
            }
        }
        let top = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let mut sum = 0f32;
        for l in &mut logits {
            *l = (*l - top).exp();
            sum += *l;
        }
        for l in &mut logits {
            *l /= sum;
        }
        Ok(logits)
    }
}

/// The model's activation (the tanh form of GELU), in the order the graph computes it.
fn gelu(x: f32) -> f32 {
    let cube = x * (x * (0.044_715 * x));
    x * (0.5 * (1.0 + (0.797_884_6 * (x + cube)).tanh()))
}
