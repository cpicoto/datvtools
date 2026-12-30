// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

#include "picture.hpp"

#include <cstring>

namespace dvbt {

namespace {
inline void barrier() { __asm__ volatile("" ::: "memory"); }
constexpr uint32_t kNone = 0x2000;  // no PID is this large
inline int32_t clip8(int32_t v) { return v < 0 ? 0 : v > 255 ? 255 : v; }
}  // namespace

void Picture::init(const PacketRing* in, RowRing* out, bool (*wait)()) {
    std::memset(static_cast<void*>(this), 0, sizeof(*this));
    in_ = in;
    rows_ = out;
    wait_ = wait;
    at_ = in->head;
    pmt_ = video_ = kNone;
    band_ = -1;
    input_.ctx = this;
    input_.next = [](void* c, size_t& n) { return static_cast<Picture*>(c)->next(n); };
    h264::Output o;
    o.ctx = this;
    o.begin = [](void* c, const h264::Format& f) { return static_cast<Picture*>(c)->begin(f); };
    o.block = [](void* c, const h264::Macroblock& m) { static_cast<Picture*>(c)->block(m); };
    o.end = [](void* c, uint32_t, bool whole) {
        auto& t = *static_cast<Picture*>(c);
        if (!whole)
            t.band_ = -1;
        else if (t.band_whole())
            t.publish();
    };
    decoder_.init(&input_, o);
}

const PictureStatus& Picture::status() {
    const auto& s = decoder_.stats();
    st_.trouble = s.trouble;
    st_.pictures = s.pictures;
    st_.broken = s.broken;
    st_.others = s.others;
    return st_;
}

/* Tables that fit in one packet, which these always do for a single programme. */
void Picture::section(const uint8_t* p, size_t n, uint32_t pid) {
    if (n < 1 || p[0] + 1u + 8 > n) return;
    n -= p[0] + 1u;
    p += p[0] + 1;
    const size_t length = ((p[1] & 15u) << 8 | p[2]) + 3u;
    if (length > n || length < 12) return;
    const uint8_t *end = p + length - 4, *q = p + 8;
    if (pid == 0 && p[0] == 0) {
        for (; q + 4 <= end; q += 4)
            if (q[0] | q[1]) {
                const uint32_t pmt = (q[2] & 31u) << 8 | q[3];
                if (pmt != pmt_) video_ = kNone;
                pmt_ = pmt;
                return;
            }
    } else if (pid == pmt_ && p[0] == 2) {
        q += 4 + ((p[10] & 15u) << 8 | p[11]);
        uint8_t type = 0;
        uint32_t video = kNone;
        for (; q + 5 <= end; q += 5 + ((q[3] & 15u) << 8 | q[4])) {
            const bool known = q[0] == 0x1b || q[0] == 0x24 || q[0] == 0x02 || q[0] == 0x01 || q[0] == 0x10;
            if (!known || type == 0x1b) continue;
            type = q[0];
            if (type == 0x1b) video = (q[1] & 31u) << 8 | q[2];
        }
        if (video != video_) fresh_ = true;
        video_ = video;
        st_.video = type;
    } else if (pid == 0x11 && p[0] == 0x42) {
        for (q += 3; q + 5 <= end;) {
            const uint8_t* d = q + 5;
            const uint8_t* stop = d + ((q[3] & 15u) << 8 | q[4]);
            if (stop > end) return;
            for (; d + 2 <= stop && d + 2 + d[1] <= stop; d += 2 + d[1]) {
                if (d[0] != 0x48 || d[1] < 3) continue;
                const uint8_t *s = d + 4 + d[3], *last = d + 2 + d[1];
                if (s >= last) continue;
                size_t len = *s++, k = 0;
                for (; len && s < last && k < sizeof(st_.service) - 1; --len, ++s)
                    if (*s >= 32 && *s < 127) st_.service[k++] = static_cast<char>(*s);
                st_.service[k] = 0;
                return;
            }
            q = stop;
        }
    }
}

const uint8_t* Picture::next(size_t& n) {
    if (held_) {
        held_ = false;
        n = held_n_;
        return held_p_;
    }
    for (;;) {
        if (forget_) {
            forget_ = false;
            pmt_ = video_ = kNone;
            st_.service[0] = 0;
            st_.video = 0;
            fresh_ = true;
        }
        const auto got = in_->get(at_, packet_);
        if (got == PacketRing::kNothing) {
            if (!wait_()) {
                input_.quit = true;
                return nullptr;
            }
            continue;
        }
        if (got == PacketRing::kLost) {
            fresh_ = true;
            return nullptr;
        }
        const uint8_t* p = packet_;
        if (!(p[3] & 0x10)) continue;
        const uint32_t pid = (p[1] & 31u) << 8 | p[2];
        const size_t skip = p[3] & 0x20 ? 5u + p[4] : 4u;
        if (skip >= 188) continue;
        const bool start = p[1] & 0x40;
        if (pid != video_) {
            if (start && (pid == 0 || pid == pmt_ || pid == 0x11)) section(p + skip, 188 - skip, pid);
            continue;
        }
        const uint8_t counter = p[3] & 15;
        const bool jump = fresh_ || counter != ((counter_ + 1) & 15);
        if (!fresh_ && counter == counter_) continue;  // sent twice
        counter_ = counter;
        fresh_ = false;
        p += skip;
        n = 188 - skip;
        if (start) {
            if (n < 9 || p[8] + 9u >= n) {
                fresh_ = true;
                return nullptr;
            }
            n -= p[8] + 9u;
            p += p[8] + 9;
        }
        if (!jump) return p;
        held_ = true;
        held_n_ = n;
        held_p_ = p;
        return nullptr;
    }
}

bool Picture::begin(const h264::Format& f) {
    format_ = f;
    st_.width = f.width;
    st_.height = f.height;
    /* The largest size with the right shape that fits and enlarges nothing. */
    uint32_t sw = f.sar_w, sh = f.sar_h;
    while (sw > 255 || sh > 255) {  // so that nothing below passes 32 bits
        sw = (sw + 1) / 2;
        sh = (sh + 1) / 2;
    }
    const uint32_t wide = f.width * sw, high = f.height * sh;
    uint32_t w = f.width < RowRing::kWidth ? f.width : RowRing::kWidth;
    uint32_t h = w * high / wide;
    const uint32_t most = f.height < RowRing::kHeight ? f.height : RowRing::kHeight;
    if (h > most) {
        h = most;
        w = h * wide / high;
    }
    if (!w || !h) return false;
    st_.shown_w = static_cast<uint8_t>(w);
    st_.shown_h = static_cast<uint8_t>(h);
    box_x_ = f.width / w > 8 ? 8 : f.width / w;
    box_y_ = f.height / h > 8 ? 8 : f.height / h;
    share_ = 65536 / (box_x_ * box_y_);
    band_ = -1;
    return true;
}

bool Picture::band_whole() const { return band_ >= 0 && band_x_ * 16 >= format_.width; }

/* Drops the band instead if a part of it never came. */
void Picture::publish() {
    if (band_whole()) {
        barrier();
        rows_->head = rows_->head + band_n_;
    }
    band_ = -1;
}

namespace {
/* The first of `shown` pixels whose middle is at sample `s` of `all` or after it. */
inline uint32_t first_at(uint32_t s, uint32_t shown, uint32_t all) {
    const uint32_t t = 2 * s * shown;
    const uint32_t r = t <= all ? 0 : (t - all + 2 * all - 1) / (2 * all);
    return r < shown ? r : shown;
}
}  // namespace

void Picture::block(const h264::Macroblock& mb) {
    const uint32_t w = st_.shown_w, h = st_.shown_h;
    if (!w) return;
    if (band_ != mb.y) {
        publish();
        band_y_ = first_at(mb.y * 16u, h, format_.height);
        band_n_ = first_at(mb.y * 16u + 16, h, format_.height) - band_y_;
        while (rows_->head + band_n_ - rows_->tail > RowRing::kRows)
            if (!wait_()) return;
        for (uint32_t i = 0; i < band_n_; ++i) {
            const uint32_t slot = (rows_->head + i) % RowRing::kRows;
            rows_->y[slot] = static_cast<uint8_t>(band_y_ + i);
            std::memset(rows_->pixel[slot], 0, sizeof(rows_->pixel[slot]));
        }
        band_ = mb.y;
        band_x_ = 0;
    }
    if (mb.x == band_x_) ++band_x_;
    const uint32_t x0 = first_at(mb.x * 16u, w, format_.width), x1 = first_at(mb.x * 16u + 16, w, format_.width);
    constexpr uint32_t s = h264::Decoder::kStride;
    for (uint32_t i = 0; i < band_n_; ++i) {
        const uint32_t sy = (2 * (band_y_ + i) + 1) * format_.height / (2 * h) - mb.y * 16u;
        uint32_t ty = sy < box_y_ / 2 ? 0 : sy - box_y_ / 2;
        if (ty + box_y_ > 16) ty = 16 - box_y_;
        uint16_t* to = rows_->pixel[(rows_->head + i) % RowRing::kRows];
        const uint8_t *line = mb.luma + ty * s, *cb = mb.cb + sy / 2 * s, *cr = mb.cr + sy / 2 * s;
        for (uint32_t x = x0; x < x1; ++x) {
            const uint32_t sx = (2 * x + 1) * format_.width / (2 * w) - mb.x * 16u;
            uint32_t tx = sx < box_x_ / 2 ? 0 : sx - box_x_ / 2;
            if (tx + box_x_ > 16) tx = 16 - box_x_;
            uint32_t sum = 0;
            const uint8_t* q = line + tx;
            for (uint32_t a = 0; a < box_y_; ++a, q += s)
                for (uint32_t b = 0; b < box_x_; ++b) sum += q[b];
            /* BT.601, limited range */
            const int32_t l = (static_cast<int32_t>((sum * share_ + 32768) >> 16) - 16) * 298 + 128;
            const int32_t u = cb[sx / 2] - 128, v = cr[sx / 2] - 128;
            const int32_t r = clip8((l + 409 * v) >> 8), g = clip8((l - 100 * u - 208 * v) >> 8), b = clip8((l + 516 * u) >> 8);
            to[x] = static_cast<uint16_t>((r & 0xf8) << 8 | (g & 0xfc) << 3 | b >> 3);
        }
    }
}

}  // namespace dvbt
