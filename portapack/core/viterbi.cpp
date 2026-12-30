// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto
// The byte-lane add-compare-select follows PortaPack Mayhem's DAB decoder
// (firmware/common/dab/dab_fec.cpp, Copyright (C) 2026 Mayhem firmware contributors,
// GPL-2.0-or-later); the two-step state layout and the decision format are new.

#include "viterbi.hpp"

#include <cstring>

namespace dvbt {
namespace {

/* Two soft values of -3..3 make a step's score -6..6; the offset keeps it positive. Over six
 * steps the states cannot drift further apart than 72, so eight steps fit under 255. */
constexpr int32_t kOffset = 6;
constexpr uint32_t kCeil = 252 - 8 * 2 * kOffset;
constexpr uint32_t kOnes = 0x01010101u;

inline uint32_t load32(const uint8_t* p) {
    uint32_t v;
    std::memcpy(&v, p, 4);
    return v;
}
inline void store32(uint8_t* p, uint32_t v) { std::memcpy(p, &v, 4); }

#if defined(__ARM_FEATURE_SIMD32)
#define OP2(name)                                              \
    inline uint32_t name(uint32_t a, uint32_t b) {             \
        uint32_t r;                                            \
        __asm(#name " %0, %1, %2" : "=r"(r) : "r"(a), "r"(b)); \
        return r;                                              \
    }
OP2(uqsub8)
#undef OP2
inline uint32_t umax8(uint32_t a, uint32_t b) {
    uint32_t r;
    __asm("usub8 %0, %1, %2\n\tsel %0, %1, %2" : "=&r"(r) : "r"(a), "r"(b) : "cc");
    return r;
}
#else
template <typename F>
inline uint32_t lanes(uint32_t a, uint32_t b, F f) {
    uint32_t r = 0;
    for (int k = 0; k < 32; k += 8)
        r |= (static_cast<uint32_t>(f(static_cast<int>((a >> k) & 255), static_cast<int>((b >> k) & 255))) & 255u) << k;
    return r;
}
inline uint32_t uqadd8(uint32_t a, uint32_t b) {
    return lanes(a, b, [](int x, int y) { return x + y > 255 ? 255 : x + y; });
}
inline uint32_t uqsub8(uint32_t a, uint32_t b) {
    return lanes(a, b, [](int x, int y) { return x > y ? x - y : 0; });
}
inline uint32_t umax8(uint32_t a, uint32_t b) {
    return lanes(a, b, [](int x, int y) { return x > y ? x : y; });
}
inline uint32_t acs(uint32_t a, uint32_t b, uint32_t& d) {
    d = (d << 1) | lanes(a, b, [](int x, int y) { return x < y ? 1 : 0; });
    return umax8(a, b);
}
inline uint32_t low_halves(uint32_t a, uint32_t b) { return (a & 0xFFFFu) | (b << 16); }
inline uint32_t high_halves(uint32_t a, uint32_t b) { return (a >> 16) | (b & 0xFFFF0000u); }
inline uint32_t even_lanes(uint32_t a, uint32_t b) { return (a & 0x00FF00FFu) | ((b & 0x00FF00FFu) << 8); }
inline uint32_t odd_lanes(uint32_t a, uint32_t b) { return ((a >> 8) & 0x00FF00FFu) | (b & 0xFF00FF00u); }
#endif

/* Two quads, which share their branch scores crosswise: eight predecessors in, eight next states
 * out. All of it is one block on the M4 because the compiler, given the single instructions,
 * hoists the loads and spills half of them. */
#if defined(__ARM_FEATURE_SIMD32)
#define ACS_BOTH                       \
    "ldr    %[e], [%[from]]\n\t"       \
    "ldr    %[o], [%[from], #32]\n\t"  \
    "uqadd8 %[e], %[e], %[p]\n\t"      \
    "uqadd8 %[o], %[o], %[n]\n\t"      \
    "usub8  %[a], %[e], %[o]\n\t"      \
    "sel    %[a], %[e], %[o]\n\t"      \
    "sel    %[e], %[z], %[k]\n\t"      \
    "orr    %[d], %[e], %[d], lsl #1\n\t" \
    "ldr    %[e], [%[from], #4]\n\t"   \
    "ldr    %[o], [%[from], #36]\n\t"  \
    "uqadd8 %[e], %[e], %[n]\n\t"      \
    "uqadd8 %[o], %[o], %[p]\n\t"      \
    "usub8  %[b], %[e], %[o]\n\t"      \
    "sel    %[b], %[e], %[o]\n\t"      \
    "sel    %[e], %[z], %[k]\n\t"      \
    "orr    %[d], %[e], %[d], lsl #1\n\t"
#define ACS_OPERANDS                                                                         \
    : [d] "+&r"(d), [e] "=&r"(e), [o] "=&r"(o), [a] "=&r"(a), [b] "=&r"(b)                   \
    : [from] "r"(from), [to] "r"(to), [p] "r"(p), [n] "r"(n), [z] "r"(0u), [k] "r"(kOnes) \
    : "cc", "memory"
template <bool kOdd>
inline __attribute__((always_inline)) void half(const uint8_t* from, uint8_t* to, uint32_t p, uint32_t n, uint32_t& d) {
    uint32_t e, o, a, b;
    if (kOdd)
        __asm(ACS_BOTH
              "pkhbt  %[e], %[a], %[b], lsl #16\n\t"
              "pkhtb  %[o], %[b], %[a], asr #16\n\t"
              "str    %[e], [%[to]]\n\t"
              "str    %[o], [%[to], #32]" ACS_OPERANDS);
    else
        __asm(ACS_BOTH
              "and    %[e], %[a], #0x00FF00FF\n\t"
              "and    %[o], %[b], #0x00FF00FF\n\t"
              "orr    %[e], %[e], %[o], lsl #8\n\t"
              "uxtb16 %[a], %[a], ror #8\n\t"
              "and    %[b], %[b], #0xFF00FF00\n\t"
              "orr    %[o], %[a], %[b]\n\t"
              "str    %[e], [%[to]]\n\t"
              "str    %[o], [%[to], #32]" ACS_OPERANDS);
}
#undef ACS_BOTH
#undef ACS_OPERANDS
#else
template <bool kOdd>
inline void half(const uint8_t* from, uint8_t* to, uint32_t p, uint32_t n, uint32_t& d) {
    const uint32_t a = acs(uqadd8(load32(from), p), uqadd8(load32(from + 32), n), d);
    const uint32_t b = acs(uqadd8(load32(from + 4), n), uqadd8(load32(from + 36), p), d);
    store32(to, kOdd ? low_halves(a, b) : even_lanes(a, b));
    store32(to + 32, kOdd ? high_halves(a, b) : odd_lanes(a, b));
}
#endif

/* Metrics: the 32 even states, then the 32 odd ones, so that one word of each half holds the two
 * predecessors of four butterflies. Word w of a half holds states 8w + 0 2 4 6 (+ 1) before an
 * even step and 8w + 0 4 2 6 (+ 1) before an odd one. Letting the order alternate saves half the
 * shuffling that restoring it every step would take.
 *
 * Decisions: quad q (next states 4q .. 4q + 3) is bit 7 - q of each byte, and the byte is the
 * lane, so the state's place depends on the step's parity too. */
template <bool kOdd>
inline __attribute__((always_inline)) void step(const uint8_t* from, uint8_t* to, uint32_t codes, uint32_t* decision) {
    const int32_t y = static_cast<int32_t>(codes << 28) >> 28;
    const int32_t x = static_cast<int32_t>(codes << 24) >> 28;
    const uint32_t pu = static_cast<uint32_t>(y) * (kOdd ? 0x0100FEFFu : 0x00FF00FFu);
    const uint32_t wp = static_cast<uint32_t>(kOffset - x) * kOnes;
    const uint32_t wm = static_cast<uint32_t>(kOffset + x) * kOnes;
    uint32_t lo = 0, hi = 0;
    {
        const uint32_t p = wp + pu, n = wm - pu;
        half<kOdd>(from, to, p, n, lo);
        half<kOdd>(from + 8, to + 4, n, p, lo);
        half<kOdd>(from, to + 16, n, p, hi);
        half<kOdd>(from + 8, to + 20, p, n, hi);
    }
    {
        const uint32_t p = wm + pu, n = wp - pu;
        half<kOdd>(from + 16, to + 8, p, n, lo);
        half<kOdd>(from + 24, to + 12, n, p, lo);
        half<kOdd>(from + 16, to + 24, n, p, hi);
        half<kOdd>(from + 24, to + 28, p, n, hi);
    }
    decision[0] = lo;
    decision[1] = hi;
}

struct Places {
    uint8_t at[2][32];
    constexpr Places() : at{} {
        for (uint32_t s = 0; s < 32; ++s) {
            const uint32_t k = s & 3, bit = 7 - (s >> 2);
            at[0][s] = static_cast<uint8_t>(8 * k + bit);
            at[1][s] = static_cast<uint8_t>(8 * (((k & 1) << 1) | (k >> 1)) + bit);
        }
    }
};
constexpr Places kPlaces;

}  // namespace

void Viterbi::reset() {
    std::memset(metric_, 100, sizeof(metric_));
    std::memset(decision_, 0, sizeof(decision_));
    t_ = 0;
}

bool Viterbi::step2(uint32_t first, uint32_t second) {
    uint32_t* const d = decision_[t_ & (kRing - 1)];
    step<false>(metric_[0], metric_[1], first, d);
    step<true>(metric_[1], metric_[0], second, d + 2);
    t_ += 2;
    if (t_ == 0) t_ = kRing;  // wrapped after hours: the same place in the ring, still warmed up
    if ((t_ & 7) != 0) return false;
    renormalise();
    if ((t_ & 63) != 0) return false;
    traceback();
    return t_ >= kRing;
}

void Viterbi::renormalise() {
    uint8_t* const m = metric_[0];
    uint32_t mx = load32(m);
    for (size_t k = 4; k < 64; k += 4) mx = umax8(mx, load32(m + k));
    mx = umax8(mx, mx >> 16);
    mx = umax8(mx, mx >> 8) & 255u;
    if (mx <= kCeil) return;
    const uint32_t sub = (mx - kCeil) * kOnes;
    for (size_t k = 0; k < 64; k += 4) store32(m + k, uqsub8(load32(m + k), sub));
}

void Viterbi::traceback() {
    const uint8_t* const m = metric_[0];
    size_t best = 0;
    for (size_t k = 1; k < 64; ++k)
        if (m[k] > m[best]) best = k;
    uint32_t state = best < 32 ? 2 * best : 2 * (best - 32) + 1;
    uint32_t t = t_ - 1;
    const auto back = [&]() __attribute__((always_inline)) {
        const uint32_t low = state & 31;
        state = (low << 1) | ((decision_[t & (kRing - 1)][state >> 5] >> kPlaces.at[t & 1][low]) & 1);
        --t;
    };
    for (int n = 0; n < 64; ++n) back();
    for (int w = 1; w >= 0; --w) {
        uint32_t v = 0;
        for (int n = 0; n < 32; ++n) {
            v = (v >> 1) | ((state >> 5) << 31);
            back();
        }
        out_[w] = v;
    }
}

}  // namespace dvbt
