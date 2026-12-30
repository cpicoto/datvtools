// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto
// Tables and the TPS and symbol interleaver generators follow crates/datv-dvbt, a port of OnAir:
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors.
// Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

#include "dvbt_rx.hpp"

#include <cstring>

#ifndef DVBT_LAP
#define DVBT_LAP(stage) \
    do {                \
    } while (0)
#endif

namespace dvbt {
namespace {

constexpr uint16_t kContinual[45] = {
    0, 48, 54, 87, 141, 156, 192, 201, 255, 279, 282, 333, 432, 450, 483, 525, 531, 618, 636, 714, 759, 765, 780, 804, 873, 888, 918, 939, 942, 969, 984, 1050, 1101, 1107, 1110, 1137, 1140, 1146, 1206, 1269, 1323, 1377, 1491, 1683, 1704};
constexpr uint16_t kTps[17] = {34, 50, 209, 346, 413, 569, 595, 688, 790, 901, 1073, 1219, 1262, 1286, 1469, 1594, 1687};
constexpr float kPi = 3.14159265f;
constexpr uint8_t kBranch[6] = {0, 63, 105, 42, 21, 84};  // bit interleaver offsets
constexpr int32_t kEarly = 16;    // samples the window starts inside the guard interval
constexpr int kMaxShift = 40;     // carriers of offset searched either way
constexpr uint32_t kTurnPerBin = 1u << 21;  // one carrier spacing, a sample

/* Puncturing, one entry per input bit: bit 0 X is sent, bit 1 Y is sent. */
constexpr uint8_t kPuncture[5][7] = {{3}, {3, 2}, {3, 2, 1}, {3, 2, 1, 2, 1}, {3, 2, 2, 2, 1, 2, 1}};
constexpr uint8_t kPeriod[5] = {1, 2, 3, 5, 7};

/* The library's versions of these would take 3 KB of a memory that is full. */
/* Angle of (x, y), to a hundred-thousandth of a radian. */
float arc(float y, float x) {
    const float a = x < 0 ? -x : x, b = y < 0 ? -y : y, most = a > b ? a : b;
    if (most == 0) return 0;
    const float t = (a > b ? b : a) / most, q = t * t;
    float r = t * (0.99997726f + q * (-0.3326235f + q * (0.1935435f + q * (-0.1164329f + q * (0.0526533f - q * 0.0118472f)))));
    if (b > a) r = kPi / 2 - r;
    if (x < 0) r = kPi - r;
    return y < 0 ? -r : r;
}
/* 100 times the logarithm of v, which is not 0. */
int32_t decibels10(uint32_t v) {
    const uint32_t top = 31 - static_cast<uint32_t>(__builtin_clz(v));
    float m = float(v) / float(1u << top), l = float(top);
    for (float bit = 0.5f; bit > 0.0005f; bit /= 2) {
        m *= m;
        if (m >= 2) {
            m /= 2;
            l += bit;
        }
    }
    return static_cast<int32_t>(30.103f * l + 0.5f);
}

inline float real(int64_t v) {
    return float(static_cast<int32_t>(v >> 32)) * 4294967296.0f + float(static_cast<uint32_t>(v));
}

struct Sum {
    int64_t re = 0, im = 0;
    /* a * conj(b) */
    void add(Cplx a, Cplx b) {
        re += int32_t(a.re) * b.re + int32_t(a.im) * b.im;
        im += int32_t(a.im) * b.re - int32_t(a.re) * b.im;
    }
    float abs() const { return __builtin_sqrtf(real(re) * real(re) + real(im) * real(im)); }
    float angle() const { return arc(real(im), real(re)); }
};

inline int16_t clamp16(int32_t v) { return static_cast<int16_t>(v > 32767 ? 32767 : (v < -32768 ? -32768 : v)); }
/* A sample as one word, real part low, and the products the M4 has for it. */
inline uint32_t packed(Cplx a) {
    uint32_t v;
    std::memcpy(&v, &a, 4);
    return v;
}
#if defined(__ARM_FEATURE_SIMD32)
#define DVBT_DUAL(name)                                        \
    inline int32_t name(uint32_t a, uint32_t b) {              \
        int32_t r;                                             \
        __asm(#name " %0, %1, %2" : "=r"(r) : "r"(a), "r"(b)); \
        return r;                                              \
    }
DVBT_DUAL(smuad)
DVBT_DUAL(smusd)
DVBT_DUAL(smuadx)
DVBT_DUAL(smusdx)
#undef DVBT_DUAL
inline int16_t sat16(int32_t v) {
    int32_t r;
    __asm("ssat %0, #16, %1" : "=r"(r) : "r"(v));
    return static_cast<int16_t>(r);
}
#else
inline int32_t lo(uint32_t v) { return static_cast<int16_t>(v & 0xFFFF); }
inline int32_t hi(uint32_t v) { return static_cast<int16_t>(v >> 16); }
inline int32_t smuad(uint32_t a, uint32_t b) { return lo(a) * lo(b) + hi(a) * hi(b); }
inline int32_t smusd(uint32_t a, uint32_t b) { return lo(a) * lo(b) - hi(a) * hi(b); }
inline int32_t smuadx(uint32_t a, uint32_t b) { return lo(a) * hi(b) + hi(a) * lo(b); }
inline int32_t smusdx(uint32_t a, uint32_t b) { return lo(a) * hi(b) - hi(a) * lo(b); }
inline int16_t sat16(int32_t v) { return clamp16(v); }
#endif
inline Cplx neg_if(Cplx a, bool n) { return n ? Cplx{int16_t(-a.re), int16_t(-a.im)} : a; }
constexpr float kTurnPerRadian = 4294967296.0f / (2 * kPi);

/* TPS block parity (BCH (67,53)); bit i of the block is b[i >> 3] bit 7 - (i & 7). */
bool tps_ok(const uint8_t* b) {
    const auto at = [b](int i) { return (b[i >> 3] >> (7 - (i & 7))) & 1u; };
    uint32_t reg = 0;
    for (int i = 1; i < 54; ++i) {
        const uint32_t fb = (at(i) ^ reg) & 1;
        reg >>= 1;
        if (fb) reg ^= (1u << 13) | (1u << 12) | (1u << 11) | (1u << 9) | (1u << 8) | (1u << 7) | (1u << 5) | (1u << 4);
    }
    for (int i = 0; i < 14; ++i)
        if (at(54 + i) != ((reg >> i) & 1)) return false;
    return true;
}

}  // namespace

void Receiver::init(Outer::PacketFn fn, void* ctx) {
    outer_.init(fn, ctx);
    /* a quarter turn from the series for sine and cosine, and the rest from that */
    for (int i = 0; i < 256; ++i) {
        const float a = 2 * kPi * float(i) / 1024.0f, q = a * a;
        const float c = 1 - q / 2 * (1 - q / 12 * (1 - q / 30 * (1 - q / 56 * (1 - q / 90))));
        const float d = a * (1 - q / 6 * (1 - q / 20 * (1 - q / 42 * (1 - q / 72 * (1 - q / 110)))));
        const auto x = static_cast<int16_t>(16384.0f * c + 0.5f), y = static_cast<int16_t>(16384.0f * d + 0.5f);
        const auto m = [](int16_t v) { return static_cast<int16_t>(-v); };
        turn_[i] = {x, y};
        turn_[i + 256] = {m(y), x};
        turn_[i + 512] = {m(x), m(y)};
        turn_[i + 768] = {y, m(x)};
    }
    std::memset(w_, 0, sizeof(w_));
    std::memset(role_, 0, sizeof(role_));
    uint32_t reg = 0x7FF;
    for (uint32_t k = 0; k < kCarriers; ++k) {
        w_[k >> 3] |= static_cast<uint8_t>((reg & 1) << (k & 7));
        reg = (reg >> 1) | ((((reg >> 2) ^ reg) & 1) << 10);
    }
    for (uint16_t k : kContinual) role_[k >> 3] |= static_cast<uint8_t>(1u << (k & 7));
    for (uint16_t k : kTps) role_[k >> 3] |= static_cast<uint8_t>(1u << (k & 7));
    /* Symbol interleaver (4.3.4.2). */
    constexpr uint8_t wires[10] = {4, 3, 9, 6, 2, 8, 1, 5, 7, 0};
    reg = 1;
    uint32_t q = 0;
    for (uint32_t i = 0; i < kN; ++i) {
        uint32_t r = 0;
        if (i >= 2) {
            if (i > 2) reg = (reg >> 1) | (((reg ^ (reg >> 3)) & 1) << 9);
            r = reg;
        }
        uint32_t v = (i & 1) << 10;
        for (int k = 0; k < 10; ++k) v |= ((r >> k) & 1) << wires[k];
        if (v < kData) {
            perm_[q] = static_cast<uint16_t>(v);
            inverse_[v] = static_cast<uint16_t>(q++);
        }
    }
    wr_ = 0;
    rd_ = 0;
    lost_ = false;
    st_ = {};
    restart();
}

void Receiver::restart() {
    st_.state = RxStatus::kSearch;
    st_.mer_db10 = 0;
    stage_ = 0;
    seen_ = 0;
    bad_ = 0;
    phase_ = 0;
    step_ = 0;
    slip_ = 0;
    drift_ = 0;
    tps_count_ = 0;
    std::memset(tps_bits_, 0, sizeof(tps_bits_));
    viterbi_.reset();
    outer_.reset();
}

size_t Receiver::push(const Cplx* x, size_t n) {
    /* One place stays free: slip() may take the reader back by a sample it has given up. */
    const uint32_t used = wr_ - rd_;
    const size_t room = used < kRing - 1 ? kRing - 1 - used : 0;
    if (n > room) n = room;
    const uint32_t at = wr_;
    for (size_t i = 0; i < n; ++i) ring_[(at + i) & (kRing - 1)] = x[i];
    __asm volatile("" ::: "memory");  // the samples before the count that announces them
    wr_ = wr_ + static_cast<uint32_t>(n);
    return n;
}

/* Guard interval, symbol start and the fraction of a carrier of offset, from the copy each
 * symbol carries of its own end. Two symbols are folded, which is what tells the guard
 * intervals apart. */
bool Receiver::acquire() {
    constexpr uint32_t need = 2 * (2048 + 512) + 512 + 2048;  // under kRing
    if (wr_ - rd_ < need) return false;
    const uint32_t from = rd_;
    const auto x = [this, from](uint32_t i) { return ring_[(from + i) & (kRing - 1)]; };
    float best = 0;
    uint32_t best_n = 0, best_g = 0;
    float best_angle = 0;
    /* Longest first: a short window fits in both copies of a long guard interval as well, so a
     * shorter one has to be clearly better. */
    for (int gi = 3; gi >= 0; --gi) {
        const uint32_t g = 64u << gi, len = kN + g;
        const float to_beat = best * 1.15f;
        Sum c;
        int64_t e = 0;
        const auto term = [&](uint32_t n, int s) {
            const Cplx a = x(n), b = x(n + kN);
            c.re += s * (int32_t(a.re) * b.re + int32_t(a.im) * b.im);
            c.im += s * (int32_t(a.im) * b.re - int32_t(a.re) * b.im);
            e += s * (int32_t(a.re) * a.re + int32_t(a.im) * a.im + int32_t(b.re) * b.re + int32_t(b.im) * b.im);
        };
        for (uint32_t n = 0; n < g; ++n) {
            term(n, 1);
            term(n + len, 1);
        }
        for (uint32_t n = 0; n < len; ++n) {
            if (e > 0) {
                const float r = 2 * c.abs() / real(e);
                if (r > best && r > to_beat) {
                    best = r;
                    best_n = n;
                    best_g = static_cast<uint32_t>(gi);
                    best_angle = c.angle();
                }
            }
            term(n, -1);
            term(n + len, -1);
            term(n + g, 1);
            term(n + len + g, 1);
        }
    }
    if (best < 0.45f) {
        rd_ = rd_ + 2048;
        return true;
    }
    guard_ = 64u << best_g;
    st_.guard = static_cast<uint8_t>(best_g);
    step_ = static_cast<int32_t>(best_angle * kTurnPerRadian / float(kN));
    rd_ = rd_ + best_n + guard_ - kEarly;
    stage_ = 0;
    st_.state = RxStatus::kCarrier;
    return true;
}

/* The next symbol, offset removed, scaled to use the transform's range, and transformed. */
void Receiver::transform() {
    const uint32_t from = rd_;
    uint32_t sum = 0;
    for (uint32_t i = 0; i < kN; i += 8) {
        const Cplx a = ring_[(from + i) & (kRing - 1)];
        sum += static_cast<uint32_t>(int32_t(a.re) * a.re + int32_t(a.im) * a.im) >> 8;
    }
    /* An rms of 450 to 900 going in: the transform scales by 1/16 and OFDM peaks need 12 dB.
     * Once settled the scale moves only when it must, and the channel estimate with it. */
    if (stage_ == 0) {
        shift_ = 0;
        while (shift_ < 7 && (sum << (2 * shift_ + 2)) < 810000u) ++shift_;
        while (shift_ <= 0 && shift_ > -6 && (sum >> (-2 * shift_)) > 810000u) --shift_;
    } else {
        const uint32_t level = shift_ >= 0 ? sum << (2 * shift_) : sum >> (-2 * shift_);
        if (level < 60000u && shift_ < 7) {
            ++shift_;
            for (auto& h : h_) h = {clamp16(h.re * 2), clamp16(h.im * 2)};
            power_ *= 4;
            noise_ *= 4;
        } else if (level > 2400000u && shift_ > -6) {
            --shift_;
            for (auto& h : h_) h = {int16_t(h.re / 2), int16_t(h.im / 2)};
            power_ /= 4;
            noise_ /= 4;
        }
    }
    uint32_t ph = phase_;
    const uint32_t st = static_cast<uint32_t>(step_);
    const int down = 14 - shift_;
    for (uint32_t i = 0; i < kN;) {
        const uint32_t at = (from + i) & (kRing - 1);
        const uint32_t run = kRing - at < kN - i ? kRing - at : kN - i;
        const Cplx* in = ring_ + at;
        Cplx* out = fft_ + i;
        for (Cplx* const end = out + run; out != end; ++in, ++out, ph += st) {
            const uint32_t a = packed(*in), w = packed(turn_[ph >> 22]);
            *out = {sat16(smusd(a, w) >> down), sat16(smuadx(a, w) >> down)};
        }
        i += run;
    }
    phase_ += st * (kN + guard_);
    rd_ = rd_ + kN + guard_;
    DVBT_LAP(0);
    dab::fft2048(fft_);
    DVBT_LAP(1);
    ++st_.symbols;
}

/* Whole carriers of offset: the continual pilots repeat from symbol to symbol. */
void Receiver::find_carrier() {
    /* The first symbol waits in soft_, which nothing uses yet. */
    static_assert(sizeof(soft_) >= sizeof(fft_), "soft_ holds a spectrum");
    if (stage_ == 0) {
        std::memcpy(soft_, fft_, sizeof(fft_));
        stage_ = 1;
        return;
    }
    const auto prev = [this](int k) {
        Cplx v;
        std::memcpy(&v, soft_ + 4 * (static_cast<uint32_t>(k - 852) & (kN - 1)), 4);
        return v;
    };
    float best = 0, total = 0;
    int at = 0;
    for (int s = -kMaxShift; s <= kMaxShift; ++s) {
        Sum c;
        for (uint16_t k : kContinual) c.add(bin(k + s), prev(k + s));
        const float a = c.abs();
        total += a;
        if (a > best) {
            best = a;
            at = s;
        }
    }
    if (best * (2 * kMaxShift + 1) < 2.5f * total) {
        restart();
        return;
    }
    step_ -= at * static_cast<int32_t>(kTurnPerBin);
    stage_ = 2;
}

/* Channel at every third carrier, from the scattered and continual pilots, and the loops. */
void Receiver::channel(uint32_t pattern) {
    /* What turned since the last symbol. */
    if (stage_ > 3) {
        /* The common angle, and how it grows over the band: a radio whose clock is off drifts
         * a little every symbol, and the oldest pilots in the estimate are four symbols old. */
        Sum low, high;
        for (int i = 0; i < 45; ++i) {
            const uint32_t k = kContinual[i];
            (i < 22 ? low : high).add(neg_if(bin(static_cast<int>(k)), sign(k)), h_[k / 3]);
        }
        const float re = real(high.re) * real(low.re) + real(high.im) * real(low.im);
        const float im = real(high.im) * real(low.re) - real(high.re) * real(low.im);
        constexpr float kHalves = 730.0f;  // carriers between the middles of the two halves
        const float slope = arc(im, re) / kHalves * kTurnPerRadian;  // a carrier
        drift_ += static_cast<int32_t>(slope * 0.0625f);
        low.re += high.re;
        low.im += high.im;
        const float a = low.angle();
        turn_estimate(static_cast<uint32_t>(static_cast<int32_t>(a * kTurnPerRadian * 0.999f)), drift_);
        step_ -= static_cast<int32_t>(0.25f * a * kTurnPerRadian / float(kN + guard_));
        /* Pilot error against the average is the noise figure. */
        int64_t err = 0, sig = 0;
        for (uint16_t k : kContinual) {
            const Cplx y = neg_if(bin(k), sign(k)), h = h_[k / 3];
            const int32_t dr = y.re - h.re, di = y.im - h.im;
            err += dr * dr + di * di;
            sig += int32_t(h.re) * h.re + int32_t(h.im) * h.im;
        }
        noise_ += (static_cast<uint32_t>(err >> 6) / 45 << 2) - (noise_ >> 4);
        power_ += (static_cast<uint32_t>(sig >> 6) / 45 << 2) - (power_ >> 4);
    }
    /* The first four symbols fill the estimate, later ones average into it. */
    const bool fresh = stage_ < 7;
    for (uint32_t k = 3 * pattern; k < kCarriers; k += 12) {
        const Cplx y = neg_if(bin(static_cast<int>(k)), sign(k));
        Cplx& h = h_[k / 3];
        h = fresh ? y : Cplx{int16_t((h.re * 3 + y.re * 5) >> 3), int16_t((h.im * 3 + y.im * 5) >> 3)};
    }
    if (stage_ < 7) {
        ++stage_;
        if (stage_ == 7) {
            uint64_t sig = 0;
            for (uint32_t i = 0; i < kPilots; ++i) sig += static_cast<uint32_t>(int32_t(h_[i].re) * h_[i].re + int32_t(h_[i].im) * h_[i].im);
            power_ = (static_cast<uint32_t>(sig >> 9) / kPilots) << 9;
            noise_ = power_ / 16;
        }
        return;
    }
    h_[kPilots] = h_[kPilots - 1];

    /* Where the window sits, from the slope of the phase over frequency. */
    Sum slope;
    for (uint32_t i = 0; i + 1 < kPilots; ++i) slope.add(h_[i + 1], h_[i]);
    const float late = -slope.angle() * float(kN) / (2 * kPi * 3) - float(kEarly);
    slip_ = late > 1.0f ? 1 : (late < -1.0f ? -1 : 0);
}

/* Moves the window by the sample channel() asked for. After the demapper: the estimate turns
 * with the next window, not with the symbol in hand. */
void Receiver::slip() {
    if (slip_ != 0) {
        const int32_t d = slip_;
        slip_ = 0;
        rd_ = rd_ + static_cast<uint32_t>(d);
        phase_ += static_cast<uint32_t>(step_ * d);
        turn_estimate(0, d * static_cast<int32_t>(kTurnPerBin));
    }
}

/* Turns the channel estimate by `common`, and `a_carrier` more for each carrier above the
 * middle one. 2^32 to a turn. */
void Receiver::turn_estimate(uint32_t common, int32_t a_carrier) {
    const uint32_t per = static_cast<uint32_t>(a_carrier) * 3;
    uint32_t ph = common - static_cast<uint32_t>(a_carrier) * 852 + (1u << 21);
    for (uint32_t i = 0; i < kPilots; ++i) {
        const uint32_t a = packed(h_[i]), w = packed(turn_[ph >> 22]);
        h_[i] = {sat16((smusd(a, w) + 8192) >> 14), sat16((smuadx(a, w) + 8192) >> 14)};
        ph += per;
    }
    h_[kPilots] = h_[kPilots - 1];
}

/* One TPS bit a symbol, differential, the same on all 17 carriers. */
void Receiver::tps() {
    int64_t v = 0;
    for (int i = 0; i < 17; ++i) {
        const Cplx y = bin(kTps[i]);
        v += int32_t(y.re) * tps_prev_[i].re + int32_t(y.im) * tps_prev_[i].im;
        tps_prev_[i] = y;
    }
    decode_tps(v < 0);
}

void Receiver::decode_tps(int bit) {
    /* The last 68 bits, oldest first from bit 7 of byte 0; the last four bits are padding. */
    for (int i = 0; i < 8; ++i) tps_bits_[i] = static_cast<uint8_t>((tps_bits_[i] << 1) | (tps_bits_[i + 1] >> 7));
    tps_bits_[8] = static_cast<uint8_t>(((tps_bits_[8] << 1) & 0xE0) | (bit << 4));
    if (tps_count_ < 67) ++tps_count_;
    if (frame_symbol_ < 67) ++frame_symbol_; else frame_symbol_ = 0;
    const auto field = [this](int a, int n) {
        uint32_t v = 0;
        for (int i = a; i < a + n; ++i) v = (v << 1) | ((tps_bits_[i >> 3] >> (7 - (i & 7))) & 1);
        return v;
    };
    const uint32_t sync = field(1, 16);
    const bool found = tps_count_ >= 67 && (sync == 0x35EE || sync == 0xCA11) && tps_ok(tps_bits_);
    if (!found) {
        if (st_.state == RxStatus::kLocked && frame_symbol_ == 67 && ++bad_ > 8) restart();
        if (st_.state == RxStatus::kTps && ++seen_ > 68 * 6) restart();
        return;
    }
    const uint32_t mod = field(25, 2), hier = field(28, 2), rate = field(30, 3), mode = field(38, 2);
    if (mod > 2 || hier != 0 || rate > 4 || mode != 0) return;
    bad_ = 0;
    if (st_.state != RxStatus::kLocked || frame_symbol_ != 67 || st_.modulation != mod || st_.rate != rate) {
        st_.modulation = static_cast<uint8_t>(mod);
        st_.rate = static_cast<uint8_t>(rate);
        st_.state = RxStatus::kLocked;
        frame_symbol_ = 67;
        viterbi_.reset();
        outer_.reset();
    }
}

/* Soft bits of a symbol, de-interleaved: soft_[] is the punctured code stream. */
void Receiver::demap(uint32_t pattern, bool odd) {
    if (st_.modulation == 0)
        demap_as<2>(pattern, odd);
    else if (st_.modulation == 1)
        demap_as<4>(pattern, odd);
    else
        demap_as<6>(pattern, odd);
}

/* kV bits a cell. */
template <uint32_t kV>
void Receiver::demap_as(uint32_t pattern, bool odd) {
    /* Half the distance between points, times the pilots' 3/4, Q15. */
    constexpr int32_t d = kV == 2 ? 17378 : (kV == 4 ? 7772 : 3792);
    /* 3.2 levels at half a distance on an average carrier; the high word of a product. */
    const float mean = float(power_) / 64.0f + 1.0f;
    const int32_t gain = static_cast<int32_t>(3.2f * 4294967296.0f * 32768.0f / (float(d) * mean));
    const uint16_t* map = odd ? perm_ : inverse_;
    uint32_t next_pilot = 3 * pattern;
    /* Demapper bit e of cell w, 4.3.4.1 undone. */
    const auto put = [gain](int8_t* block, uint32_t in, uint32_t e, int32_t metric) __attribute__((always_inline)) {
        int32_t q = static_cast<int32_t>((int64_t(metric) * gain + (1LL << 31)) >> 32);
        q = q > 3 ? 3 : (q < -3 ? -3 : q);
        uint32_t at = in + kBranch[e];
        if (at >= 126) at -= 126;
        block[at * kV + (e >> 1) + (e & 1) * (kV / 2)] = static_cast<int8_t>(q);
    };
    for (uint32_t i = 0; i < kPilots; ++i) {
        const Cplx h0 = h_[i], h1 = h_[i + 1];
        Cplx h = h0;
        const Cplx slope = {int16_t(((h1.re - h0.re) * 21845) >> 16), int16_t(((h1.im - h0.im) * 21845) >> 16)};
        const uint32_t end = 3 * i + 3 < kCarriers ? 3 * i + 3 : kCarriers;
        for (uint32_t k = 3 * i; k < end; ++k, h.re = int16_t(h.re + slope.re), h.im = int16_t(h.im + slope.im)) {
            if (k == next_pilot) {
                next_pilot += 12;
                continue;
            }
            if ((role_[k >> 3] >> (k & 7)) & 1) continue;
            const uint32_t y = packed(fft_[(k - 852) & (kN - 1)]), hh = packed(h);
            const int32_t re = smuad(y, hh) >> 6;   // y * conj(h)
            const int32_t im = smusdx(hh, y) >> 6;
            const uint32_t w = *map++;
            const uint32_t block = w / 126, in = w - block * 126;
            int8_t* const out = soft_ + block * 126 * kV;
            put(out, in, 0, -re);
            put(out, in, 1, -im);
            if constexpr (kV > 2) {
                const int32_t ar = re < 0 ? -re : re, ai = im < 0 ? -im : im;
                const int32_t u = static_cast<int32_t>((int64_t(smuad(hh, hh) >> 6) * d) >> 15);
                if constexpr (kV == 4) {
                    put(out, in, 2, 2 * u - ar);
                    put(out, in, 3, 2 * u - ai);
                } else {
                    const int32_t br = 4 * u - ar, bi = 4 * u - ai;
                    put(out, in, 2, br);
                    put(out, in, 3, bi);
                    put(out, in, 4, 2 * u - (br < 0 ? -br : br));
                    put(out, in, 5, 2 * u - (bi < 0 ? -bi : bi));
                }
            }
        }
    }
}

void Receiver::inner_decode() {
    const uint32_t n = kData * (2u * st_.modulation + 2);
    const uint8_t* pat = kPuncture[st_.rate];
    const uint32_t period = kPeriod[st_.rate];
    const int8_t* s = soft_;
    const int8_t* const end = s + n;
    uint32_t i = 0;
    const auto next = [&]() __attribute__((always_inline)) {
        const uint32_t p = pat[i];
        if (++i == period) i = 0;
        const int x = (p & 1) ? *s++ : 0;
        const int y = (p & 2) ? *s++ : 0;
        return Viterbi::step_word(x, y);
    };
    /* A symbol is an even number of input bits at every rate. */
    while (s < end) {
        const uint32_t a = next();
        if (viterbi_.step2(a, next())) {
            outer_.push32(viterbi_.out(0));
            outer_.push32(viterbi_.out(1));
        }
    }
}

bool Receiver::process() {
    if (lost_) {
        lost_ = false;
        rd_ = wr_;
        restart();
    }
    if (st_.state == RxStatus::kSearch) return acquire();
    if (wr_ - rd_ < kN + guard_ + 4) return false;
    transform();
    if (st_.state == RxStatus::kCarrier) {
        if (stage_ < 2) {
            find_carrier();
            return true;
        }
        /* Which quarter of the scattered pilots this symbol carries. */
        float best = 0;
        for (uint32_t p = 0; p < 4; ++p) {
            Sum c;
            for (uint32_t k = 3 * p; k + 12 < kCarriers; k += 12)
                c.add(neg_if(bin(static_cast<int>(k + 12)), sign(k + 12)), neg_if(bin(static_cast<int>(k)), sign(k)));
            if (c.abs() > best) {
                best = c.abs();
                pattern_ = p;
            }
        }
        std::memset(h_, 0, sizeof(h_));
        for (int i = 0; i < 17; ++i) tps_prev_[i] = bin(kTps[i]);
        for (uint16_t k : kContinual) h_[k / 3] = neg_if(bin(k), sign(k));
        st_.state = RxStatus::kTps;
        frame_symbol_ = 0;
        stage_ = 3;
        channel(pattern_);
        return true;
    }
    pattern_ = (pattern_ + 1) & 3;
    channel(pattern_);
    tps();
    DVBT_LAP(2);
    if (st_.state == RxStatus::kLocked) {
        if (frame_symbol_ % 4 != pattern_) {
            restart();
            return true;
        }
        demap(pattern_, frame_symbol_ & 1);
        DVBT_LAP(3);
        inner_decode();
        DVBT_LAP(4);
    }
    slip();
    if ((st_.symbols & 15) == 0) {
        st_.offset_mhz = static_cast<int32_t>(-float(step_) / float(kTurnPerBin) * 1000.0f);
        st_.mer_db10 = static_cast<int16_t>(decibels10(power_ + 1) - decibels10(noise_ + 1));
    }
    return true;
}

}  // namespace dvbt
