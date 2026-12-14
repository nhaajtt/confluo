#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    confluo_engine::fuzz_proof::signer_names(data);
});
