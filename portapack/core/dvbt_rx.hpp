// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

/* DVB-T (EN 300 744) receiver for a Cortex-M4 without a PC behind it: 2K, non-hierarchical,
 * every guard interval, constellation and code rate. Integer samples at the native rate
 * (channel width * 8/7) in, transport packets out. No heap and no hardware access, so the same
 * code runs in a host test and in a PortaPack Mayhem baseband image. */
#pragma once

#include <cstddef>
#include <cstdint>

#include "dab/dab_ofdm.hpp"  // Mayhem's 2048-point transform
#include "outer.hpp"
#include "viterbi.hpp"

namespace dvbt {

using Cplx = dab::FftComplex;

struct RxStatus {
    enum State : uint8_t { kSearch, kCarrier, kTps, kLocked };
    State state;
    uint8_t guard;       // 0 1/32, 1 1/16, 2 1/8, 3 1/4
    uint8_t modulation;  // 0 QPSK, 1 16-QAM, 2 64-QAM
    uint8_t rate;        // 0 1/2, 1 2/3, 2 3/4, 3 5/6, 4 7/8
    int32_t offset_mhz;  // carrier offset in thousandths of a carrier spacing
    int16_t mer_db10;    // of the continual pilots, tenths of a dB
    uint32_t symbols;
};

class Receiver {
   public:
    void init(Outer::PacketFn fn, void* ctx);

    /* Copies samples in. Returns how many fitted; run process() to make room. */
    size_t push(const Cplx* x, size_t n);
    /* Samples were lost: start over. Safe from the thread that calls push(). */
    void lost_samples() { lost_ = true; }
    /* At most one symbol of work. False when it needs more samples. May run in a thread that
     * push() interrupts. */
    bool process();

    const RxStatus& status() const { return st_; }
    const OuterStats& outer_stats() const { return outer_.stats(); }
    bool packets_synced() const { return outer_.synced(); }

    static constexpr size_t kN = 2048;
    static constexpr size_t kCarriers = 1705;
    static constexpr size_t kData = 1512;
    static constexpr size_t kPilots = 569;  // carriers that are ever scattered pilots: k % 3 == 0

   private:
    void restart();
    bool acquire();
    void transform();
    void find_carrier();
    void channel(uint32_t pattern);
    void slip();
    void turn_estimate(uint32_t common, int32_t a_carrier);
    void tps();
    void decode_tps(int bit);
    void demap(uint32_t pattern, bool odd);
    template <uint32_t kV>
    void demap_as(uint32_t pattern, bool odd);
    void inner_decode();
    Cplx bin(int carrier) const { return fft_[static_cast<uint32_t>(carrier - 852) & (kN - 1)]; }
    bool sign(uint32_t k) const { return (w_[k >> 3] >> (k & 7)) & 1; }

    static constexpr uint32_t kRing = 8192;
    Cplx ring_[kRing];
    alignas(4) Cplx fft_[kN];
    Cplx h_[kPilots + 1];
    int8_t soft_[kData * 6];
    uint16_t perm_[kData];
    uint16_t inverse_[kData];
    Cplx turn_[1024];  // unit circle, Q14
    uint8_t w_[(kCarriers + 7) / 8];
    uint8_t role_[(kCarriers + 7) / 8];  // continual pilot or TPS: never data
    Cplx tps_prev_[17];
    Cplx cp_prev_[45];

    volatile uint32_t wr_, rd_;  // running sample counts: push() moves one, process() the other
    volatile bool lost_;
    uint32_t guard_;
    uint32_t phase_;
    int shift_;          // bits the samples are scaled up by
    int32_t slip_;       // samples to move the window by before the next symbol
    int32_t drift_;      // turn a carrier a symbol, from the radio's clock error
    int32_t step_;       // carrier correction, 2^32 to a turn, a sample
    uint32_t pattern_;   // scattered pilot pattern, symbol number modulo 4
    uint32_t stage_;
    uint32_t seen_;
    uint32_t bad_;
    uint8_t tps_bits_[9];
    uint8_t tps_count_;
    uint8_t frame_symbol_;
    uint8_t pending_mod_, pending_rate_;
    uint32_t power_;     // mean |h|^2
    uint32_t noise_;
    RxStatus st_;
    Viterbi viterbi_;
    Outer outer_;
};

}  // namespace dvbt
