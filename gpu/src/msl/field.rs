//! The field and hemera's permutation in MSL: Goldilocks over `ulong`, the
//! reference and the fast lane-interleaved permutation.

pub(super) const FIELD: &str = r#"
#include <metal_stdlib>
using namespace metal;

constant ulong P = 0xFFFFFFFF00000001UL;
constant ulong EPS = 0xFFFFFFFFUL; // 2^64 mod p

// canonical inputs, canonical output
static inline ulong gadd(ulong a, ulong b) {
    ulong s = a + b;
    if (s < a) s += EPS;
    if (s >= P) s -= P;
    return s;
}

static inline ulong gsub(ulong a, ulong b) {
    ulong d = a - b;
    if (a < b) d += P;
    return d;
}

// the 128-bit value hi·2^64 + lo, reduced: 2^64 ≡ 2^32 − 1, 2^96 ≡ −1
static inline ulong red(ulong lo, ulong hi) {
    ulong hh = hi >> 32;
    ulong hl = hi & EPS;
    ulong t0 = lo - hh;
    if (lo < hh) t0 -= EPS;
    ulong t1 = (hl << 32) - hl;
    ulong r = t0 + t1;
    if (r < t1) r += EPS;
    if (r >= P) r -= P;
    return r;
}

// 32-bit limb products (one mul + mulhi each); squaring shares the cross term
static inline ulong gmul(ulong a, ulong b) {
    uint a0 = (uint)a, a1 = (uint)(a >> 32), b0 = (uint)b, b1 = (uint)(b >> 32);
    ulong p00 = (ulong)a0 * b0;
    ulong p01 = (ulong)a0 * b1;
    ulong p10 = (ulong)a1 * b0;
    ulong p11 = (ulong)a1 * b1;
    ulong mid = p01 + p10;
    ulong mc = mid < p01 ? (1UL << 32) : 0;
    ulong lo = p00 + (mid << 32);
    ulong hi = p11 + (mid >> 32) + mc + (lo < p00 ? 1 : 0);
    return red(lo, hi);
}
static inline ulong gsqr(ulong a) {
    uint a0 = (uint)a, a1 = (uint)(a >> 32);
    ulong p00 = (ulong)a0 * a0;
    ulong p01 = (ulong)a0 * a1;
    ulong p11 = (ulong)a1 * a1;
    ulong lo = p00 + (p01 << 33);
    ulong hi = p11 + (p01 >> 31) + (lo < p00 ? 1 : 0);
    return red(lo, hi);
}

static inline ulong pow7(ulong x) {
    ulong x2 = gsqr(x);
    ulong x3 = gmul(x2, x);
    ulong x4 = gsqr(x2);
    return gmul(x3, x4);
}

// the Poseidon2 reference block [[5,7,1,3],[4,6,1,1],[1,3,5,7],[1,1,4,6]]
// (hemera `apply_mat4`: eight additions, four doublings)
static inline void mat4(thread ulong* x) {
    ulong t0 = gadd(x[0], x[1]);
    ulong t1 = gadd(x[2], x[3]);
    ulong t2 = gadd(gadd(x[1], x[1]), t1);
    ulong t3 = gadd(gadd(x[3], x[3]), t0);
    ulong t1d = gadd(t1, t1);
    ulong t0d = gadd(t0, t0);
    ulong t4 = gadd(gadd(t1d, t1d), t3);
    ulong t5 = gadd(gadd(t0d, t0d), t2);
    x[0] = gadd(t3, t5);
    x[1] = t5;
    x[2] = gadd(t2, t4);
    x[3] = t4;
}

static inline void external(thread ulong* s) {
    for (int c = 0; c < 4; c++) mat4(s + 4 * c);
    for (int k = 0; k < 4; k++) {
        ulong sum = gadd(gadd(s[k], s[4 + k]), gadd(s[8 + k], s[12 + k]));
        s[k] = gadd(s[k], sum);
        s[4 + k] = gadd(s[4 + k], sum);
        s[8 + k] = gadd(s[8 + k], sum);
        s[12 + k] = gadd(s[12 + k], sum);
    }
}

static inline void full_round(thread ulong* s, int r) {
    for (int i = 0; i < 16; i++) s[i] = pow7(gadd(s[i], RC[r * 16 + i]));
    external(s);
}

// the definitional permutation, one state: M_E, 6 full rounds, 48 partial
// rounds (x⁷ on lane 0, M_I = 1 + diag(d)), 6 full rounds; canonical
// throughout. The kernels run `permute_k`; this is its readable twin.
static inline void permute_ref(thread ulong* s) {
    external(s);
    for (int r = 0; r < 6; r++) full_round(s, r);
    for (int r = 0; r < 48; r++) {
        s[0] = pow7(gadd(s[0], RC[192 + r]));
        ulong sum = s[0];
        for (int i = 1; i < 16; i++) sum = gadd(sum, s[i]);
        for (int i = 0; i < 16; i++) s[i] = gadd(gmul(s[i], DIAG[i]), sum);
    }
    for (int r = 6; r < 12; r++) full_round(s, r);
}


// ── the fast permutation: hemera's CPU kernel structure on the GPU ──
// Representatives stay below 2^64 (not canonical) between operations:
// one reduction per product, sums accumulated wide (64-bit low word and a
// small high count) and reduced once, the partial rounds' next S-box
// input carried as x' = (d0+1)·y + (Σ_{i≥1} s_i + c), K independent
// states interleaved round by round (instruction-level parallelism only:
// x⁷ shares nothing across states). Field-equal to `permute_ref`; outputs
// canonical.

