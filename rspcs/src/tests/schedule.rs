//! The fixed-point schedules ([`crate::fixed`]) against the f64
//! derivation they replaced: the same shape for every parameter set in a
//! sweep that covers the tests, the benches, `examples/measure.rs` and
//! zheng's recursion profiles (fold up to 6, grinding up to 36).
//!
//! The f64 code below is the derivation as it stood before, kept only as
//! the reference here; it uses libm's log2/exp2 and is on no proof path.

use crate::fixed::{self, Fx};
use crate::soundness::{Regime, ext_field_bits, log2_add, mca_log2, proximity};
use crate::whir::{Decoding, RoundSpec};
use crate::{TensorConfig, TensorRsParams, WhirConfig, WhirParams};

fn fold_log_err(regime: Regime, r: u32, log_n: u32, fold: usize) -> f64 {
    let k = ext_field_bits();
    let list = 3f64.log2() + proximity(regime, r, log_n).log_list - k;
    (1..=fold)
        .map(|s| log2_add(list, mca_log2(regime, r, log_n - s as u32)))
        .fold(f64::NEG_INFINITY, f64::max)
}

fn ood_log_err(log_list: f64, m: usize, s: usize) -> f64 {
    if s == 0 {
        return if log_list == 0.0 {
            f64::NEG_INFINITY
        } else {
            0.0
        };
    }
    2.0 * log_list - 1.0 + s as f64 * (m as f64 - ext_field_bits())
}

fn whir_f64(params: &WhirParams, m: usize) -> Option<WhirConfig> {
    let k = usize::from(params.folding_factor);
    let r0 = u32::from(params.log_inv_rate);
    if m == 0 || k == 0 || r0 == 0 || m as u32 + r0 > 32 || params.pow_bits >= 64 {
        return None;
    }
    let target = f64::from(params.security_target);
    let pow_max = u32::from(params.pow_bits);
    let mut folds = vec![k.min(m)];
    let mut rem = m - folds[0];
    while rem > usize::from(params.max_final_vars) {
        let f = k.min(rem);
        folds.push(f);
        rem -= f;
    }
    let mut rounds = Vec::with_capacity(folds.len());
    let (mut mi, mut ri) = (m, r0);
    for &f in &folds {
        let log_n = mi as u32 + ri;
        let candidates: Vec<Regime> = match params.decoding {
            Decoding::Unique => vec![Regime::Unique],
            Decoding::Johnson => (3..=64).map(Regime::Johnson).collect(),
        };
        let mut best: Option<(usize, u32, Regime)> = None;
        for reg in candidates {
            let fold_bits = -fold_log_err(reg, ri, log_n, f);
            let fold_pow = (target - fold_bits).ceil().max(0.0) as u32;
            if fold_pow > pow_max {
                continue;
            }
            let prox = proximity(reg, ri, log_n);
            let need = (target - f64::from(pow_max.min(params.security_target.into()))).max(0.0);
            let t = ((need / -prox.log_one_minus_delta).ceil() as usize).max(1);
            if best.is_none_or(|(bt, bp, _)| (t, fold_pow) < (bt, bp)) {
                best = Some((t, fold_pow, reg));
            }
        }
        let (_, fold_pow, regime) = best.unwrap_or_else(|| {
            let reg = match params.decoding {
                Decoding::Unique => Regime::Unique,
                Decoding::Johnson => Regime::Johnson(3),
            };
            (0, pow_max, reg)
        });
        let log_list = proximity(regime, ri, log_n).log_list;
        let ood = match regime {
            Regime::Unique => 0,
            Regime::Johnson(_) => (1..64)
                .find(|&s| -ood_log_err(log_list, mi, s) >= target)
                .unwrap_or(64),
        };
        rounds.push(RoundSpec {
            num_vars: mi,
            fold: f,
            log_inv_rate: ri,
            log_domain: log_n,
            regime,
            ood,
            queries: 0,
            query_pow: pow_max.min(params.security_target.into()),
            fold_pow,
        });
        mi -= f;
        ri += f as u32 - 1;
    }
    for i in 0..rounds.len() {
        let cur = rounds[i];
        let prox = proximity(cur.regime, cur.log_inv_rate, cur.log_domain);
        let comb = rounds.get(i + 1).map(|next| {
            (
                proximity(next.regime, next.log_inv_rate, next.log_domain).log_list,
                next.ood,
            )
        });
        let mut t = 1;
        loop {
            let c = comb.map_or(f64::NEG_INFINITY, |(l, s)| {
                l + ((t + s) as f64).log2() - ext_field_bits()
            });
            let bits = -log2_add(t as f64 * prox.log_one_minus_delta, c) + f64::from(cur.query_pow);
            if bits >= target || t >= 1 << 16 {
                break;
            }
            t += 1;
        }
        let leaves = 1usize << cur.log_leaves();
        if t >= leaves {
            rounds[i].queries = leaves;
            rounds[i].query_pow = 0;
        } else {
            rounds[i].queries = t;
        }
    }
    Some(WhirConfig {
        num_vars: m,
        rounds,
        final_vars: rem,
    })
}

