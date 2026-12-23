//! Permutations, edge states, grinding and states per thread.

use super::*;
use crate::mine::mine_job;

#[test]
fn permutations_equal_cpu() {
    for s in backends() {
        for n in [4096usize, 5000, 70_001] {
            let input = random_states(n, n as u64 * 31 + 1);
            let mut want = input.clone();
            Cpu.permute(&mut want);
            let mut got = input.clone();
            s.backend.permute(&mut got);
            let bad = got.iter().zip(&want).position(|(a, b)| a != b);
            assert_eq!(
                bad,
                None,
                "{} ({}) n={n}: first differing state",
                s.backend.name(),
                s.device
            );
        }
    }
}

/// Edge states against hemera's own single permutation (not the batched
/// CPU backend): zeros, p − 1 everywhere, unit vectors, alternating 0 and
/// p − 1, small values; each repeated so every lane of a GPU thread sees it.
#[test]
fn edge_states_equal_hemera() {
    let mut edges: Vec<State> = vec![[0; 16], [P - 1; 16], [1; 16], [2; 16]];
    for j in 0..16 {
        let mut e = [0u64; 16];
        e[j] = 1;
        edges.push(e);
        let mut e = [0u64; 16];
        e[j] = P - 1;
        edges.push(e);
    }
    edges.push(core::array::from_fn(|i| if i % 2 == 0 { 0 } else { P - 1 }));
    edges.push(core::array::from_fn(|i| i as u64));
    // the published vectors pin the CPU permutation this suite compares to
    for (name, input, output) in HEMERA_PERMUTATION {
        let mut h = input.map(cyber_hemera::field::Goldilocks::new);
        cyber_hemera::permutation::permute(&mut h);
        assert_eq!(
            h.map(|x| x.as_canonical_u64()),
            output,
            "hemera 0.4 vector {name}"
        );
        edges.push(input);
    }
    let want: Vec<State> = edges
        .iter()
        .map(|s| {
            let mut h = s.map(cyber_hemera::field::Goldilocks::new);
            cyber_hemera::permutation::permute(&mut h);
            h.map(|x| x.as_canonical_u64())
        })
        .collect();
    for s in backends() {
        for reps in [1usize, 4099] {
            let input: Vec<State> = (0..reps * edges.len())
                .map(|k| edges[k % edges.len()])
                .collect();
            let mut got = input.clone();
            s.backend.permute(&mut got);
            for (k, g) in got.iter().enumerate() {
                assert_eq!(
                    g,
                    &want[k % edges.len()],
                    "{} edge {} (copy {})",
                    s.backend.name(),
                    k % edges.len(),
                    k / edges.len()
                );
            }
        }
    }
}

#[test]
fn grinding_finds_the_cpu_nonce() {
    let mut r = 0x5eed_u64;
    for s in backends() {
        for round in 0..12 {
            let bits = 1 + (round % 18) as u32;
            let template: State = core::array::from_fn(|_| rng(&mut r) % P);
            let lane = (rng(&mut r) % 9) as usize;
            let mut t = template;
            t[lane] = 0;
            let want = Cpu.grind(&t, Inject::lane(lane), bits);
            let got = s.backend.grind(&t, Inject::lane(lane), bits);
            assert_eq!(got, want, "{} lane {lane} bits {bits}", s.backend.name());

            let mut seed = [0u8; 32];
            for b in seed.iter_mut() {
                *b = rng(&mut r) as u8;
            }
            let t = hash40_template(&seed);
            let want = Cpu.grind(&t, Inject::hash40(), bits);
            let got = s.backend.grind(&t, Inject::hash40(), bits);
            assert_eq!(got, want, "{} hash40 bits {bits}", s.backend.name());
        }
    }
}

#[test]
fn grinding_past_the_first_dispatch() {
    // dispatches start at 2^bits and double: over 32 seeds at 12 and 20
    // bits the least nonce lies beyond the first dispatch in about a third
    // of the cases (several dispatches); every backend returns the least
    for bits in [12u32, 20] {
        let seeds = if bits == 12 { 32u8 } else { 4 };
        for seed in 0..seeds {
            let t = hash40_template(&[seed.wrapping_mul(29).wrapping_add(7); 32]);
            let want = Cpu.grind(&t, Inject::hash40(), bits);
            for s in backends() {
                assert_eq!(
                    s.backend.grind(&t, Inject::hash40(), bits),
                    want,
                    "{} bits {bits} seed {seed} (nonce {want})",
                    s.backend.name()
                );
            }
        }
    }
}

#[cfg(all(feature = "metal", target_os = "macos", target_arch = "aarch64"))]
#[test]
fn metal_states_per_thread_equal_cpu() {
    // several independent states per GPU thread, interleaved round by
    // round; a ragged tail (n not a multiple of k) and zero lanes included
    for k in [1usize, 2, 3, 4, 8] {
        let Ok(m) = cyber_lens_gpu::metal::Metal::with_states_per_thread(k) else {
            assert!(
                std::env::var("LENS_GPU_REQUIRE")
                    .unwrap_or_default()
                    .split(',')
                    .all(|r| r != "metal"),
                "metal required"
            );
            eprintln!("metal: skipped");
            return;
        };
        let mut input = random_states(4099, k as u64);
        input[5] = [0; 16];
        let mut want = input.clone();
        Cpu.permute(&mut want);
        let mut got = input;
        m.permute(&mut got);
        assert_eq!(got, want, "k={k}");
        let t = hash40_template(&[k as u8; 32]);
        assert_eq!(
            m.grind(&t, Inject::hash40(), 12),
            Cpu.grind(&t, Inject::hash40(), 12),
            "k={k}"
        );
        // header mining at k states a thread: the CPU's nonce, and it
        // verifies with hemera's hash of the header
        let mut msg = [0u8; 168];
        for (i, b) in msg.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(13).wrapping_add(k as u8);
        }
        let target = [0, 0, 0, 1u64 << 53];
        let job = mine_job(&msg, target);
        let base = 3 + ((k as u128) << 70);
        let got = m.mine(&job, base, 1 << 15).expect("mine");
        assert_eq!(
            got,
            cyber_lens_gpu::mine::cpu(&job, base, 1 << 15),
            "k={k} mine"
        );
        let n = base + u128::from(got.expect("a nonce in 2^15 at 2^245"));
        msg[24..40].copy_from_slice(&n.to_le_bytes());
        let h = cyber_hemera::hash(&msg);
        let d: [u64; 4] = core::array::from_fn(|i| {
            u64::from_le_bytes(h.as_bytes()[8 * i..8 * i + 8].try_into().expect("8 bytes"))
        });
        assert!(
            cyber_lens_gpu::mine::below(&d, &target),
            "k={k}: hemera::hash of the mined header"
        );
    }
}
