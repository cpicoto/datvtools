// SPDX-License-Identifier: GPL-3.0-or-later
// host <iq.s16> <sent.ts> [out.ts]: decodes and compares packet by packet.
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <iterator>
#include <map>
#include <memory>
#include <string>
#include <vector>

#include "../core/front.hpp"

struct Out {
    std::vector<std::string> good;
    size_t bad = 0;
};
static std::vector<char> slurp(const char* p) {
    std::ifstream f(p, std::ios::binary);
    return {std::istreambuf_iterator<char>(f), {}};
}
int main(int argc, char** argv) {
    if (argc < 3) return 2;
    const auto iq = slurp(argv[1]), ts = slurp(argv[2]);
    Out out;
    auto rx = std::make_unique<dvbt::Receiver>();
    rx->init([](void* c, const uint8_t* p, bool bad) {
        auto* o = static_cast<Out*>(c);
        if (bad) ++o->bad; else o->good.emplace_back(reinterpret_cast<const char*>(p), 188);
    }, &out);
    const auto* x = reinterpret_cast<const dvbt::Cplx*>(iq.data());
    const size_t n = iq.size() / 4;
    size_t locked = 0;
    const char* over = std::getenv("OVER");
    auto front = std::make_unique<dvbt::Front>();
    if (over) front->init(static_cast<uint32_t>(__builtin_ctz(static_cast<unsigned>(std::atoi(over)))));
    for (size_t i = 0; i < n;) {
        if (over) {
            /* As the radio delivers them. */
            if (n - i < 2048) break;
            int8_t iq8[4096];
            for (size_t k = 0; k < 2048; ++k) {
                iq8[2 * k] = static_cast<int8_t>(x[i + k].re);
                iq8[2 * k + 1] = static_cast<int8_t>(x[i + k].im);
            }
            if (!front->run(iq8, 2048, *rx)) rx->lost_samples();
            i += 2048;
        } else {
            i += rx->push(x + i, std::min<size_t>(512, n - i));
        }
        while (rx->process());
        if (!locked && rx->status().state == dvbt::RxStatus::kLocked) locked = i;
    }
    if (argc > 3) {
        std::ofstream f(argv[3], std::ios::binary);
        for (const auto& g : out.good) f.write(g.data(), 188);
    }
    /* The sent packets, in order; each good packet must be the next one. */
    size_t wrong = 0, at = 0, first = 0;
    const size_t total = ts.size() / 188;
    bool started = false;
    for (const auto& g : out.good) {
        size_t k = at;
        /* Null packets repeat: find the start from a packet that does not. */
        if (!started) {
            if (std::memcmp(g.data() + 4, "\xff\xff\xff\xff\xff\xff\xff\xff", 8) == 0) continue;
            while (k < total && std::memcmp(ts.data() + 188 * k, g.data(), 188)) ++k;
            if (k == total) { ++wrong; continue; }
            started = true;
            first = k;
        } else {
            while (k < total && k < at + 200 && std::memcmp(ts.data() + 188 * k, g.data(), 188)) ++k;
            if (k == total || k == at + 200) { ++wrong; continue; }
        }
        at = k + 1;
    }
    const auto& s = rx->status();
    std::printf("state %d guard %d mod %d rate %d off %.3f mer %.1f lock@%zu good %zu bad %zu fixed %u wrong %zu first %zu last %zu/%zu\n",
                s.state, s.guard, s.modulation, s.rate, s.offset_mhz / 1000.0, s.mer_db10 / 10.0, locked, out.good.size(), out.bad,
                rx->outer_stats().fixed_bytes, wrong, first, at, total);
    return s.state == dvbt::RxStatus::kLocked && started && !wrong && !out.bad ? 0 : 1;
}
