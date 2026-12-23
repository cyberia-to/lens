//! A zero partial S-box input in every batch position.

use super::*;

/// States whose first partial S-box input is zero (0⁷ = 0), built
/// backwards from the target through the first six full rounds and the
/// initial external layer; placed among ordinary states at every position
/// of a group of eight, so each lane of a multi-state GPU thread meets one
/// (the fast kernels carry non-canonical representatives: a zero may
/// arrive as p).
#[test]
fn a_zero_partial_sbox_input_in_every_batch_position() {
    use nebu::Goldilocks as G;
    let rc = cyber_lens_gpu::consts::round_constants();
    let ic = cyber_lens_gpu::consts::INTERNAL;
    // the Poseidon2 reference block, as a matrix (not the addition schedule)
    const M4: [[u64; 4]; 4] = [[5, 7, 1, 3], [4, 6, 1, 1], [1, 3, 5, 7], [1, 1, 4, 6]];
    let mat4 = |x: [G; 4]| -> [G; 4] {
        core::array::from_fn(|r| (0..4).fold(G::ZERO, |a, c| a + G::new(M4[r][c]) * x[c]))
    };
    let external = |s: [G; 16]| -> [G; 16] {
        let mut y = [G::ZERO; 16];
        for c in 0..4 {
            let m = mat4([s[4 * c], s[4 * c + 1], s[4 * c + 2], s[4 * c + 3]]);
            y[4 * c..4 * c + 4].copy_from_slice(&m);
        }
        let mut out = y;
        for k in 0..4 {
            let sum = y[k] + y[4 + k] + y[8 + k] + y[12 + k];
            for c in 0..4 {
                out[4 * c + k] = y[4 * c + k] + sum;
            }
        }
        out
    };
    // the external layer's inverse by Gauss–Jordan on its matrix
    let mut m = [[G::ZERO; 32]; 16];
    for j in 0..16 {
        let mut e = [G::ZERO; 16];
        e[j] = G::ONE;
        let col = external(e);
        for i in 0..16 {
            m[i][j] = col[i];
        }
        m[j][16 + j] = G::ONE;
    }
    for c in 0..16 {
        let piv = (c..16).find(|&r| m[r][c] != G::ZERO).expect("invertible");
        m.swap(c, piv);
        let inv = m[c][c].inv();
        for x in m[c].iter_mut() {
            *x *= inv;
        }
        for r in 0..16 {
            if r != c && m[r][c] != G::ZERO {
                let f = m[r][c];
                let row = m[c];
                for (x, y) in m[r].iter_mut().zip(row) {
                    *x -= f * y;
                }
            }
        }
    }
    let inv_external = |s: [G; 16]| -> [G; 16] {
        core::array::from_fn(|i| (0..16).fold(G::ZERO, |a, j| a + m[i][16 + j] * s[j]))
    };
    // 7⁻¹ mod p − 1
    let pm1 = (P - 1) as i128;
    let e7 = {
        let (mut a, mut b, mut x0, mut x1) = (7i128, pm1, 1i128, 0i128);
        while b != 0 {
            let q = a / b;
            (a, b) = (b, a - q * b);
            (x0, x1) = (x1, x0 - q * x1);
        }
        assert_eq!(a, 1);
        x0.rem_euclid(pm1)
    };
    let root7 = |x: G| x.exp(e7 as u64);
    let mut r = 0x2e70u64;
    let crafted = |r: &mut u64| -> State {
        let mut t: [G; 16] = core::array::from_fn(|_| G::new(rng(r) % P));
        t[0] = G::ZERO - G::new(rc[ic]);
        let mut s = t;
        for round in (0..6).rev() {
            s = inv_external(s);
            for i in 0..16 {
                s[i] = root7(s[i]) - G::new(rc[round * 16 + i]);
            }
        }
        s = inv_external(s);
        // forward check: lane 0 + c₀ is zero before the first partial S-box
        let mut f = external(s);
        for round in 0..6 {
            for i in 0..16 {
                f[i] = (f[i] + G::new(rc[round * 16 + i])).exp(7);
            }
            f = external(f);
        }
        assert_eq!(f[0] + G::new(rc[ic]), G::ZERO);
        core::array::from_fn(|i| s[i].as_u64())
    };
    for sb in backends() {
        for pos in 0..8 {
            let mut states = random_states(4099, 7 + pos as u64);
            for k in 0..64 {
                states[pos + 8 * k] = crafted(&mut r);
            }
            let mut want = states.clone();
            Cpu.permute(&mut want);
            let mut got = states;
            sb.backend.permute(&mut got);
            assert_eq!(
                got,
                want,
                "{} zero at batch position {pos}",
                sb.backend.name()
            );
        }
    }
}
