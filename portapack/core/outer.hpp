// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

/* DVB-T outer decoding (EN 300 744 4.3.1, 4.3.2): decoded bits in, transport packets out.
 * Byte sync, convolutional de-interleaver, Reed-Solomon (204,188) and de-randomiser. */
#pragma once

#include <cstddef>
#include <cstdint>

namespace dvbt {

struct OuterStats {
    uint32_t packets;        // good packets delivered
    uint32_t bad_packets;    // beyond the Reed-Solomon code
    uint32_t fixed_bytes;    // corrected bytes in good packets
};

class Outer {
   public:
    /* 188 bytes, valid during the call. `bad`: uncorrectable, transport_error_indicator set. */
    using PacketFn = void (*)(void* ctx, const uint8_t* packet, bool bad);

    void init(PacketFn fn, void* ctx);
    void reset();
    void push32(uint32_t bits);  // first bit in bit 31
    bool synced() const { return synced_; }
    const OuterStats& stats() const { return stats_; }

   private:
    void push_byte(uint8_t b);
    void hunt(uint32_t bits);
    void codeword();
    int correct(uint8_t* cw, const uint8_t* rem);

    PacketFn fn_;
    void* ctx_;
    OuterStats stats_;

    bool synced_;
    uint8_t phase_;      // bits of the current word that belong to the previous byte
    uint8_t carry_;
    uint8_t misses_;
    uint8_t group_;      // packet of the group of eight, or 8 when unknown
    uint16_t fill_;      // byte of the 204
    uint16_t warmup_;    // packets until the de-interleaver has filled

    /* The de-interleaver's delay lines, 17 * (11 - j) bytes for branch j. */
    uint8_t line_[1122];
    uint8_t pos_[12];
    uint8_t cw_[204];

    /* While hunting the delay lines hold the last bits instead. */
    uint32_t hunt_bits_;

    uint32_t rs_[256][4];  // remainder table, 16 bytes a row
    uint8_t exp_[512];
    uint8_t log_[256];
};

}  // namespace dvbt
