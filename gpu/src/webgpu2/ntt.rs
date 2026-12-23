//! Coset NTTs on the device: a workgroup-memory block of stages, the rest
//! one dispatch each.

use super::*;

/// `tw[h + i] = ω_{2h}^i` (nebu's roots).
pub(super) fn twiddles(n: usize) -> Vec<u64> {
    use nebu::Goldilocks as G;
    let mut tw = vec![0u64; n.max(2)];
    let mut h = 1;
    while h < n {
        let w = G::new(7).exp((nebu::field::P - 1) / (2 * h) as u64);
        let mut x = G::ONE;
        for i in 0..h {
            tw[h + i] = x.as_u64();
            x *= w;
        }
        h *= 2;
    }
    tw
}

pub fn coset_ntt(c: &Ctx<'_>, coeffs: &[u64], shifts: &[u64]) -> Option<Vec<Vec<u64>>> {
    let n = coeffs.len();
    let total = n * shifts.len();
    if total as u64 * 8 > c.max_storage || n < 2 {
        return None;
    }
    let log_n = n.trailing_zeros();
    let coef = c.storage(&limbs_bytes(coeffs), false);
    let sh = c.storage(&limbs_bytes(shifts), false);
    let tw = c.storage(&limbs_bytes(&twiddles(n)), false);
    let data = c.empty((total * 8) as u64);
    let mut enc = c.encoder();
    c.ntt(&mut enc, &coef, 0, &data, 0, &sh, &tw, log_n, shifts.len());
    let raw = c.submit_read(enc, &data, 0, (total * 8) as u64);
    let flat: Vec<u64> = raw
        .chunks_exact(8)
        .map(|b| u64::from_le_bytes(b.try_into().expect("8")))
        .collect();
    Some(flat.chunks_exact(n).map(<[u64]>::to_vec).collect())
}

/// Asynchronous operations for targets that cannot block (a browser's
/// main thread): the same encodings as the synchronous ones, the readback
/// awaited.
pub async fn coset_ntt_async(c: &Ctx<'_>, coeffs: &[u64], shifts: &[u64]) -> Option<Vec<Vec<u64>>> {
    let n = coeffs.len();
    let total = n * shifts.len();
    if total as u64 * 8 > c.max_storage || n < 2 {
        return None;
    }
    let coef = c.storage(&limbs_bytes(coeffs), false);
    let sh = c.storage(&limbs_bytes(shifts), false);
    let tw = c.storage(&limbs_bytes(&twiddles(n)), false);
    let data = c.empty((total * 8) as u64);
    let mut enc = c.encoder();
    c.ntt(
        &mut enc,
        &coef,
        0,
        &data,
        0,
        &sh,
        &tw,
        n.trailing_zeros(),
        shifts.len(),
    );
    let read = c.submit_copy(enc, &data, 0, (total * 8) as u64);
    let raw = c.read_async(read, (total * 8) as u64).await;
    let flat: Vec<u64> = raw
        .chunks_exact(8)
        .map(|b| u64::from_le_bytes(b.try_into().expect("8")))
        .collect();
    Some(flat.chunks_exact(n).map(<[u64]>::to_vec).collect())
}
