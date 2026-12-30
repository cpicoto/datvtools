// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

/* Continuous K = 7 (171, 133) Viterbi decoder for DVB-T, byte metrics, four states to a
 * Cortex-M4 SIMD word. Unlike the DAB one it never ends: DVB-T's inner code has no tail. */
#pragma once

#include <cstddef>
#include <cstdint>

namespace dvbt {

class Viterbi {
   public:
    /* Soft levels -3..3, positive for a 1, 0 for a punctured bit. */
    static constexpr uint32_t step_word(int x, int y) {
        return (static_cast<uint32_t>(y) & 15u) | ((static_cast<uint32_t>(x) & 15u) << 4);
    }

    Viterbi() { reset(); }
    void reset();

    /* Two trellis steps. True when out() holds 64 newly decoded bits. */
    bool step2(uint32_t first, uint32_t second);
    /* The first decoded bit is bit 31 of out(0). */
    uint32_t out(size_t half) const { return out_[half]; }

   private:
    void renormalise();
    void traceback();

    static constexpr size_t kRing = 128;  // 64 steps of depth and the 64 read out
    alignas(4) uint8_t metric_[2][64];
    uint32_t decision_[kRing][2];
    uint32_t out_[2];
    uint32_t t_;
};

}  // namespace dvbt
