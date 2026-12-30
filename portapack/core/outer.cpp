// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto
// Tables and the TPS and symbol interleaver generators follow crates/datv-dvbt, a port of OnAir:
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors.
// Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

#include "outer.hpp"

#include <cstring>

namespace dvbt {
namespace {
constexpr uint32_t kHuntWords = 256;  // 8192 bits: five packets and a bit (1024 of the 1122 bytes)
constexpr uint32_t kPacketBits = 204 * 8;
constexpr uint8_t kMaxMisses = 12;
constexpr uint16_t line_start(int j) {  // sum of 17 * (11 - i) for i < j
    return static_cast<uint16_t>(17 * (j * 11 - j * (j - 1) / 2));
}
}  // namespace

void Outer::init(PacketFn fn, void* ctx) {
    fn_ = fn;
    ctx_ = ctx;
    stats_ = {};
    uint32_t x = 1;
    for (int i = 0; i < 255; ++i) {
        exp_[i] = exp_[i + 255] = static_cast<uint8_t>(x);
        log_[x] = static_cast<uint8_t>(i);
        x <<= 1;
        if (x & 0x100) x ^= 0x11D;
    }
    exp_[510] = exp_[0];
    exp_[511] = exp_[1];
    log_[0] = 0;
    /* Generator: the product of (x + a^i), i = 0..15; g[0] is the x^15 coefficient. */
    uint8_t g[17] = {1};
    for (int i = 0; i < 16; ++i)
        for (int k = i + 1; k > 0; --k)
            if (g[k - 1]) g[k] ^= exp_[log_[g[k - 1]] + i];
    for (int v = 0; v < 256; ++v) {
        uint8_t row[16];
        for (int k = 0; k < 16; ++k) row[k] = (v && g[k + 1]) ? exp_[log_[v] + log_[g[k + 1]]] : 0;
        std::memcpy(rs_[v], row, 16);
    }
    reset();
}

void Outer::reset() {
    synced_ = false;
    hunt_bits_ = 0;
    fill_ = 0;
    misses_ = 0;
    carry_ = 0;
    phase_ = 0;
    group_ = 8;
    warmup_ = 0;
    std::memset(line_, 0, sizeof(line_));
    std::memset(pos_, 0, sizeof(pos_));
}

void Outer::push32(uint32_t bits) {
    if (!synced_) {
        hunt(bits);
        return;
    }
    const uint64_t w = (static_cast<uint64_t>(carry_) << 32) | bits;
    for (int s = 24; s >= 0; s -= 8) push_byte(static_cast<uint8_t>(w >> (s + phase_)));
    carry_ = static_cast<uint8_t>(bits & ((1u << phase_) - 1));
}

/* Fills the line buffer with bits, then looks for sync bytes 204 apart, five in a row of which
 * at most one is inverted. */
void Outer::hunt(uint32_t bits) {
    uint8_t* h = line_;
    const uint32_t i = hunt_bits_ / 8;
    h[i] = static_cast<uint8_t>(bits >> 24);
    h[i + 1] = static_cast<uint8_t>(bits >> 16);
    h[i + 2] = static_cast<uint8_t>(bits >> 8);
    h[i + 3] = static_cast<uint8_t>(bits);
    hunt_bits_ += 32;
    if (hunt_bits_ < kHuntWords * 32) return;
    const auto at = [h](uint32_t b) {
        const uint32_t v = (static_cast<uint32_t>(h[b >> 3]) << 8) | h[(b >> 3) + 1];
        return static_cast<uint8_t>(v >> (8 - (b & 7)));
    };
    for (uint32_t b = 0; b < kPacketBits && b + 4 * kPacketBits + 8 < kHuntWords * 32; ++b) {
        int inverted = 0, k = 0;
        for (; k < 5; ++k) {
            const uint8_t v = at(b + static_cast<uint32_t>(k) * kPacketBits);
            if (v == 0xB8)
                ++inverted;
            else if (v != 0x47)
                break;
        }
        if (k < 5 || inverted > 1) continue;
        /* The next packet starts at the first sync past the buffer. */
        uint32_t next = b;
        while (next < kHuntWords * 32) next += kPacketBits;
        const uint32_t before = next - kHuntWords * 32;  // bits still to come of this packet
        const uint8_t phase = static_cast<uint8_t>((8 - before % 8) % 8);
        const uint8_t last = h[kHuntWords * 4 - 1];
        reset();
        synced_ = true;
        phase_ = phase;
        carry_ = static_cast<uint8_t>(last & ((1u << phase) - 1));
        fill_ = static_cast<uint16_t>((204 - (before + 7) / 8) % 204);
        warmup_ = 12;
        return;
    }
    hunt_bits_ = 0;
}

void Outer::push_byte(uint8_t b) {
    const uint32_t i = fill_;
    if (i == 0) {
        if (b == 0x47 || b == 0xB8)
            misses_ = 0;
        else if (++misses_ > kMaxMisses) {
            reset();
            return;
        }
    }
    const uint32_t j = i % 12;
    if (j == 11) {
        cw_[i] = b;
    } else {
        uint8_t* p = line_ + line_start(static_cast<int>(j)) + pos_[j];
        cw_[i] = *p;
        *p = b;
        if (++pos_[j] == 17 * (11 - j)) pos_[j] = 0;
    }
    if (++fill_ == 204) {
        fill_ = 0;
        if (warmup_)
            --warmup_;
        else
            codeword();
    }
}

void Outer::codeword() {
    uint32_t r0 = 0, r1 = 0, r2 = 0, r3 = 0;
    for (int i = 0; i < 188; ++i) {
        const uint32_t* t = rs_[(r0 ^ cw_[i]) & 255];
        r0 = ((r0 >> 8) | (r1 << 24)) ^ t[0];
        r1 = ((r1 >> 8) | (r2 << 24)) ^ t[1];
        r2 = ((r2 >> 8) | (r3 << 24)) ^ t[2];
        r3 = (r3 >> 8) ^ t[3];
    }
    uint32_t p[4];
    std::memcpy(p, cw_ + 188, 16);
    const uint32_t rem[4] = {r0 ^ p[0], r1 ^ p[1], r2 ^ p[2], r3 ^ p[3]};
    int fixed = 0;
    if (rem[0] | rem[1] | rem[2] | rem[3]) {
        uint8_t rb[16];
        std::memcpy(rb, rem, 16);
        fixed = correct(cw_, rb);
    }
    const bool bad = fixed < 0;
    if (cw_[0] == 0xB8 && !bad) group_ = 0;
    if (group_ >= 8) return;  // the randomiser's phase is not known yet
    /* PRBS 1 + x^14 + x^15, restarted every eight packets and running over the sync bytes. */
    static_assert(sizeof(cw_) == 204, "codeword size");
    uint32_t reg = 0xA9;
    for (uint32_t n = group_ * 188u; n; --n) {
        const uint32_t v = ((reg >> 6) ^ (reg >> 7)) & 255;  // eight steps at once
        reg = ((reg << 8) | v) & 0x7FFF;
    }
    cw_[0] = 0x47;
    for (int i = 1; i < 188; ++i) {
        const uint32_t v = ((reg >> 6) ^ (reg >> 7)) & 255;
        reg = ((reg << 8) | v) & 0x7FFF;
        cw_[i] ^= static_cast<uint8_t>(v);
    }
    group_ = (group_ + 1) & 7;
    if (bad) {
        cw_[1] |= 0x80;
        ++stats_.bad_packets;
    } else {
        ++stats_.packets;
        stats_.fixed_bytes += static_cast<uint32_t>(fixed);
    }
    fn_(ctx_, cw_, bad);
}

/* Berlekamp-Massey, Chien and Forney from the 16-byte remainder. Bytes changed, or -1. */
int Outer::correct(uint8_t* cw, const uint8_t* rem) {
    const auto mul = [this](uint8_t a, uint8_t b) -> uint8_t {
        return (a && b) ? exp_[log_[a] + log_[b]] : 0;
    };
    uint8_t s[16];
    for (int i = 0; i < 16; ++i) {
        uint8_t v = 0;
        for (int k = 0; k < 16; ++k) v = static_cast<uint8_t>(mul(v, exp_[i]) ^ rem[k]);
        s[i] = v;
    }
    uint8_t l[17] = {1}, b[17] = {1};
    int len = 0, m = 1;
    uint8_t bb = 1;
    for (int n = 0; n < 16; ++n) {
        uint8_t d = s[n];
        for (int i = 1; i <= len; ++i) d ^= mul(l[i], s[n - i]);
        if (d == 0) {
            ++m;
            continue;
        }
        const uint8_t c = mul(d, exp_[255 - log_[bb]]);
        uint8_t t[17];
        std::memcpy(t, l, 17);
        for (int i = m; i < 17; ++i) l[i] ^= mul(c, b[i - m]);
        if (2 * len <= n) {
            len = n + 1 - len;
            std::memcpy(b, t, 17);
            bb = d;
            m = 1;
        } else {
            ++m;
        }
    }
    if (len > 8) return -1;
    uint8_t om[16];
    for (int i = 0; i < 16; ++i) {
        uint8_t v = 0;
        for (int k = 0; k <= len && k <= i; ++k) v ^= mul(l[k], s[i - k]);
        om[i] = v;
    }
    int found = 0;
    uint8_t where[8], value[8];
    for (int pos = 0; pos < 204; ++pos) {  // power of x: byte 203 - pos
        const int inv = (255 - pos) % 255;
        uint8_t v = 0;
        for (int k = 0; k <= len; ++k) v ^= l[k] ? exp_[(log_[l[k]] + inv * k) % 255] : 0;
        if (v) continue;
        if (found == len) return -1;
        uint8_t num = 0, den = 0;
        for (int k = 0; k < 16; ++k) num ^= om[k] ? exp_[(log_[om[k]] + inv * k) % 255] : 0;
        for (int k = 1; k <= len; k += 2) den ^= l[k] ? exp_[(log_[l[k]] + inv * (k - 1)) % 255] : 0;
        if (!den) return -1;
        where[found] = static_cast<uint8_t>(203 - pos);
        value[found++] = mul(mul(num, exp_[255 - log_[den]]), exp_[pos]);
    }
    if (found != len) return -1;
    for (int i = 0; i < found; ++i) cw[where[i]] ^= value[i];
    return found;
}

}  // namespace dvbt
