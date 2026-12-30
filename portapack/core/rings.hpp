// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

/* What the two processors of the HackRF hand each other, in memory both can see. */
#pragma once

#include <cstdint>
#include <cstring>

namespace dvbt {

/* Good packets, newest last. One writer. Any number of readers, each with its own count: one that
 * falls more than kPackets behind has lost some. */
struct PacketRing {
    static constexpr uint32_t kPackets = 64;
    volatile uint32_t head;
    uint8_t packet[kPackets][188];

    void put(const uint8_t* p) {
        std::memcpy(packet[head % kPackets], p, 188);
        __asm__ volatile("" ::: "memory");
        head = head + 1;
    }
    enum Got { kNothing, kPacket, kLost };
    /* Copies packet number `at` and moves on. */
    Got get(uint32_t& at, uint8_t* to) const {
        if (at == head) return kNothing;
        /* the slot after the newest may be half written */
        if (head - at < kPackets) {
            std::memcpy(to, packet[at % kPackets], 188);
            __asm__ volatile("" ::: "memory");
            if (head - at < kPackets) {
                ++at;
                return kPacket;
            }
        }
        at = head - kPackets / 2;
        return kLost;
    }
};

struct RowRing {
    static constexpr uint32_t kRows = 16;  // a power of two, and no less than a macroblock
    static constexpr uint32_t kWidth = 240, kHeight = 180;
    volatile uint32_t head, tail;
    uint8_t y[kRows];
    uint16_t pixel[kRows][kWidth];
};

}  // namespace dvbt
