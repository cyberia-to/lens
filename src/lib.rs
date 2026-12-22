// ---
// tags: lens, rust
// crystal-type: source
// crystal-domain: comp
// ---
//! cyber-lens — polynomial commitment: five lenses for five algebras, and
//! the Reed–Solomon PCS (WHIR, TensorRs) zheng opens with.
//!
//! This facade crate re-exports the core trait, the five lens
//! constructions and `rspcs`.
//! For minimal dependencies, depend on `cyber-lens-core` (trait only) or
//! a specific construction crate.

// core: trait, types, transcript
pub use cyber_lens_core::*;

// constructions
pub use cyber_lens_assayer as assayer;
pub use cyber_lens_binius as binius;
pub use cyber_lens_brakedown as brakedown;
pub use cyber_lens_ikat as ikat;
pub use cyber_lens_porphyry as porphyry;
pub use cyber_lens_rspcs as rspcs;
pub use cyber_lens_rspcs::{TensorRs, TensorRsParams, Whir, WhirParams};

#[cfg(test)]
mod integration_tests;