/// The f64 TensorRs derivation: `(row_vars, queries, pow_bits)`.
fn tensor_f64(params: &TensorRsParams, m: usize) -> Option<(usize, usize, u32)> {
    let r = u32::from(params.log_inv_rate);
    let query_bits = -((1.0 + (-(r as f64)).exp2()) / 2.0).log2();
    let shape = |rv: usize| {
        let col_vars = m - rv;
        let log_n = col_vars as u32 + r;
        if log_n > 32 {
            return None;
        }
        let need = (f64::from(params.security_target) - f64::from(params.pow_bits)).max(0.0);
        let q = ((need / query_bits).ceil() as usize).max(1);
        let n = 1usize << log_n;
        let (q, pow) = if q >= n {
            (n, 0)
        } else {
            (q, u32::from(params.pow_bits))
        };
        let t = (q as f64).min(n as f64);
        let path = (log_n as f64 - t.log2()).max(0.0);
        let est =
            48.0 * (1u64 << col_vars) as f64 + t * 8.0 * (1u64 << rv) as f64 + t * path * 32.0;
        Some((rv, q, pow, est))
    };
    let pick = match params.row_vars {
        Some(rv) => shape(usize::from(rv)),
        None => (0..=m).filter_map(shape).min_by(|a, b| a.3.total_cmp(&b.3)),
    };
    pick.map(|(rv, q, pow, _)| (rv, q, pow))
}

fn whir_sweep(rates: &[u8], folds: &[u8], pows: &[u8], targets: &[u16], finals: &[u8]) -> usize {
    let mut n = 0;
    for &decoding in &[Decoding::Johnson, Decoding::Unique] {
        for &r in rates {
            for &k in folds {
                for &pow in pows {
                    for &target in targets {
                        for &fin in finals {
                            let p = WhirParams {
                                log_inv_rate: r,
                                folding_factor: k,
                                security_target: target,
                                pow_bits: pow,
                                decoding,
                                max_final_vars: fin,
                            };
                            for m in 1..=(32 - usize::from(r)).min(26) {
                                let want = whir_f64(&p, m);
                                let got = WhirConfig::derive(&p, m).ok();
                                assert_eq!(got, want, "{p:?} m={m}");
                                n += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    n
}

#[test]
fn whir_schedules_match_the_f64_derivation() {
    let n = whir_sweep(
        &[1, 2, 3, 4],
        &[1, 2, 4, 5],
        &[0, 16, 24, 32],
        &[100, 128],
        &[0, 8],
    );
    assert!(n > 4000, "{n}");
}

#[test]
#[ignore = "heavy: the wide sweep; run by CI job `heavy` (cargo test --release -- --ignored)"]
fn whir_schedules_match_the_f64_derivation_wide() {
    whir_sweep(
        &[1, 2, 3, 4, 5, 6],
        &[1, 2, 3, 4, 5, 6],
        &[0, 16, 20, 24, 28, 32, 36],
        &[80, 128, 160],
        &[0, 4, 8],
    );
}

#[test]
fn tensor_shapes_match_the_f64_derivation() {
    for r in [1u8, 2, 3, 4, 5, 6, 8, 12, 16, 31] {
        for pow in [0u8, 6, 8, 16, 20, 24, 30, 32, 40, 63] {
            for target in [40u16, 64, 80, 100, 112, 128, 160, 192, 256] {
                for row_vars in [None, Some(0), Some(3), Some(7)] {
                    let p = TensorRsParams {
                        log_inv_rate: r,
                        security_target: target,
                        pow_bits: pow,
                        row_vars,
                    };
                    for m in 0..=30 {
                        let got = TensorConfig::derive(&p, m)
                            .ok()
                            .map(|c| (c.row_vars, c.queries, c.pow_bits));
                        if row_vars.is_some_and(|rv| usize::from(rv) > m) {
                            assert_eq!(got, None);
                            continue;
                        }
                        assert_eq!(got, tensor_f64(&p, m), "{p:?} m={m}");
                    }
                }
            }
        }
    }
}

#[test]
fn fixed_logs_agree_with_libm_to_40_bits() {
    for (num, den) in [
        (3u128, 1u128),
        (5, 4),
        (7, 6),
        (129, 128),
        (1, 3),
        (1 << 40, 7),
        (u128::from(nebu::field::P), 1),
    ] {
        let x = fixed::log2_ratio(num, den).to_f64();
        let y = (num as f64 / den as f64).log2();
        assert!((x - y).abs() < 1e-12, "{num}/{den}: {x} vs {y}");
    }
    for (a, b) in [
        (-3.0, -5.0),
        (-100.0, -100.0),
        (-1.5, -80.25),
        (0.0, -200.0),
    ] {
        let fa = Fx((a * (1u64 << fixed::FRAC) as f64) as i128);
        let fb = Fx((b * (1u64 << fixed::FRAC) as f64) as i128);
        let x = fixed::log2_add(fa, fb).to_f64();
        assert!((x - log2_add(a, b)).abs() < 1e-12, "{a} {b}: {x}");
    }
    assert!((crate::soundness::exact::ext_field_bits().to_f64() - ext_field_bits()).abs() < 1e-12);
}
