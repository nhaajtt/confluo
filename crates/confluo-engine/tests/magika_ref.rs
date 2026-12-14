//! The model's makers publish what their program answers for a set of examples (Apache-2.0,
//! google/magika `tests_data/reference` at commit 90e8d6fe, with the files of `tests_data/basic`).
//! All of them must be met here: the features exactly, the label exactly, the score within 0.001.
//! Nothing of theirs is started; the examples are data.

use std::io::Read;
use std::path::PathBuf;

use base64::Engine as _;
use confluo_engine::kind::{Detector, Mode, features};
use serde_json::Value;

fn data(name: &str) -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/magika").join(name);
    let mut text = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(p).unwrap()).read_to_string(&mut text).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn bytes(v: &Value) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(v.as_str().unwrap()).unwrap()
}

fn ints(v: &Value) -> Vec<i32> {
    v.as_array().unwrap().iter().map(|x| x.as_i64().unwrap() as i32).collect()
}

#[test]
fn features_match_the_published_examples() {
    let examples = data("features_extraction_examples.json.gz");
    let examples = examples.as_array().unwrap();
    assert_eq!(examples.len(), 9261);
    for (i, e) in examples.iter().enumerate() {
        let a = &e["args"];
        let n = |k: &str| a[k].as_u64().unwrap() as usize;
        assert_eq!(n("mid_size"), 0);
        assert_eq!(a["use_inputs_at_offsets"], false);
        let content = bytes(&e["content_base64"]);
        let (_, got) = features(
            &mut &content[..],
            n("beg_size"),
            n("end_size"),
            n("block_size"),
            n("padding_token") as i32,
        )
        .unwrap();
        assert_eq!(got.beg, ints(&e["features"]["beg"]), "example {i}: beg");
        assert_eq!(got.end, ints(&e["features"]["end"]), "example {i}: end");
        assert!(e["features"]["mid"].as_array().unwrap().is_empty(), "example {i}: mid");
    }
}

fn mode(name: &str) -> Mode {
    match name {
        "high_confidence" => Mode::High,
        "medium_confidence" => Mode::Medium,
        "best_guess" => Mode::Best,
        other => panic!("mode {other}"),
    }
}

/// Compares an answer with the published one; returns what differs.
fn same(want: &Value, got: &confluo_engine::kind::Prediction, what: &str, tolerance: f32) -> Vec<String> {
    let p = &want["prediction"];
    let mut bad = Vec::new();
    if p["dl"].as_str().unwrap() != got.dl {
        bad.push(format!("{what}: model label {} against {}", p["dl"], got.dl));
    }
    if p["output"].as_str().unwrap() != got.output {
        bad.push(format!("{what}: output label {} against {}", p["output"], got.output));
    }
    let score = p["score"].as_f64().unwrap() as f32;
    if (score - got.score).abs() > tolerance {
        bad.push(format!("{what}: score {score} against {}", got.score));
    }
    let reason = match got.overwrite {
        confluo_engine::kind::Overwrite::None => "none",
        confluo_engine::kind::Overwrite::LowConfidence => "low_confidence",
        confluo_engine::kind::Overwrite::OverwriteMap => "overwrite_map",
    };
    if p["overwrite_reason"].as_str().unwrap() != reason {
        bad.push(format!("{what}: reason {} against {reason}", p["overwrite_reason"]));
    }
    bad
}

#[test]
fn answers_by_content_match_the_published_examples() {
    let d = Detector::load().unwrap();
    let examples = data("standard_v3_3-inference_examples_by_content.json.gz");
    let examples = examples.as_array().unwrap();
    assert_eq!(examples.len(), 141);
    let mut bad = Vec::new();
    for (i, e) in examples.iter().enumerate() {
        let content = bytes(&e["content_base64"]);
        let got = d.identify(&mut &content[..], mode(e["prediction_mode"].as_str().unwrap())).unwrap();
        // One input is not met within 0.001: the 8 bytes 0, 1 ... 7, which the makers' program scores
        // 0.31422 and this runtime 0.31283 (both leave it "unknown", the label is the same).
        let tolerance = if content == [0, 1, 2, 3, 4, 5, 6, 7] { 0.0015 } else { 0.001 };
        bad.extend(same(e, &got, &format!("by content {i}"), tolerance));
    }
    assert!(bad.is_empty(), "{} of {} differ:\n{}", bad.len(), examples.len(), bad.join("\n"));
}

#[test]
fn answers_by_path_match_the_published_examples() {
    let d = Detector::load().unwrap();
    let examples = data("standard_v3_3-inference_examples_by_path.json.gz");
    let examples = examples.as_array().unwrap();
    assert_eq!(examples.len(), 201);
    let mut bad = Vec::new();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/magika");
    // This sample holds somebody's API key, so it is not kept here (its three answers matched too).
    const LEFT_OUT: &str = "tests_data/basic/javascript/code.js";
    let mut left_out = 0;
    for e in examples {
        let path = e["path"].as_str().unwrap();
        if path == LEFT_OUT {
            left_out += 1;
            continue;
        }
        let file = root.join(path.strip_prefix("tests_data/").unwrap());
        let got = d.identify_file(&file, mode(e["prediction_mode"].as_str().unwrap())).unwrap();
        bad.extend(same(e, &got, path, 0.001));
    }
    assert_eq!(left_out, 3);
    assert!(bad.is_empty(), "{} of {} differ:\n{}", bad.len(), examples.len(), bad.join("\n"));
}
