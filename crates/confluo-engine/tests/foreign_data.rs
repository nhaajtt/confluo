//! Everything that arrives from outside is fed garbage and near-garbage: it must
//! return, keep what it promises, and never use memory in proportion to a lie.
//! The same entry points are the targets of `fuzz/` (run longer there, on Linux).

use confluo_engine::fuzzing as f;
use proptest::prelude::*;

fn bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..2048),
        // Text that looks like what these parsers expect, with the edges bent.
        "[a-zA-Z0-9 ;=,:/'\"*._%\\\\<>|?&@\\[\\]\u{e9}\u{202e}-]{0,300}".prop_map(String::into_bytes),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

    #[test] fn disposition(d in bytes()) { f::disposition(&d) }
    #[test] fn dates_and_ranges(d in bytes()) { f::dates_and_ranges(&d) }
    #[test] fn digests(d in bytes()) { f::digests(&d) }
    #[test] fn resume_record(d in bytes()) { f::resume_record(&d) }
    #[test] fn saved_list(d in bytes()) { f::saved_list(&d) }
    #[test] fn proxy_answers(d in bytes()) { f::proxy_answers(&d) }
    #[test] fn links(d in bytes()) { f::links(&d) }
    #[test] fn https_record(d in bytes()) { f::https_record(&d) }
    #[test] fn ranges(d in prop::collection::vec(any::<u8>(), 0..400)) { f::ranges(&d) }
}

#[test]
fn near_valid_records_and_lists_are_read_or_refused_never_trusted() {
    // A resume record claiming ranges past its size, overlapping, backwards, and huge numbers.
    for body in [
        r#"{"version":1,"urls":["x"],"size":100,"etag":null,"last_modified":null,"file_name":"a","done":[[0,500],[50,60],[90,10]]}"#,
        r#"{"version":1,"urls":[],"size":null,"etag":null,"last_modified":null,"file_name":"a","done":[[18446744073709551615,18446744073709551615]]}"#,
        r#"{"version":2,"urls":[],"size":1,"etag":null,"last_modified":null,"file_name":"a","done":[]}"#,
        r#"{"version":1,"done":"nope"}"#,
        "[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[",
    ] {
        f::resume_record(body.as_bytes());
    }
    let deep = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
    f::resume_record(deep.as_bytes());
    f::saved_list(deep.as_bytes());
    f::saved_list(
        br#"{"items":[1,null,"x",{"id":"nope"},{"id":18446744073709551615}],"next_id":18446744073709551615}"#,
    );
}

/// Inputs the fuzzers found (kept so they cannot come back).
#[test]
fn inputs_found_by_the_fuzzers() {
    f::dates_and_ranges(b"0,2 sep-21011102122121-6:9:0-GMT\xc2\x85");
    f::links(b"ws:oJ:\xff\xff@R?\xab\xab\x00\x85\xab@[");
    f::links(b"M://05938:\x9d@53\xff\xff\xff?\xf0\xff=\xd0/");
}
