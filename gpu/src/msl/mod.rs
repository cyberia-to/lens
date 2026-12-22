//! Metal Shading Language source: Goldilocks over native `ulong` (`mulhi`
//! for the high product of the permutation's multiplications), hemera's permutation (0.4: x⁷ in all 60 rounds,
//! the Poseidon2 reference 4×4 block) with its 240 constants inlined (the
//! compiler sees them as literals), and the kernels.
//!
//! Every value a kernel stores is canonical (`< p`), matching the CPU.

use std::fmt::Write;

use crate::consts;

mod field;
mod kernels;

use field::FIELD;
use kernels::KERNELS;

/// The whole library source, `k` states per thread.
pub fn source(k: usize) -> String {
    let mut s = String::new();
    s.push_str("#include <metal_stdlib>\nusing namespace metal;\n");
    writeln!(s, "#define K {k}").expect("fmt");
    write!(s, "constant ulong RC[240] = {{").expect("fmt");
    for (i, c) in consts::round_constants().iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        write!(s, "0x{c:016x}UL").expect("fmt");
    }
    s.push_str("};\nconstant ulong DIAG[16] = {");
    for (i, c) in consts::diag().iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        write!(s, "0x{c:016x}UL").expect("fmt");
    }
    s.push_str("};\n");
    let d0p1 = (u128::from(consts::diag()[0]) + 1) % 0xFFFF_FFFF_0000_0001u128;
    writeln!(s, "constant ulong D0P1 = 0x{d0p1:016x}UL;").expect("fmt");
    s.push_str(FIELD);
    s.push_str(KERNELS);
    s.push_str(crate::msl_tree::BYTE_TREE);
    s
}

/// `source` with a diagnostic nonce: every kernel gains an unused
/// `[[thread_index_in_simdgroup]]` argument named after the nonce, so both
/// the OS front-end cache (source text) and back-end cache (function
/// bitcode) have never seen it. Cold-start measurements only; outputs are
/// unchanged (the argument is never read).
pub fn with_nonce(source: &str, nonce: &str) -> String {
    let clean: String = nonce
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let arg = format!("uint lens_nonce_{clean} [[thread_index_in_simdgroup]], ");
    let mut out = String::with_capacity(source.len() + 64 * 16);
    let mut rest = source;
    while let Some(i) = rest.find("kernel void ") {
        let open = i + rest[i..].find('(').expect("kernel signature") + 1;
        out.push_str(&rest[..open]);
        out.push_str(&arg);
        rest = &rest[open..];
    }
    out.push_str(rest);
    out
}
