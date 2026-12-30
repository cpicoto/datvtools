// SPDX-License-Identifier: GPL-3.0-or-later
// picture <in.ts> <out prefix>: what the screen would show, one PPM for each still picture.
#include <cstdio>
#include <cstring>
#include <fstream>
#include <iterator>
#include <memory>
#include <string>
#include <vector>

#include "../core/picture.hpp"

static std::vector<char> ts;
static size_t at;
static std::unique_ptr<dvbt::PacketRing> packets;
static std::unique_ptr<dvbt::RowRing> rows;
static std::vector<uint8_t> screen(240 * 180 * 3);

static bool wait() {
    const uint32_t end = rows->head;
    const bool drew = rows->tail != end;
    for (uint32_t t = rows->tail; t != end; ++t) {
        const uint32_t k = t % dvbt::RowRing::kRows;
        for (size_t x = 0; x < 240; ++x) {
            const uint16_t v = rows->pixel[k][x];
            uint8_t* p = &screen.at((rows->y[k] * 240u + x) * 3);
            p[0] = static_cast<uint8_t>(v >> 11 << 3);
            p[1] = static_cast<uint8_t>((v >> 5 & 63) << 2);
            p[2] = static_cast<uint8_t>((v & 31) << 3);
        }
    }
    rows->tail = end;
    if (drew) return true;
    for (int i = 0; i < 20; ++i, at += 188) {
        if (at + 188 > ts.size()) return i != 0;
        packets->put(reinterpret_cast<const uint8_t*>(ts.data()) + at);
    }
    return true;
}

int main(int argc, char** argv) {
    if (argc < 3) return 2;
    std::ifstream f(argv[1], std::ios::binary);
    ts.assign(std::istreambuf_iterator<char>(f), {});
    packets = std::make_unique<dvbt::PacketRing>();
    rows = std::make_unique<dvbt::RowRing>();
    auto p = std::make_unique<dvbt::Picture>();
    p->init(packets.get(), rows.get(), wait);
    uint32_t seen = 0;
    while (!p->stopped()) {
        p->run_one();
        if (p->status().pictures != seen) {
            seen = p->status().pictures;
            const size_t keep = at;
            at = ts.size();
            wait();
            at = keep;
            std::ofstream o(std::string(argv[2]) + std::to_string(seen) + ".ppm", std::ios::binary);
            o << "P6\n240 " << int(p->status().shown_h) << "\n255\n";
            o.write(reinterpret_cast<const char*>(screen.data()), 240 * p->status().shown_h * 3);
        }
    }
    const auto& s = p->status();
    std::printf("'%s' video 0x%02x %ux%u shown %ux%u pictures %u broken %u others %u trouble %d, %zu bytes\n", s.service, s.video, s.width,
                s.height, s.shown_w, s.shown_h, s.pictures, s.broken, s.others, int(s.trouble), sizeof(dvbt::Picture));
}
