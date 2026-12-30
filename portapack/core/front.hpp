// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

/* From the radio's 8-bit samples to the receiver's native rate: a quarter-rate shift down, since
 * the radio is tuned a quarter of its rate low, then one to three halvings. */
#pragma once

#include <cstddef>
#include <cstdint>
#include <cstring>

#include "dvbt_rx.hpp"

namespace dvbt {

/* Halves the rate. Flat to 0.208 of the input rate and 40 dB down from 0.292, which keeps the
 * outer carriers (0.416 of the output rate) clear of what folds over. A sample is one word, and
 * the even and the odd ones are kept apart: all taps but the middle one fall on even ones. */
class Halver {
   public:
    static constexpr size_t kTaps = 35;
    static constexpr size_t kMaxInput = 256;

    void reset() {
        std::memset(even_, 0, sizeof(even_));
        std::memset(odd_, 0, sizeof(odd_));
    }
    uint32_t* even() { return even_ + kEven; }
    uint32_t* odd() { return odd_ + kOdd; }

    /* n (even) samples have been written to even() and odd(). put(i, sample) gets the output. */
    template <typename Put>
    __attribute__((always_inline)) void run(size_t n, Put put) {
        const uint32_t *e = even_, *o = odd_;
        n /= 2;
        for (size_t i = 0; i < n; ++i, ++e) {
            const uint32_t mid = *o++;
            int32_t re = static_cast<int16_t>(mid) * 16384 + 16384, im = (static_cast<int32_t>(mid) >> 16) * 16384 + 16384;
            tap(re, im, e[8], e[9], 10349);
            tap(re, im, e[7], e[10], -3252);
            tap(re, im, e[6], e[11], 1730);
            tap(re, im, e[5], e[12], -1025);
            tap(re, im, e[4], e[13], 614);
            tap(re, im, e[3], e[14], -354);
            tap(re, im, e[2], e[15], 187);
            tap(re, im, e[1], e[16], -85);
            tap(re, im, e[0], e[17], 28);
            put(i, pack(re, im));
        }
        std::memmove(even_, even_ + n, kEven * 4);
        std::memmove(odd_, odd_ + n, kOdd * 4);
    }

   private:
    static constexpr size_t kEven = 17, kOdd = 9;

#if defined(__ARM_FEATURE_DSP)
    static __attribute__((always_inline)) void tap(int32_t& re, int32_t& im, uint32_t a, uint32_t b, int32_t c) {
        uint32_t s;
        __asm__("sadd16 %0, %1, %2" : "=r"(s) : "r"(a), "r"(b));
        __asm__("smlabb %0, %1, %2, %0" : "+r"(re) : "r"(s), "r"(c));
        __asm__("smlatb %0, %1, %2, %0" : "+r"(im) : "r"(s), "r"(c));
    }
    static __attribute__((always_inline)) uint32_t pack(int32_t re, int32_t im) {
        uint32_t v;
        __asm__("pkhtb %0, %1, %2, asr #16" : "=r"(v) : "r"(im * 2), "r"(re * 2));
        return v;
    }
#else
    static void tap(int32_t& re, int32_t& im, uint32_t a, uint32_t b, int32_t c) {
        re += (static_cast<int16_t>(a) + static_cast<int16_t>(b)) * c;
        im += ((static_cast<int32_t>(a) >> 16) + (static_cast<int32_t>(b) >> 16)) * c;
    }
    static uint32_t pack(int32_t re, int32_t im) {
        return (static_cast<uint32_t>(re >> 15) & 0xffff) | static_cast<uint32_t>(im >> 15) << 16;
    }
#endif

    uint32_t even_[kEven + kMaxInput / 2];
    uint32_t odd_[kOdd + kMaxInput / 2];
};

class Front {
   public:
    /* The radio runs at the native rate times 2^halvings, halvings 1 to 3. */
    void init(uint32_t halvings) {
        halvings_ = halvings;
        for (auto& h : stage_) h.reset();
    }

    /* n (a multiple of 8) samples, I then Q. False if the receiver had no room for them all. */
    bool run(const int8_t* iq, size_t n, Receiver& rx) {
        bool all = true;
        while (n) {
            size_t m = n < Halver::kMaxInput ? n : Halver::kMaxInput;
            /* times (-j)^n, and up to 14 bits */
            uint32_t *e = stage_[0].even(), *o = stage_[0].odd();
            for (size_t i = 0; i < m; i += 4, iq += 8) {
                *e++ = up(iq[0], iq[1]);
                *o++ = up(iq[3], -iq[2]);
                *e++ = up(-iq[4], -iq[5]);
                *o++ = up(-iq[7], iq[6]);
            }
            n -= m;
            uint32_t out[Halver::kMaxInput / 2];
            for (uint32_t s = 0; s < halvings_; ++s, m /= 2) {
                if (s + 1 < halvings_) {
                    uint32_t* const to[2] = {stage_[s + 1].even(), stage_[s + 1].odd()};
                    stage_[s].run(m, [&](size_t i, uint32_t v) { to[i & 1][i >> 1] = v; });
                } else {
                    stage_[s].run(m, [&](size_t i, uint32_t v) { out[i] = v; });
                }
            }
            all &= rx.push(reinterpret_cast<const Cplx*>(out), m) == m;
        }
        return all;
    }

   private:
    static constexpr uint32_t up(int re, int im) { return (static_cast<uint32_t>(re * 64) & 0xffff) | static_cast<uint32_t>(im * 64) << 16; }
    uint32_t halvings_;
    Halver stage_[3];
};

}  // namespace dvbt
