// SPDX-License-Identifier: GPL-3.0-or-later
// Counts Cortex-M4 instructions a still picture under QEMU, from a transport stream.
#include <cstdint>
#include <cstring>

#include "../core/picture.hpp"

extern "C" {
extern uint32_t _sdata, _edata, _ldata, _sbss, _ebss, _stack;
extern const int8_t ts_start[], ts_end[];
void start();
}
__asm(".section .rodata\n.global ts_start\nts_start: .incbin \"" TS_FILE "\"\n.global ts_end\nts_end:\n.text");
__attribute__((section(".vectors"), used)) const void* const vectors[2] = {&_stack, reinterpret_cast<const void*>(&start)};

static void sys(int op, const void* arg) {
    register int r0 __asm("r0") = op;
    register const void* r1 __asm("r1") = arg;
    __asm volatile("bkpt 0xAB" : "+r"(r0) : "r"(r1) : "memory");
}
static void print(const char* name, uint32_t v) {
    char b[80], d[12];
    int n = 0, k = 0;
    while (*name) b[n++] = *name++;
    do d[k++] = static_cast<char>('0' + v % 10); while (v /= 10);
    while (k) b[n++] = d[--k];
    b[n++] = '\n';
    b[n] = 0;
    sys(4, b);
}
static volatile uint32_t* const kSyst = reinterpret_cast<uint32_t*>(0xE000E010);
uint32_t now() { return 0xFFFFFFu - kSyst[2]; }  // 25 MHz: 40 instructions a tick

static dvbt::PacketRing packets;
static dvbt::RowRing rows;
static dvbt::Picture picture;
static uint32_t spent, longest, last;
static const int8_t* at = ts_start;

/* The other processor and the receiver, neither of them on the clock. */
static bool wait() {
    spent += (now() - last) & 0xFFFFFF;
    if (rows.tail != rows.head) {
        rows.tail = rows.head;
    } else {
        for (int i = 0; i < 16; ++i, at += 188) {
            if (at + 188 > ts_end) return false;
            packets.put(reinterpret_cast<const uint8_t*>(at));
        }
    }
    last = now();
    return true;
}

void start() {
    *reinterpret_cast<volatile uint32_t*>(0xE000ED88) |= 0xF << 20;  // FPU
    __asm volatile("dsb\nisb");
    std::memcpy(&_sdata, &_ldata, reinterpret_cast<uintptr_t>(&_edata) - reinterpret_cast<uintptr_t>(&_sdata));
    std::memset(&_sbss, 0, reinterpret_cast<uintptr_t>(&_ebss) - reinterpret_cast<uintptr_t>(&_sbss));
    kSyst[1] = 0xFFFFFF;
    kSyst[2] = 0;
    kSyst[0] = 5;
    picture.init(&packets, &rows, wait);
    last = now();
    uint32_t others = 0, seen = 0, total = 0;
    while (!picture.stopped()) {
        spent = 0;
        last = now();
        picture.run_one();
        spent += (now() - last) & 0xFFFFFF;
        if (picture.status().pictures != seen) {
            ++seen;
            total += spent;
            if (spent > longest) longest = spent;
        } else {
            others += spent;
        }
    }
    print("pictures ", seen);
    print("broken ", picture.status().broken);
    print("thousand instructions a picture ", seen ? total / seen * 40 / 1000 : 0);
    print("longest, thousand ", longest * 40 / 1000);
    print("skipping the rest, thousand in all ", others * 40 / 1000);
    sys(0x18, reinterpret_cast<const void*>(0x20026));
    for (;;);
}
