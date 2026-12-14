#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    confluo_engine::fuzzing::https_record(data);
});