static inline ulong rwide(ulong lo, ulong hi) {
    ulong hh = hi >> 32;
    ulong hl = hi & EPS;
    ulong t0 = lo - hh;
    if (lo < hh) t0 -= EPS;
    ulong t1 = (hl << 32) - hl;
    ulong r = t0 + t1;
    if (r < t1) r += EPS;
    return r;
}
static inline void prod(ulong a, ulong b, thread ulong& lo, thread ulong& hi) {
    lo = a * b;
    hi = mulhi(a, b);
}
static inline ulong fmul(ulong a, ulong b) { ulong lo, hi; prod(a, b, lo, hi); return rwide(lo, hi); }
static inline ulong fsqr(ulong a) {
    uint a0 = (uint)a, a1 = (uint)(a >> 32);
    ulong p00 = (ulong)a0 * a0;
    ulong p01 = (ulong)a0 * a1;
    ulong p11 = (ulong)a1 * a1;
    ulong lo = p00 + (p01 << 33);
    ulong hi = p11 + (p01 >> 31) + (lo < p00 ? 1 : 0);
    return rwide(lo, hi);
}
static inline ulong fsqn(ulong x, int n) { for (int i = 0; i < n; i++) x = fsqr(x); return x; }
static inline ulong fmuladd(ulong a, ulong b, ulong c) {
    ulong lo, hi;
    prod(a, b, lo, hi);
    ulong l2 = lo + c;
    hi += (l2 < lo) ? 1 : 0;
    return rwide(l2, hi);
}
// any representatives
static inline ulong fadd(ulong a, ulong b) {
    ulong s = a + b;
    ulong s2 = s + ((s < a) ? EPS : 0);
    return s2 + ((s2 < s) ? EPS : 0);
}
// c < p
static inline ulong faddc(ulong a, ulong c) {
    ulong s = a + c;
    return s + ((s < a) ? EPS : 0);
}
static inline ulong fcanon(ulong x) { return x >= P ? x - P : x; }
// a wide sum: lo + hi·2^64, hi ≤ 2^32 − 1
struct w2 { ulong l; uint h; };
static inline w2 wadd(w2 a, w2 b) { ulong l = a.l + b.l; return w2{l, a.h + b.h + (l < a.l ? 1u : 0u)}; }
static inline w2 wof(ulong x) { return w2{x, 0u}; }
static inline ulong wred(w2 a) { ulong h = a.h; return faddc(a.l, (h << 32) - h); }

static inline ulong fpow7(ulong x) {
    ulong x2 = fsqr(x);
    ulong x3 = fmul(x2, x);
    ulong x4 = fsqr(x2);
    return fmul(x3, x4);
}
static inline w2 wdbl(w2 a) { return wadd(a, a); }
// M_E with wide sums: a block output is at most 16 inputs, a lane of M_E at
// most 80 (< 2^7), so every sum fits w2 and is reduced once
static inline void fexternal(thread ulong* s) {
    w2 y[16];
    for (int c = 0; c < 4; c++) {
        thread ulong* x = s + 4 * c;
        w2 t0 = wadd(wof(x[0]), wof(x[1]));
        w2 t1 = wadd(wof(x[2]), wof(x[3]));
        w2 t2 = wadd(wdbl(wof(x[1])), t1);
        w2 t3 = wadd(wdbl(wof(x[3])), t0);
        w2 t4 = wadd(wdbl(wdbl(t1)), t3);
        w2 t5 = wadd(wdbl(wdbl(t0)), t2);
        y[4 * c] = wadd(t3, t5);
        y[4 * c + 1] = t5;
        y[4 * c + 2] = wadd(t2, t4);
        y[4 * c + 3] = t4;
    }
    for (int k = 0; k < 4; k++) {
        w2 sum = wadd(wadd(y[k], y[4 + k]), wadd(y[8 + k], y[12 + k]));
        for (int c = 0; c < 4; c++) s[4 * c + k] = wred(wadd(y[4 * c + k], sum));
    }
}
static inline void ffull(thread ulong* s, int r) {
    for (int i = 0; i < 16; i++) s[i] = fpow7(faddc(s[i], RC[r * 16 + i]));
    fexternal(s);
}
static inline ulong frest(thread const ulong* s) {
    w2 a = wof(s[1]);
    for (int i = 2; i < 16; i++) a = wadd(a, wof(s[i]));
    return wred(a);
}

template <int KK>
static inline void permute_k(thread ulong (*s)[16]) {
    for (int k = 0; k < KK; k++) {
        fexternal(s[k]);
        for (int r = 0; r < 6; r++) ffull(s[k], r);
    }
    // x: the S-box input of lane 0; rest: Σ_{i≥1} s_i
    ulong x[KK], rest[KK];
    for (int k = 0; k < KK; k++) {
        x[k] = faddc(s[k][0], RC[192]);
        rest[k] = frest(s[k]);
    }
    for (int r = 0; r < 48; r++) {
        for (int k = 0; k < KK; k++) {
            ulong y = fpow7(x[k]);
            ulong sum = fadd(y, rest[k]);
            for (int i = 1; i < 16; i++) s[k][i] = fmuladd(s[k][i], DIAG[i], sum);
            // s_0' = d_0·y + sum = (d_0 + 1)·y + rest
            if (r + 1 < 48) {
                x[k] = fmuladd(y, D0P1, faddc(rest[k], RC[192 + r + 1]));
                rest[k] = frest(s[k]);
            } else {
                s[k][0] = fmuladd(y, D0P1, rest[k]);
            }
        }
    }
    for (int k = 0; k < KK; k++) {
        for (int r = 6; r < 12; r++) ffull(s[k], r);
        for (int i = 0; i < 16; i++) s[k][i] = fcanon(s[k][i]);
    }
}
"#;
