//! Parameter checks: a grinding difficulty past one 64-bit limb is
//! rejected at every door (headers, schedules, the nonce check).

use cyber_lens_core::{PcsError, Transcript};

use crate::{TensorConfig, TensorRsParams, WhirConfig, WhirParams};

#[test]
fn pow_bits_of_64_or_more_are_rejected() {
    for bits in [64u8, 65, 200, 255] {
        let w = WhirParams {
            pow_bits: bits,
            ..WhirParams::default()
        };
        let mut h = WhirParams::default().header();
        h[3] = bits;
        assert_eq!(WhirParams::from_header(h).unwrap_err(), PcsError::Malformed);
        assert_eq!(WhirConfig::derive(&w, 10).unwrap_err(), PcsError::Shape);

        let t = TensorRsParams {
            pow_bits: bits,
            ..TensorRsParams::default()
        };
        let mut h = TensorRsParams::default().header();
        h[2] = bits;
        assert_eq!(
            TensorRsParams::from_header(h).unwrap_err(),
            PcsError::Malformed
        );
        assert_eq!(TensorConfig::derive(&t, 10).unwrap_err(), PcsError::Shape);

        let mut tr = Transcript::new(b"pow");
        assert!(!crate::pow::check(&mut tr, u32::from(bits), 0));
    }
    let mut h = WhirParams::default().header();
    h[3] = 63;
    assert_eq!(WhirParams::from_header(h).unwrap().pow_bits, 63);
    let mut h = TensorRsParams::default().header();
    h[2] = 63;
    assert_eq!(TensorRsParams::from_header(h).unwrap().pow_bits, 63);
}
