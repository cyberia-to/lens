//! Coset NTTs, sponges, program line sums and line sessions.

use super::*;

#[test]
fn coset_ntts_equal_cpu() {
    let mut r = 99u64;
    for s in backends() {
        for log_n in [12u32, 13, 16] {
            let coeffs: Vec<u64> = (0..1u64 << log_n).map(|_| rng(&mut r) % P).collect();
            let shifts: Vec<u64> = (0..4).map(|_| rng(&mut r) % P).chain([1]).collect();
            assert_eq!(
                s.backend.coset_ntt(&coeffs, &shifts),
                Cpu.coset_ntt(&coeffs, &shifts),
                "{} log_n {log_n}",
                s.backend.name()
            );
        }
    }
}

#[test]
fn sponges_equal_cpu() {
    let mut r = 1234u64;
    for s in backends() {
        for (rate, blocks, items) in [(9usize, 1usize, 4096usize), (9, 6, 5000), (8, 3, 4097)] {
            let init: State = core::array::from_fn(|i| if i == rate { 2 } else { rng(&mut r) % 3 });
            let lanes: Vec<u64> = (0..items * rate * blocks)
                .map(|_| rng(&mut r) % P)
                .collect();
            assert_eq!(
                s.backend.sponge(&init, rate, blocks, &lanes),
                Cpu.sponge(&init, rate, blocks, &lanes),
                "{} rate {rate} blocks {blocks}",
                s.backend.name()
            );
        }
    }
}

#[test]
fn program_line_sums_equal_cpu() {
    use cyber_lens_rspcs::program::{OP_MULB, Program, from_fp3};
    let mut r = 4242u64;
    for s in backends() {
        let inputs = 23usize;
        let consts: Vec<[u64; 3]> = (0..6)
            .map(|_| [rng(&mut r) % P, rng(&mut r) % P, rng(&mut r) % P])
            .chain([[9, 0, 0]])
            .collect();
        let base = (inputs + consts.len()) as u32;
        let mut ops = Vec::new();
        for k in 0..400u32 {
            let avail = base + k;
            let code = (rng(&mut r) % 5) as u8;
            let a = (rng(&mut r) % avail as u64) as u32;
            let b = if code == OP_MULB {
                (consts.len() - 1) as u32
            } else {
                (rng(&mut r) % avail as u64) as u32
            };
            ops.push((code, a, b));
        }
        let prog = Program::from_slots(&ops, consts, inputs, base + 399);
        let pairs = 3000usize;
        // random limbs, and runs of edge limbs (p − 1, p − 2^32, 0, 1):
        // the Fp3 product's wide sums at their largest
        let edge = [P - 1, P - (1 << 32), 0, 1, P - 1, P - 1];
        let cols: Vec<[u64; 3]> = (0..inputs * 2 * pairs)
            .map(|j| {
                if j % 7 < 3 {
                    [edge[j % 6], edge[(j + 1) % 6], edge[(j + 4) % 6]]
                } else {
                    [rng(&mut r) % P, rng(&mut r) % P, rng(&mut r) % P]
                }
            })
            .collect();
        let mut weights: Vec<[u64; 3]> = (0..pairs)
            .map(|_| [rng(&mut r) % P, rng(&mut r) % P, rng(&mut r) % P])
            .collect();
        weights[7] = [0, 0, 0];
        let xs = [0u64, 2, 3, 4, 5, 6, 7];
        let want = Cpu.line_sums(&prog, &cols, &weights, &xs);
        assert_eq!(
            s.backend.line_sums(&prog, &cols, &weights, &xs),
            want,
            "{} regs {}",
            s.backend.name(),
            prog.regs
        );
        let _ = from_fp3;
    }
}

#[test]
fn line_sessions_equal_the_cpu_session() {
    use cyber_lens_rspcs::backend::{CpuSession, LineSession};
    use cyber_lens_rspcs::program::{OP_MULB, Program};
    let mut r = 999u64;
    for s in backends() {
        let inputs = 11usize;
        let consts: Vec<[u64; 3]> = (0..3)
            .map(|_| [rng(&mut r) % P, rng(&mut r) % P, rng(&mut r) % P])
            .chain([[5, 0, 0]])
            .collect();
        let base = (inputs + consts.len()) as u32;
        let ops: Vec<(u8, u32, u32)> = (0..150u32)
            .map(|k| {
                let code = (rng(&mut r) % 5) as u8;
                let a = (rng(&mut r) % (base + k) as u64) as u32;
                let b = if code == OP_MULB {
                    (consts.len() - 1) as u32
                } else {
                    (rng(&mut r) % (base + k) as u64) as u32
                };
                (code, a, b)
            })
            .collect();
        let prog = Program::from_slots(&ops, consts, inputs, base + 149);
        let len = 1usize << 13;
        let cols: Vec<[u64; 3]> = (0..inputs * len)
            .map(|_| [rng(&mut r) % P, rng(&mut r) % P, rng(&mut r) % P])
            .collect();
        let Some(mut dev) = s.backend.line_session(&prog, &cols, len) else {
            assert!(
                !required(s.backend.name()),
                "{}: no line session",
                s.backend.name()
            );
            continue;
        };
        let mut cpu = CpuSession::new(&prog, &cols, len);
        let mut rows = len;
        while rows >= 2 {
            let weights: Vec<[u64; 3]> = (0..rows / 2)
                .map(|_| [rng(&mut r) % P, rng(&mut r) % P, rng(&mut r) % P])
                .collect();
            let xs = [0u64, 2, 3, 5];
            assert_eq!(
                dev.sums(&weights, &xs),
                cpu.sums(&weights, &xs),
                "{} rows {rows}",
                s.backend.name()
            );
            let alpha = [rng(&mut r) % P, rng(&mut r) % P, rng(&mut r) % P];
            dev.fold(alpha);
            cpu.fold(alpha);
            rows /= 2;
            assert_eq!(
                dev.columns(),
                cpu.columns(),
                "{} columns at {rows} rows",
                s.backend.name()
            );
        }
        assert_eq!(dev.firsts(), cpu.firsts(), "{}", s.backend.name());
    }
}

/// The asynchronous WebGPU path (a browser's): the same results, awaited
/// through the map callback without a blocking device wait.
#[cfg(feature = "webgpu")]
#[test]
fn webgpu_async_ops_equal_cpu() {
    use cyber_lens_rspcs::backend::merkle_levels_reference;
    let w = match cyber_lens_gpu::webgpu::WebGpu::new() {
        Ok(w) => w,
        Err(e) => {
            assert!(!required("webgpu"), "{e}");
            return;
        }
    };
    let mut r = 5u64;
    let coeffs: Vec<u64> = (0..1u64 << 13).map(|_| rng(&mut r) % P).collect();
    let shifts = [3u64, 7, 1];
    let got = pollster::block_on(w.coset_ntt_async(&coeffs, &shifts)).expect("async ntt");
    assert_eq!(got, Cpu.coset_ntt(&coeffs, &shifts));
    let leaves: Vec<[u64; 4]> = (0..1usize << 12)
        .map(|_| core::array::from_fn(|_| rng(&mut r) % P))
        .collect();
    let arities = [4usize, 4, 4, 4, 4, 4];
    let got = pollster::block_on(w.merkle_levels_async(&leaves, &arities, 0x6e6f6465))
        .expect("async levels");
    assert_eq!(got, merkle_levels_reference(&leaves, &arities, 0x6e6f6465));
}
