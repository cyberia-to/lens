//! Every GPU backend against the CPU backend on random inputs: the same
//! permutation outputs (canonical limbs), the same least grinding nonce for
//! both nonce injections. A backend that is not built or has no device is
//! reported and skipped.

use cyber_lens_rspcs::backend::{Backend, Cpu, Inject, State, hash40_template};

const P: u64 = 0xFFFF_FFFF_0000_0001;

/// hemera 0.4's permutation vectors (`vectors/hemera.json` of cyber-hemera
/// 0.4.0, file sha-256 5b88d88a…dda5f): name, input, output (canonical limbs).
#[rustfmt::skip]
const HEMERA_PERMUTATION: [(&str, [u64; 16], [u64; 16]); 4] = [
    ("zeros",
     [0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000],
     [0x895cbbb878ed7b95, 0x4d9447e9b10d0a16, 0xeda4b52a1341bdfa, 0xecb0dde11b61b8f7, 0x882a552953fff61a, 0x301b343adb1d0f0d, 0xd3ca66a578b75857, 0x3be5ae56adc25b69, 0x3546e64a96c3aae1, 0xd68bd20423ae7095, 0x5eb69c0eb8b3397e, 0x40f3c6e8e6485294, 0xc90ce42c6d96dadf, 0x6ce65e1d2915ab36, 0xc6f8b4499590fb1e, 0xbe3974adef258033]),
    ("iota",
     [0x0000000000000000, 0x0000000000000001, 0x0000000000000002, 0x0000000000000003, 0x0000000000000004, 0x0000000000000005, 0x0000000000000006, 0x0000000000000007, 0x0000000000000008, 0x0000000000000009, 0x000000000000000a, 0x000000000000000b, 0x000000000000000c, 0x000000000000000d, 0x000000000000000e, 0x000000000000000f],
     [0x566c0cbb8e4baf40, 0x70bff2279d137b8d, 0xa8302c88173a9a23, 0x0dcfb7edffeaaf54, 0x3f623d7a8a5542ec, 0xf8d28758d3844017, 0x76c90e979516637d, 0xb0cce7d290e07756, 0xf000a79b1b3140d8, 0xa65c85e8d16bf499, 0x4ada4e8695b9af8d, 0x27bbbb5bf6f0777a, 0xac65b622281938a7, 0x54a28ec8783cd3ef, 0x88603f130241a3c3, 0x94dd7cec2bfb78b0]),
    ("p_minus_1",
     [0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000, 0xffffffff00000000],
     [0xb1e504b21678577a, 0x2cd37d8529eb67b9, 0xa949d6a8f4f2cf6c, 0x8b8d75c1d4a7a5a6, 0x64df9fb5f668aaa2, 0x4bbf169465a16dd9, 0xbfe3788762e3b834, 0x067638f8712f4d81, 0x83b2e259cdfcb4c3, 0xb120313f3125503b, 0x909811c4b91ada15, 0x22db33308c8de273, 0xf4541036a8280da0, 0x9659da63e426bdf7, 0xc4deaaa64131060a, 0x832c00eaf0bac9a7]),
    ("random",
     [0x856d9c28a9741a02, 0x86ad14d4430c32b6, 0xc366ae2c20764753, 0xce6336ec93771f1d, 0x1a79312058b39663, 0x3ca10c145535098f, 0x9e66e2665154e05c, 0xba96d597e9fdde9c, 0xa11665ed06c80221, 0x480c4fbc1a4b3a65, 0xb6a11497bd5f9551, 0x9cefea2e8b1c5e3b, 0xbf1e5a8e8a548847, 0x5d0032063244d097, 0xb0ba1fab0cea9cf6, 0x333d875f5b54b44f],
     [0xa6341eaea32413a5, 0x6011492b4a4849f5, 0xb7e83d614f05d91e, 0xb7806f1febb839e0, 0x7df4f5b00e17bfe6, 0xc25e2842099867bc, 0xb3fec268c09f4e06, 0xb5cf509e1511e4ba, 0xae2ede919fa51078, 0xda1c4befc75481ea, 0x524a2068acca0aba, 0xca9d616605b9b291, 0xf344c679905d27c9, 0xd7dd17a93f54a115, 0x2bbe8d9a5d07326f, 0x748c9cc68978afd2]),
];

fn rng(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

fn backends() -> Vec<cyber_lens_gpu::Selected> {
    let mut v = Vec::new();
    for (name, b) in [
        ("metal", cyber_lens_gpu::metal()),
        ("webgpu", cyber_lens_gpu::webgpu()),
    ] {
        match b {
            Ok(s) => v.push(s),
            Err(e) => {
                // LENS_GPU_REQUIRE=metal,webgpu turns a missing backend into a failure
                let required = std::env::var("LENS_GPU_REQUIRE").unwrap_or_default();
                assert!(
                    !required.split(',').any(|r| r == name),
                    "{name} required: {e}"
                );
                eprintln!("{name}: skipped ({e})")
            }
        }
    }
    v
}

/// A required backend must run the operation (no silent CPU fallback).
fn required(name: &str) -> bool {
    std::env::var("LENS_GPU_REQUIRE")
        .unwrap_or_default()
        .split(',')
        .any(|r| r == name)
}

fn random_states(n: usize, seed: u64) -> Vec<State> {
    let mut r = seed;
    (0..n)
        .map(|k| {
            core::array::from_fn(|i| match (k + i) % 7 {
                0 => 0,
                1 => P - 1,
                2 => rng(&mut r) % 4,
                _ => rng(&mut r) % P,
            })
        })
        .collect()
}

mod hash;
mod lines;
mod mine;
mod sbox;
mod trees;
