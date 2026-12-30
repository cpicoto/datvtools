// SPDX-License-Identifier: GPL-3.0-or-later
// Counts Cortex-M4 instructions a symbol under QEMU (mps2-an386, -icount shift=0: 1 ns each).
#include <cstdint>
#include <cstring>

#include "../core/front.hpp"

extern "C" {
extern uint32_t _sdata, _edata, _ldata, _sbss, _ebss, _stack;
extern const int8_t iq_start[], iq_end[];
void start();
}
__asm(".section .rodata\n.global iq_start\niq_start: .incbin \"" IQ_FILE "\"\n.global iq_end\niq_end:\n.text");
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

uint32_t g_lap[5], g_from;
static dvbt::Receiver rx;
static uint32_t good, bad;

void start() {
    *reinterpret_cast<volatile uint32_t*>(0xE000ED88) |= 0xF << 20;  // FPU
    __asm volatile("dsb\nisb");
    std::memcpy(&_sdata, &_ldata, reinterpret_cast<uintptr_t>(&_edata) - reinterpret_cast<uintptr_t>(&_sdata));
    std::memset(&_sbss, 0, reinterpret_cast<uintptr_t>(&_ebss) - reinterpret_cast<uintptr_t>(&_sbss));
    kSyst[1] = 0xFFFFFF;
    kSyst[2] = 0;
    kSyst[0] = 5;
    rx.init([](void*, const uint8_t*, bool b) { ++(b ? bad : good); }, nullptr);
    const uint32_t t0 = now();
    uint32_t n0 = 100000;
    __asm volatile("1: subs %0, #1\n bne 1b" : "+r"(n0) : : "cc");  // 200,000 instructions
    print("calibration, 200000: ", (now() - t0) * 40);
    {
        static dvbt::Viterbi v;
        const uint32_t t1 = now();
        for (int i = 0; i < 1024; ++i) v.step2(0x32, 0x2D);
        print("viterbi, a bit: ", (now() - t1) * 40 / 2048);
        static dvbt::Cplx f[2048];
        dab::fft2048(f);
        const uint32_t t2 = now();
        dab::fft2048(f);
        print("transform: ", (now() - t2) * 40);
    }
    {
        static dvbt::Front front;
        alignas(4) static int8_t iq[4096];
        for (uint32_t h = 1; h <= 3; ++h) {
            front.init(h);
            const uint32_t t1 = now();
            front.run(iq, 2048, rx);
            print("channel filter, a thousand radio samples: ", (now() - t1) * 40 * 1000 / 2048);
        }
        rx.init([](void*, const uint8_t*, bool b) { ++(b ? bad : good); }, nullptr);
    }
    print("receiver bytes ", sizeof(rx));
    const int8_t* p = iq_start;
    uint32_t total = 0, symbols = 0, worst = 0, acquire = 0;
    while (p < iq_end) {
        dvbt::Cplx x[128];
        size_t n = 0;
        for (; n < 128 && p + 1 < iq_end; ++n, p += 2) x[n] = {p[0], p[1]};
        rx.push(x, n);
        for (;;) {
            const uint32_t before = rx.status().symbols;
            const bool locked = rx.status().state == dvbt::RxStatus::kLocked && rx.packets_synced();
            const uint32_t t = now();
            if (locked && !symbols) std::memset(g_lap, 0, sizeof(g_lap));
            g_from = t;
            const bool more = rx.process();
            const uint32_t dt = (now() - t) & 0xFFFFFF;
            if (!locked && more && dt > acquire) acquire = dt;
            if (locked && rx.status().symbols != before) {
                total += dt;
                ++symbols;
                if (dt > worst) worst = dt;
            }
            if (!more) break;
        }
    }
    print("good ", good);
    print("bad ", bad);
    print("symbols ", symbols);
    print("instructions a symbol ", symbols ? total / symbols * 40 : 0);
    static const char* const names[5] = {"  carrier offset ", "  transform ", "  channel ", "  demap ", "  viterbi and outer "};
    for (int i = 0; i < 5; ++i) print(names[i], symbols ? g_lap[i] / symbols * 40 : 0);
    print("worst symbol ", worst * 40);
    print("longest acquisition step ", acquire * 40);
    sys(0x18, reinterpret_cast<const void*>(0x20026));
    for (;;);
}
