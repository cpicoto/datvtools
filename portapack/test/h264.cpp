// SPDX-License-Identifier: GPL-3.0-or-later
// h264 <in.h264> <out.yuv> [drop]: the I pictures as cropped I420. drop: lose a piece of data
// every so many pieces.
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <iterator>
#include <memory>
#include <vector>

#include "../core/h264.hpp"

struct Feed {
    std::vector<char> d;
    size_t at = 0, count = 0, drop = 0;
    h264::Input in;
    std::vector<uint8_t> pic[3];
    h264::Format f{};
    size_t w = 0;
    FILE* out;
};
int main(int argc, char** argv) {
    if (argc < 3) return 2;
    auto s = std::make_unique<Feed>();
    std::ifstream f(argv[1], std::ios::binary);
    s->d.assign(std::istreambuf_iterator<char>(f), {});
    s->out = std::fopen(argv[2], "wb");
    if (argc > 3) s->drop = static_cast<size_t>(std::atoi(argv[3]));
    s->in.ctx = s.get();
    s->in.next = [](void* c, size_t& n) -> const uint8_t* {
        auto& t = *static_cast<Feed*>(c);
        if (t.at >= t.d.size()) {
            t.in.quit = true;
            return nullptr;
        }
        const auto* p = reinterpret_cast<const uint8_t*>(t.d.data()) + t.at;
        n = std::min<size_t>(184, t.d.size() - t.at);
        t.at += n;
        return t.drop && ++t.count % t.drop == 0 ? nullptr : p;
    };
    h264::Output o;
    o.ctx = s.get();
    o.begin = [](void* c, const h264::Format& g) {
        auto& t = *static_cast<Feed*>(c);
        t.f = g;
        t.w = (g.width + 15u) / 16;
        const size_t n = t.w * ((g.height + 15u) / 16);
        t.pic[0].assign(n * 256, 0);
        t.pic[1].assign(n * 64, 128);
        t.pic[2].assign(n * 64, 128);
        return true;
    };
    o.block = [](void* c, const h264::Macroblock& m) {
        auto& t = *static_cast<Feed*>(c);
        for (size_t y = 0; y < 16; ++y)
            for (size_t x = 0; x < 16; ++x) t.pic[0].at((m.y * 16 + y) * t.w * 16 + m.x * 16 + x) = m.luma[y * h264::Decoder::kStride + x];
        for (size_t y = 0; y < 8; ++y)
            for (size_t x = 0; x < 8; ++x) {
                const size_t k = (m.y * 8 + y) * t.w * 8 + m.x * 8 + x;
                t.pic[1].at(k) = m.cb[y * h264::Decoder::kStride + x];
                t.pic[2].at(k) = m.cr[y * h264::Decoder::kStride + x];
            }
    };
    o.end = [](void*, uint32_t, bool) {};
    const auto write = [](const Feed& t) {
        for (int i = 0; i < 3; ++i)
            for (size_t y = 0; y < (i ? t.f.height / 2u : t.f.height); ++y)
                std::fwrite(t.pic[i].data() + y * t.w * (i ? 8 : 16), 1, i ? t.f.width / 2u : t.f.width, t.out);
    };
    auto d = std::make_unique<h264::Decoder>();
    d->init(&s->in, o);
    const auto& st = d->stats();
    for (uint32_t seen = 0; !s->in.quit;) {
        d->nal();
        if (st.pictures != seen) write(*s);
        seen = st.pictures;
    }
    std::printf("pictures %u broken %u other slices %u trouble %d, decoder %zu bytes\n", st.pictures, st.broken, st.others,
                static_cast<int>(st.trouble), sizeof(h264::Decoder));
    return std::fclose(s->out);
}
