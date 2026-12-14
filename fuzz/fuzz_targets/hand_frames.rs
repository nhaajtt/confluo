#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    confluo_engine::hand::fuzz_frames(data);
});
