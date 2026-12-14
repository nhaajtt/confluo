//! What servers send as proof is hostile: lists, Metalink documents and store answers
//! are fed garbage and near-valid text, and must never panic or promise more than they hold.

use confluo_engine::fuzz_proof::{checksum_lists, metalink_docs, store_answers};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn lists_survive_anything(data in proptest::collection::vec(any::<u8>(), 0..2000)) {
        checksum_lists(&data);
    }

    #[test]
    fn lists_with_a_real_looking_line(name in "[a-z.\\-]{0,12}", hex in "[0-9a-fA-F]{60,68}", pre in "[ \\t*./]{0,3}") {
        checksum_lists(format!("{hex}  {pre}{name}\n{hex} *tool-1.0.zip\r\n").as_bytes());
    }

    #[test]
    fn metalink_survives_anything(data in proptest::collection::vec(any::<u8>(), 0..3000)) {
        metalink_docs(&data);
    }

    #[test]
    fn metalink_with_the_right_shape(len in 0u64..100_000, n in 0usize..6, h in "[0-9a-f]{60,66}") {
        let pieces: String = (0..n).map(|_| format!("<hash>{h}</hash>")).collect();
        let doc = format!(r#"<metalink><file name="a.iso"><size>{}</size><hash type="sha-256">{h}</hash><pieces length="{len}" type="sha-256">{pieces}</pieces></file></metalink>"#, len * n as u64);
        metalink_docs(doc.as_bytes());
    }

    #[test]
    fn store_answers_survive_anything(data in proptest::collection::vec(any::<u8>(), 0..3000)) {
        store_answers(&data);
    }

    #[test]
    fn store_answers_with_json_shapes(s in "[ -~]{0,40}") {
        store_answers(format!(r#"{{"assets":[{{"name":"a.zip","digest":"{s}"}}],"urls":[{{"filename":"{s}","digests":{{"sha256":"{s}"}}}}],"dist":{{"tarball":"{s}","shasum":"{s}","integrity":"{s}"}}}}"#).as_bytes());
        store_answers(format!(r#"[{{"type":"file","path":"{s}","lfs":{{"oid":"{s}"}}}}]"#).as_bytes());
    }
}
