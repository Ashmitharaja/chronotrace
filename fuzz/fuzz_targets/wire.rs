//! Header/footer/parent decoders, varints and the sketch decoder on arbitrary bytes.
#![no_main]
use chronotrace_core::{approx::TraceSketch, varint, wire};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = wire::Header::decode(data);
    let _ = wire::Footer::decode(data);
    let _ = wire::ParentRef::decode(data);
    let _ = TraceSketch::decode(data);
    let mut p = 0;
    while p < data.len() {
        if varint::get_u64(data, &mut p).is_err() {
            break;
        }
    }
});
