// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

#include "h264.hpp"

#include <cstring>

#include "h264_tables.hpp"

namespace h264 {

namespace {

constexpr uint32_t kS = Decoder::kStride;

/* Offsets into the packed contexts: 0 to 10, 60 to 275, 399 to 435. */
constexpr uint32_t at60(uint32_t i) { return i - 60 + 11; }
constexpr uint32_t at399(uint32_t i) { return i - 399 + 227; }

constexpr uint8_t kNextLps[64] = {0,  0,  1,  2,  2,  4,  4,  5,  6,  7,  8,  9,  9,  11, 11, 12,
                                  13, 13, 15, 15, 16, 16, 18, 18, 19, 19, 21, 21, 22, 22, 23, 24,
                                  24, 25, 26, 26, 27, 27, 28, 29, 29, 30, 30, 30, 31, 32, 32, 33,
                                  33, 33, 34, 34, 35, 35, 35, 36, 36, 36, 37, 37, 37, 38, 38, 63};
constexpr uint8_t kNorm4[6][3] = {{10, 13, 16}, {11, 14, 18}, {13, 16, 20}, {14, 18, 23}, {16, 20, 25}, {18, 23, 29}};
constexpr uint8_t kNorm8[6][6] = {{20, 18, 32, 19, 25, 24}, {22, 19, 35, 21, 28, 26}, {26, 23, 42, 24, 33, 31},
                                  {28, 25, 45, 26, 35, 33}, {32, 28, 51, 30, 40, 38}, {36, 32, 58, 34, 46, 43}};
constexpr uint8_t kClass8[16] = {0, 3, 4, 3, 3, 1, 5, 1, 4, 5, 2, 5, 3, 1, 5, 1};
constexpr uint8_t kBlockX[16] = {0, 1, 0, 1, 2, 3, 2, 3, 0, 1, 0, 1, 2, 3, 2, 3};
constexpr uint8_t kBlockY[16] = {0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 3, 3, 2, 2, 3, 3};
constexpr uint8_t kChromaQp[22] = {29, 30, 31, 32, 32, 33, 34, 34, 35, 35, 36, 36, 37, 37, 37, 38, 38, 38, 39, 39, 39, 39};
constexpr uint8_t kSar[17][2] = {{1, 1}, {1, 1}, {12, 11}, {10, 11}, {16, 11}, {40, 33}, {24, 11}, {20, 11}, {32, 11},
                                 {80, 33}, {18, 11}, {15, 11}, {64, 33}, {160, 99}, {4, 3}, {3, 2}, {2, 1}};

inline uint32_t norm4(uint32_t rem, uint32_t pos) {
    return kNorm4[rem][(pos & 1) + ((pos >> 2) & 1)];
}
inline uint32_t norm8(uint32_t rem, uint32_t pos) {
    return kNorm8[rem][kClass8[(pos & 3) + ((pos >> 1) & 12)]];
}
inline uint8_t clip(int32_t v) {
#if defined(__ARM_FEATURE_DSP)
    uint32_t r;
    __asm__("usat %0, #8, %1" : "=r"(r) : "r"(v));
    return static_cast<uint8_t>(r);
#else
    return static_cast<uint8_t>(v < 0 ? 0 : v > 255 ? 255 : v);
#endif
}

}  // namespace

/* ---- bytes ---- */

uint32_t NalBytes::raw() {
    while (p_ == end_) {
        size_t n = 0;
        if (in_->quit) {
            lost_ = true;
            return 0x100;
        }
        const uint8_t* p = in_->next(in_->ctx, n);
        if (!p) {
            lost_ = true;
            return 0x100;
        }
        p_ = p;
        end_ = p + n;
    }
    return *p_++;
}

uint32_t NalBytes::byte() {
    if (ended_) {
        ++over_;
        return 0;
    }
    uint32_t b = raw();
    if (zeros_ >= 2 && b <= 3) {
        if (b == 3) {
            zeros_ = 0;
            b = raw();
        } else {
            /* 00 00 01 is the next unit, 00 00 00 is filling before it */
            start_ = b == 1;
            ended_ = true;
            return 0;
        }
    }
    if (b > 255) {
        ended_ = true;
        zeros_ = 0;
        return 0;
    }
    zeros_ = b ? 0 : zeros_ + 1;
    return b;
}

void NalBytes::hunt() {
    if (!ended_ || !start_) {
        uint32_t zeros = zeros_;
        for (;;) {
            const uint32_t b = raw();
            if (b > 255) {
                if (in_->quit) return;
                zeros = 0;
                continue;
            }
            if (b == 1 && zeros >= 2) break;
            zeros = b ? 0 : zeros + 1;
        }
    }
    zeros_ = over_ = 0;
    ended_ = lost_ = start_ = false;
}

/* ---- bits ---- */

void Decoder::fill() {
    while (left_ <= 24) {
        cache_ |= nal_.byte() << (24 - left_);
        left_ += 8;
    }
}

void Decoder::start_bits() {
    cache_ = 0;
    left_ = 0;
    fill();
}

uint32_t Decoder::ue() {
    uint32_t n = 0;
    while (!peek(1)) {
        skip(1);
        if (++n > 16) {
            error_ = true;
            return 0;
        }
    }
    skip(1);
    return (1u << n) - 1 + bits(n);
}

int32_t Decoder::se() {
    const uint32_t v = ue();
    return v & 1 ? static_cast<int32_t>(v + 1) / 2 : -static_cast<int32_t>(v / 2);
}

/* Anything besides the stop bit? The cache holds 25 bits or more, enough to have met the end of
 * the unit if only the stop bit and its filling are left. */
bool Decoder::more() {
    if (cache_ != 0x80000000u) return cache_ != 0;
    return !nal_.ended();
}

/* ---- arithmetic decoder (9.3): value_ is the offset with spare_ more bits behind it ---- */

void Decoder::more_value() {
    value_ = value_ << 16;
    value_ |= nal_.byte() << 8;
    value_ |= nal_.byte();
    spare_ += 16;
}

void Decoder::start_cabac(int qp) {
    if (left_ & 7) skip(static_cast<uint32_t>(left_ & 7));
    /* what the bit cache holds goes first */
    value_ = 0;
    spare_ = -9;
    while (left_ > 8) {
        value_ = value_ << 8 | cache_ >> 24;
        cache_ <<= 8;
        left_ -= 8;
        spare_ += 8;
    }
    /* 25 bits are never more than the value can hold: 9 + 15 */
    if (left_ == 8) {
        value_ = value_ << 8 | cache_ >> 24;
        left_ = 0;
        spare_ += 8;
    }
    range_ = 510;
    for (uint32_t i = 0; i < sizeof(ctx_); ++i) {
        int s = ((kContextInit[i][0] * qp) >> 4) + kContextInit[i][1];
        s = s < 1 ? 1 : s > 126 ? 126 : s;
        ctx_[i] = static_cast<uint8_t>(s > 63 ? (s - 64) * 2 + 1 : (63 - s) * 2);
    }
}

inline uint32_t Decoder::bin(uint8_t& ctx) {
    const uint32_t c = ctx, lps = kRangeLps[c >> 1][(range_ >> 6) & 3];
    uint32_t v = c & 1;
    range_ -= lps;
    const uint32_t edge = range_ << spare_;
    if (value_ < edge) {
        if (c < 124) ctx = static_cast<uint8_t>(c + 2);
        if (range_ >= 256) return v;
        range_ <<= 1;
        --spare_;
    } else {
        value_ -= edge;
        const uint32_t n = static_cast<uint32_t>(__builtin_clz(lps)) - 23;
        range_ = lps << n;
        spare_ -= static_cast<int32_t>(n);
        ctx = static_cast<uint8_t>(c < 2 ? c ^ 1 : kNextLps[c >> 1] * 2 | v);
        v ^= 1;
    }
    if (spare_ < 0) more_value();
    return v;
}

inline uint32_t Decoder::bypass() {
    if (--spare_ < 0) more_value();
    const uint32_t edge = range_ << spare_;
    if (value_ < edge) return 0;
    value_ -= edge;
    return 1;
}

uint32_t Decoder::terminate() {
    range_ -= 2;
    if (value_ >= range_ << spare_) return 1;
    if (range_ < 256) {
        range_ <<= 1;
        if (--spare_ < 0) more_value();
    }
    return 0;
}

/* ---- parameter sets ---- */

void Decoder::init(Input* in, const Output& out) {
    std::memset(static_cast<void*>(this), 0, sizeof(*this));
    nal_.init(in);
    out_ = out;
}

void Decoder::list(uint8_t* to, uint32_t n, const uint8_t* standard, const uint8_t* fall) {
    if (!bits(1)) {
        std::memmove(to, fall, n);
        return;
    }
    uint32_t last = 8, next = 8;
    for (uint32_t i = 0; i < n; ++i) {
        if (next) {
            next = (last + static_cast<uint32_t>(se())) & 255;
            if (!i && !next) {
                std::memcpy(to, standard, n);
                return;
            }
        }
        to[i] = static_cast<uint8_t>(last = next ? next : last);
    }
}

/* Into w4_ and w8_. Only intra blocks are ever scaled here, but every list has to be read. */
void Decoder::lists(bool present, bool with8, const uint8_t* fall4, const uint8_t* fall8) {
    if (!present) return;
    uint8_t other[64];
    list(w4_[0], 16, kDefault4, fall4);
    list(w4_[1], 16, kDefault4, w4_[0]);
    list(w4_[2], 16, kDefault4, w4_[1]);
    for (int i = 0; i < 3; ++i) list(other, 16, kDefault4, kDefault4);
    if (!with8) return;
    list(w8_, 64, kDefault8, fall8);
    list(other, 64, kDefault8, kDefault8);
}

void Decoder::sps() {
    profile_ = static_cast<uint8_t>(bits(8));
    bits(16);
    sps_id_ = static_cast<uint8_t>(ue());
    unsupported_ = false;
    std::memset(w4_, 16, sizeof(w4_));
    std::memset(w8_, 16, sizeof(w8_));
    sps_lists_ = false;
    if (profile_ == 100 || profile_ == 110 || profile_ == 122 || profile_ == 244 || profile_ == 44 ||
        profile_ == 83 || profile_ == 86 || profile_ == 118 || profile_ == 128) {
        const uint32_t chroma = ue();
        const bool planes = chroma == 3 && bits(1);
        const uint32_t depth = ue() | ue();
        const uint32_t lossless = bits(1);
        unsupported_ = chroma != 1 || planes || depth || lossless;
        sps_lists_ = bits(1);
        lists(sps_lists_ && chroma != 3, true, kDefault4, kDefault8);
    }
    std::memcpy(sps4_, w4_, sizeof(w4_));
    std::memcpy(sps8_, w8_, sizeof(w8_));
    frame_bits_ = static_cast<uint8_t>(ue() + 4);
    poc_type_ = static_cast<uint8_t>(ue());
    if (poc_type_ == 0) {
        poc_bits_ = static_cast<uint8_t>(ue() + 4);
    } else if (poc_type_ == 1) {
        delta_zero_ = bits(1);
        se();
        se();
        for (uint32_t n = ue(); n && !error_; --n) se();
    }
    ue();
    bits(1);
    const uint32_t w = ue() + 1, map = ue() + 1;
    frame_only_ = bits(1);
    const uint32_t h = frame_only_ ? map : map * 2;
    mbaff_ = !frame_only_ && bits(1);
    bits(1);
    uint32_t crop[4] = {0, 0, 0, 0};
    if (bits(1))
        for (auto& c : crop) c = ue();
    const uint32_t step_y = frame_only_ ? 2 : 4;
    if (crop[0] || crop[2]) unsupported_ = true;  // blocks are handed out from the uncropped corner
    fmt_.sar_w = fmt_.sar_h = 1;
    if (bits(1) && bits(1)) {
        const uint32_t idc = bits(8);
        if (idc == 255) {
            fmt_.sar_w = static_cast<uint16_t>(bits(16));
            fmt_.sar_h = static_cast<uint16_t>(bits(16));
            if (!fmt_.sar_w || !fmt_.sar_h) fmt_.sar_w = fmt_.sar_h = 1;
        } else if (idc < 17) {
            fmt_.sar_w = kSar[idc][0];
            fmt_.sar_h = kSar[idc][1];
        }
    }
    have_pps_ = false;
    next_ = kLostPicture;
    have_sps_ = !error_ && !nal_.lost() && nal_.over() < 5 && w <= 256 && h <= 256 &&
                (crop[0] + crop[1]) * 2 < w * 16 && (crop[2] + crop[3]) * step_y < h * 16 && frame_bits_ <= 16 &&
                poc_bits_ <= 16;
    if (!have_sps_) return;
    w_ = static_cast<uint16_t>(w);
    h_ = static_cast<uint16_t>(h);
    fmt_.width = static_cast<uint16_t>(w * 16 - (crop[0] + crop[1]) * 2);
    fmt_.height = static_cast<uint16_t>(h * 16 - (crop[2] + crop[3]) * step_y);
}

void Decoder::pps() {
    if (!have_sps_) return;
    pps_id_ = static_cast<uint8_t>(ue());
    if (ue() != sps_id_) return;
    cabac_ = bits(1);
    bottom_poc_ = bits(1);
    const bool groups = ue() != 0;
    ue();
    ue();
    bits(3);
    qp_init_ = static_cast<int8_t>(26 + se());
    se();
    qp_off_[0] = qp_off_[1] = static_cast<int8_t>(se());
    deblock_ctl_ = bits(1);
    bits(1);
    redundant_ = bits(1);
    transform8_ = false;
    std::memcpy(w4_, sps4_, sizeof(w4_));
    std::memcpy(w8_, sps8_, sizeof(w8_));
    if (more()) {
        transform8_ = bits(1);
        lists(bits(1), transform8_, sps_lists_ ? sps4_[0] : kDefault4, sps_lists_ ? sps8_ : kDefault8);
        qp_off_[1] = static_cast<int8_t>(se());
    }
    have_pps_ = !error_ && !groups && !nal_.lost() && nal_.over() < 5;
}

void Decoder::nal() {
    nal_.hunt();
    const uint32_t header = nal_.byte();
    const uint32_t type = header & 31;
    error_ = false;
    if (type != 1 && type != 5 && type != 7 && type != 8) return;
    start_bits();
    if (type == 7)
        sps();
    else if (type == 8)
        pps();
    else
        slice(header);
}

/* ---- slices ---- */

void Decoder::slice(uint32_t header) {
    const bool idr = (header & 31) == 5;
    first_ = ue();
    if (ue() % 5 != 2) {
        ++stats_.others;
        return;
    }
    if (ue() != pps_id_ || !have_sps_ || !have_pps_ || error_) return;
    stats_.trouble = unsupported_ ? Trouble::kFormat : w_ > kMaxWidth ? Trouble::kTooBig : Trouble::kNone;
    if (stats_.trouble != Trouble::kNone) return;
    uint32_t id[3] = {bits(frame_bits_), 0, 0};
    if (mbaff_ || (!frame_only_ && bits(1))) {
        stats_.trouble = Trouble::kInterlaced;
        return;
    }
    if (idr) id[1] = ue() + 1;
    if (poc_type_ == 0) {
        id[2] = bits(poc_bits_);
        if (bottom_poc_) se();
    } else if (poc_type_ == 1 && !delta_zero_) {
        se();
        if (bottom_poc_) se();
    }
    if (redundant_ && ue()) return;
    if (header & 0x60) {
        if (idr) {
            bits(2);
        } else if (bits(1)) {
            for (uint32_t op; (op = ue()) != 0 && !error_;) {
                ue();
                if (op == 3) ue();
            }
        }
    }
    qp_ = qp_init_ + se();
    if (deblock_ctl_ && ue() != 1) {
        se();
        se();
    }
    if (error_ || first_ >= static_cast<uint32_t>(w_ * h_) || qp_ < 0 || qp_ > 51) return;
    if (first_ == 0) {
        next_ = 0;
        std::memcpy(picture_id_, id, sizeof(id));
        if (!out_.begin(out_.ctx, fmt_)) return;
    } else if (first_ != next_ || std::memcmp(picture_id_, id, sizeof(id)) != 0) {
        next_ = kLostPicture;  // a slice before this one is missing
    }

    if (cabac_) start_cabac(qp_);
    dqp_last_ = false;
    mb_ = first_;
    mx_ = mb_ % w_;
    my_ = mb_ / w_;
    bool whole = false;
    const uint32_t total = static_cast<uint32_t>(w_ * h_);
    while (mb_ < total) {
        if (!macroblock() || nal_.over() > 6) break;
        const Macroblock m = {static_cast<uint16_t>(mx_), static_cast<uint16_t>(my_), y_ + kS + 4, c_[0] + kS + 4, c_[1] + kS + 4};
        out_.block(out_.ctx, m);
        ++mb_;
        if (++mx_ == w_) {
            mx_ = 0;
            ++my_;
        }
        if (cabac_ ? terminate() : !more()) {
            whole = !nal_.lost();
            break;
        }
    }
    out_.end(out_.ctx, mb_, whole);
    if (!whole)
        next_ = kLostPicture;
    else if (next_ != kLostPicture)
        next_ = mb_;
    if (!whole || (mb_ == total && next_ != total))
        ++stats_.broken;
    else if (mb_ == total)
        ++stats_.pictures;
}

/* Coefficient count of the 4x4 block next to this one: left and above, for its code or context.
 * sum: CAVLC's average. Otherwise bit 0 is left, bit 1 above. */
uint32_t Decoder::block_context(uint32_t plane, uint32_t bx, uint32_t by, bool sum) const {
    const uint32_t base = plane ? 2 + 2 * plane : 0;
    uint32_t a = 1, b = 1;
    const bool left = bx || left_ok_, up = by || top_ok_;
    if (bx)
        a = nz_[plane][4 * by + bx - 1];
    else if (left_ok_)
        a = lft_.nz[base + by];
    if (by)
        b = nz_[plane][4 * by + bx - 4];
    else if (top_ok_)
        b = top_[mx_].nz[base + bx];
    if (!sum) return (a ? 1 : 0) + (b ? 2 : 0);
    if (left && up) return (a + b + 1) >> 1;
    return left ? a : up ? b : 0;
}

/* Levels go to co_[zigzag position], from + k * step, times nothing yet. */
uint32_t Decoder::levels_cavlc(int nc, uint32_t max, uint32_t from, uint32_t step) {
    const auto code = [this](const Vlc* v, uint32_t n) -> uint32_t {
        for (uint32_t i = 0; i < n; ++i, ++v)
            if (cache_ >> (32 - v->len) == v->code) {
                skip(v->len);
                return v->value;
            }
        error_ = true;
        return 0;
    };
    uint32_t token;
    if (nc < 0)
        token = code(kTokenDc, sizeof(kTokenDc) / sizeof(Vlc));
    else if (nc < 2)
        token = code(kToken0, sizeof(kToken0) / sizeof(Vlc));
    else if (nc < 4)
        token = code(kToken1, sizeof(kToken1) / sizeof(Vlc));
    else if (nc < 8)
        token = code(kToken2, sizeof(kToken2) / sizeof(Vlc));
    else {
        token = bits(6);
        token = token == 3 ? 0 : token + 4;
    }
    const uint32_t total = token >> 2, ones = token & 3;
    if (!total) return 0;
    if (total > max || ones > total) {
        error_ = true;
        return 0;
    }
    int32_t level[16];
    uint32_t suffix = total > 10 && ones < 3 ? 1 : 0;
    for (uint32_t i = 0; i < total; ++i) {
        if (i < ones) {
            level[i] = bits(1) ? -1 : 1;
            continue;
        }
        uint32_t prefix = 0;
        while (!peek(1)) {
            skip(1);
            if (++prefix > 20) {
                error_ = true;
                return 0;
            }
        }
        skip(1);
        uint32_t v = (prefix < 15 ? prefix : 15) << suffix;
        const uint32_t size = prefix >= 15 ? prefix - 3 : prefix == 14 && !suffix ? 4 : suffix;
        v += bits(size);
        if (prefix >= 15 && !suffix) v += 15;
        if (prefix >= 16) v += (1u << (prefix - 3)) - 4096;
        if (i == ones && ones < 3) v += 2;
        const int32_t l = v & 1 ? -static_cast<int32_t>(v + 1) / 2 : static_cast<int32_t>(v + 2) / 2;
        level[i] = l;
        if (!suffix) suffix = 1;
        if ((l < 0 ? -l : l) > (3 << (suffix - 1)) && suffix < 6) ++suffix;
    }
    uint32_t zeros = 0;
    if (total < max) {
        const uint32_t k = total - 1;
        zeros = nc < 0 ? code(kZerosDc + kZerosDcAt[k], kZerosDcAt[k + 1] - kZerosDcAt[k])
                       : code(kZeros + kZerosAt[k], kZerosAt[k + 1] - kZerosAt[k]);
    }
    if (zeros + total > max) {
        error_ = true;
        return 0;
    }
    uint32_t pos = zeros + total - 1;
    for (uint32_t i = 0; i < total; ++i) {
        co_[from + pos * step] = level[i];
        if (i + 1 == total) break;
        uint32_t run = 0;
        if (zeros) {
            const uint32_t k = (zeros < 7 ? zeros : 7) - 1;
            run = code(kRun + kRunAt[k], kRunAt[k + 1] - kRunAt[k]);
            if (run > zeros) {
                error_ = true;
                return 0;
            }
            zeros -= run;
        }
        pos -= run + 1;
    }
    return total;
}

uint32_t Decoder::levels_cabac(uint32_t cat, uint32_t ctx_cbf, uint32_t max, uint32_t from) {
    static constexpr uint8_t kSig[5] = {0, 15, 29, 44, 47}, kAbs[5] = {0, 10, 20, 30, 39};
    if (cat < 5 && !bin(ctx_[at60(85 + 4 * cat + ctx_cbf)])) return 0;
    uint8_t at[64];
    uint32_t n = 0, i = 0;
    if (cat == 5) {
        for (; i < 63; ++i)
            if (bin(ctx_[at399(402) + kSig8x8[i]])) {
                at[n++] = static_cast<uint8_t>(i);
                if (bin(ctx_[at399(417) + kLast8x8[i]])) break;
            }
    } else {
        uint8_t *sig = ctx_ + at60(105) + kSig[cat], *last = ctx_ + at60(166) + kSig[cat];
        for (; i + 1 < max; ++i) {
            const uint32_t c = cat == 3 && i > 2 ? 2 : i;
            if (bin(sig[c])) {
                at[n++] = static_cast<uint8_t>(i);
                if (bin(last[c])) break;
            }
        }
    }
    if (i + 1 == max) at[n++] = static_cast<uint8_t>(i);
    uint8_t* abs = ctx_ + (cat == 5 ? at399(426) : at60(227) + kAbs[cat]);
    uint32_t ones = 1, big = 0;
    const uint32_t most = cat == 3 ? 3 : 4;
    for (uint32_t k = n; k--;) {
        int32_t v = 1;
        if (bin(abs[big ? 0 : ones])) {
            uint8_t& c = abs[5 + big];
            v = 2;
            while (v < 15 && bin(c)) ++v;
            if (v == 15) {
                uint32_t e = 0;
                while (bypass()) {
                    v += 1 << e;
                    if (++e > 16) {
                        error_ = true;
                        return 0;
                    }
                }
                while (e--) v += static_cast<int32_t>(bypass() << e);
            }
            if (big < most) ++big;
        } else if (ones < 4) {
            ++ones;
        }
        co_[from + at[k]] = bypass() ? -v : v;
    }
    return n;
}

/* ---- transforms ---- */

void Decoder::add4(uint8_t* p, int32_t* c) {
    for (int i = 0; i < 4; ++i) {
        int32_t* r = c + 4 * i;
        const int32_t e = r[0] + r[2], f = r[0] - r[2], g = (r[1] >> 1) - r[3], h = r[1] + (r[3] >> 1);
        r[0] = e + h;
        r[1] = f + g;
        r[2] = f - g;
        r[3] = e - h;
    }
    for (int i = 0; i < 4; ++i, ++c, ++p) {
        const int32_t e = c[0] + c[8] + 32, f = c[0] - c[8] + 32, g = (c[4] >> 1) - c[12], h = c[4] + (c[12] >> 1);
        p[0] = clip(p[0] + ((e + h) >> 6));
        p[kS] = clip(p[kS] + ((f + g) >> 6));
        p[2 * kS] = clip(p[2 * kS] + ((f - g) >> 6));
        p[3 * kS] = clip(p[3 * kS] + ((e - h) >> 6));
        c[0] = c[4] = c[8] = c[12] = 0;
    }
}

namespace {
/* One pass of 8.5.13, over samples s apart. */
inline void pass8(int32_t* c, uint32_t s) {
    const int32_t a0 = c[0] + c[4 * s], a2 = c[0] - c[4 * s], a4 = (c[2 * s] >> 1) - c[6 * s], a6 = c[2 * s] + (c[6 * s] >> 1);
    const int32_t a1 = -c[3 * s] + c[5 * s] - c[7 * s] - (c[7 * s] >> 1);
    const int32_t a3 = c[s] + c[7 * s] - c[3 * s] - (c[3 * s] >> 1);
    const int32_t a5 = -c[s] + c[7 * s] + c[5 * s] + (c[5 * s] >> 1);
    const int32_t a7 = c[3 * s] + c[5 * s] + c[s] + (c[s] >> 1);
    const int32_t b0 = a0 + a6, b2 = a2 + a4, b4 = a2 - a4, b6 = a0 - a6;
    const int32_t b1 = a1 + (a7 >> 2), b7 = a7 - (a1 >> 2), b3 = a3 + (a5 >> 2), b5 = (a3 >> 2) - a5;
    c[0] = b0 + b7;
    c[7 * s] = b0 - b7;
    c[s] = b2 + b5;
    c[6 * s] = b2 - b5;
    c[2 * s] = b4 + b3;
    c[5 * s] = b4 - b3;
    c[3 * s] = b6 + b1;
    c[4 * s] = b6 - b1;
}
}  // namespace

void Decoder::add8(uint8_t* p, int32_t* c) {
    for (uint32_t i = 0; i < 8; ++i) pass8(c + 8 * i, 1);
    for (uint32_t i = 0; i < 8; ++i) pass8(c + i, 8);
    for (uint32_t y = 0; y < 8; ++y, p += kS)
        for (uint32_t x = 0; x < 8; ++x, ++c) {
            p[x] = clip(p[x] + ((*c + 32) >> 6));
            *c = 0;
        }
}

/* ---- prediction ---- */

void Decoder::predict4(uint8_t* p, uint32_t mode, bool left, bool top, bool right) {
    /* e: left column from the bottom up, corner, top row and its extension */
    int32_t e[13];
    for (int i = 0; i < 4; ++i) e[i] = p[static_cast<int>(kS) * (3 - i) - 1];
    e[4] = p[-static_cast<int>(kS) - 1];
    const uint8_t* t = p - kS;
    for (int i = 0; i < 4; ++i) {
        e[5 + i] = t[i];
        e[9 + i] = right ? t[4 + i] : t[3];
    }
    const int32_t* c = e + 4;  // c[0] the corner, c[1..8] above, c[-1..-4] left
    const auto f3 = [](int32_t a, int32_t b, int32_t d) { return static_cast<uint8_t>((a + 2 * b + d + 2) >> 2); };
    const auto f2 = [](int32_t a, int32_t b) { return static_cast<uint8_t>((a + b + 1) >> 1); };
    for (int y = 0; y < 4; ++y, p += kS)
        for (int x = 0; x < 4; ++x) {
            uint8_t v = 0;
            switch (mode) {
                case 0: v = static_cast<uint8_t>(c[1 + x]); break;
                case 1: v = static_cast<uint8_t>(c[-1 - y]); break;
                case 2: {
                    int32_t s = 0;
                    if (top) s += c[1] + c[2] + c[3] + c[4];
                    if (left) s += c[-1] + c[-2] + c[-3] + c[-4];
                    v = static_cast<uint8_t>(top && left ? (s + 4) >> 3 : top || left ? (s + 2) >> 2 : 128);
                    break;
                }
                case 3: {
                    const int i = 1 + x + y;
                    v = i == 7 ? f3(c[7], c[8], c[8]) : f3(c[i], c[i + 1], c[i + 2]);
                    break;
                }
                case 4: v = f3(c[x - y - 1], c[x - y], c[x - y + 1]); break;
                case 5: {
                    const int z = 2 * x - y, i = x - (y >> 1);
                    if (z >= 0) v = z & 1 ? f3(c[i - 1], c[i], c[i + 1]) : f2(c[i], c[i + 1]);
                    else if (z == -1) v = f3(c[-1], c[0], c[1]);
                    else v = f3(c[-y], c[1 - y], c[2 - y]);
                    break;
                }
                case 6: {
                    const int z = 2 * y - x, i = y - (x >> 1);
                    if (z >= 0) v = z & 1 ? f3(c[1 - i], c[-i], c[-i - 1]) : f2(c[-i], c[-i - 1]);
                    else if (z == -1) v = f3(c[-1], c[0], c[1]);
                    else v = f3(c[x], c[x - 1], c[x - 2]);
                    break;
                }
                case 7: {
                    const int i = 1 + x + (y >> 1);
                    v = y & 1 ? f3(c[i], c[i + 1], c[i + 2]) : f2(c[i], c[i + 1]);
                    break;
                }
                default: {
                    const int z = x + 2 * y, i = -1 - y - (x >> 1);
                    if (z > 5) v = static_cast<uint8_t>(c[-4]);
                    else if (z == 5) v = f3(c[-3], c[-4], c[-4]);
                    else v = z & 1 ? f3(c[i], c[i - 1], c[i - 2]) : f2(c[i], c[i - 1]);
                }
            }
            p[x] = v;
        }
}

void Decoder::predict8(uint8_t* p, uint32_t mode, bool left, bool top, bool corner, bool right) {
    int32_t e[25], r[25];
    const uint8_t* t = p - kS;
    for (int i = 0; i < 8; ++i) {
        r[i] = p[static_cast<int>(kS) * (7 - i) - 1];
        r[9 + i] = t[i];
        r[17 + i] = right ? t[8 + i] : t[7];
    }
    r[8] = t[-1];
    /* 8.3.2.2.1: the neighbours are smoothed first */
    const auto f3 = [](int32_t a, int32_t b, int32_t d) { return (a + 2 * b + d + 2) >> 2; };
    for (int i = 1; i < 24; ++i) e[i] = f3(r[i - 1], r[i], r[i + 1]);
    e[0] = (r[1] + 3 * r[0] + 2) >> 2;
    e[24] = (r[23] + 3 * r[24] + 2) >> 2;
    if (!corner) {
        e[9] = (3 * r[9] + r[10] + 2) >> 2;
        e[7] = (3 * r[7] + r[6] + 2) >> 2;
    } else {
        if (!top) e[8] = (3 * r[8] + r[7] + 2) >> 2;
        if (!left) e[8] = (3 * r[8] + r[9] + 2) >> 2;
        if (!top && !left) e[8] = r[8];
    }
    const int32_t* c = e + 8;
    int32_t dc = 128;
    if (mode == 2) {
        int32_t s = 0;
        for (int i = 1; i <= 8; ++i) s += (top ? c[i] : 0) + (left ? c[-i] : 0);
        dc = top && left ? (s + 8) >> 4 : top || left ? (s + 4) >> 3 : 128;
    }
    const auto f2 = [](int32_t a, int32_t b) { return (a + b + 1) >> 1; };
    for (int y = 0; y < 8; ++y, p += kS)
        for (int x = 0; x < 8; ++x) {
            int32_t v = dc;
            switch (mode) {
                case 0: v = c[1 + x]; break;
                case 1: v = c[-1 - y]; break;
                case 2: break;
                case 3: {
                    const int i = 1 + x + y;
                    v = i == 15 ? f3(c[15], c[16], c[16]) : f3(c[i], c[i + 1], c[i + 2]);
                    break;
                }
                case 4: v = f3(c[x - y - 1], c[x - y], c[x - y + 1]); break;
                case 5: {
                    const int z = 2 * x - y, i = x - (y >> 1);
                    if (z >= 0) v = z & 1 ? f3(c[i - 1], c[i], c[i + 1]) : f2(c[i], c[i + 1]);
                    else if (z == -1) v = f3(c[-1], c[0], c[1]);
                    else v = f3(c[2 * x - y], c[2 * x - y + 1], c[2 * x - y + 2]);
                    break;
                }
                case 6: {
                    const int z = 2 * y - x, i = y - (x >> 1);
                    if (z >= 0) v = z & 1 ? f3(c[1 - i], c[-i], c[-i - 1]) : f2(c[-i], c[-i - 1]);
                    else if (z == -1) v = f3(c[-1], c[0], c[1]);
                    else v = f3(c[x - 2 * y], c[x - 2 * y - 1], c[x - 2 * y - 2]);
                    break;
                }
                case 7: {
                    const int i = 1 + x + (y >> 1);
                    v = y & 1 ? f3(c[i], c[i + 1], c[i + 2]) : f2(c[i], c[i + 1]);
                    break;
                }
                default: {
                    const int z = x + 2 * y, i = -1 - y - (x >> 1);
                    if (z > 13) v = c[-8];
                    else if (z == 13) v = f3(c[-7], c[-8], c[-8]);
                    else v = z & 1 ? f3(c[i], c[i - 1], c[i - 2]) : f2(c[i], c[i - 1]);
                }
            }
            p[x] = static_cast<uint8_t>(v);
        }
}

namespace {
/* Plane prediction of an n x n block (8.3.3.4, 8.3.4.4). */
void plane(uint8_t* p, int n) {
    const int s = static_cast<int>(kS), half = n / 2;
    int h = 0, v = 0;
    for (int i = 1; i <= half; ++i) {
        h += i * (p[half - 1 + i - s] - p[half - 1 - i - s]);
        v += i * (p[(half - 1 + i) * s - 1] - p[(half - 1 - i) * s - 1]);
    }
    const int b = n == 16 ? (5 * h + 32) >> 6 : (34 * h + 32) >> 6, c = n == 16 ? (5 * v + 32) >> 6 : (34 * v + 32) >> 6;
    const int a = 16 * (p[(n - 1) * s - 1] + p[n - 1 - s]);
    for (int y = 0; y < n; ++y)
        for (int x = 0; x < n; ++x) p[y * s + x] = clip((a + b * (x - half + 1) + c * (y - half + 1) + 16) >> 5);
}
void flat(uint8_t* p, int n, int v) {
    for (int y = 0; y < n; ++y, p += kS) std::memset(p, v, static_cast<size_t>(n));
}
void copy_down(uint8_t* p, int n) {
    for (int y = 0; y < n; ++y) std::memcpy(p + y * static_cast<int>(kS), p - kS, static_cast<size_t>(n));
}
void copy_right(uint8_t* p, int n) {
    for (int y = 0; y < n; ++y, p += kS) std::memset(p, p[-1], static_cast<size_t>(n));
}
}  // namespace

void Decoder::intra16(uint32_t mode) {
    uint8_t* p = y_ + kS + 4;
    if ((mode == 0 && !top_ok_) || (mode == 1 && !left_ok_) || (mode == 3 && !corner_ok_)) {
        error_ = true;
        return;
    }
    if (mode == 0) return copy_down(p, 16);
    if (mode == 1) return copy_right(p, 16);
    if (mode == 3) return plane(p, 16);
    int s = 0;
    for (int i = 0; i < 16; ++i) s += (top_ok_ ? p[i - static_cast<int>(kS)] : 0) + (left_ok_ ? p[i * static_cast<int>(kS) - 1] : 0);
    flat(p, 16, top_ok_ && left_ok_ ? (s + 16) >> 5 : top_ok_ || left_ok_ ? (s + 8) >> 4 : 128);
}

void Decoder::chroma(uint32_t mode) {
    if ((mode == 2 && !top_ok_) || (mode == 1 && !left_ok_) || (mode == 3 && !corner_ok_)) {
        error_ = true;
        return;
    }
    for (auto& c : c_) {
        uint8_t* p = c + kS + 4;
        if (mode == 1) {
            copy_right(p, 8);
        } else if (mode == 2) {
            copy_down(p, 8);
        } else if (mode == 3) {
            plane(p, 8);
        } else {
            int v[4];
            for (int b = 0; b < 4; ++b) {
                const int x = 4 * (b & 1), y = 4 * (b >> 1);
                int t = 0, l = 0;
                for (int i = 0; i < 4; ++i) {
                    t += p[x + i - static_cast<int>(kS)];
                    l += p[(y + i) * static_cast<int>(kS) - 1];
                }
                /* the two off the diagonal look one way first */
                const bool ut = top_ok_ && (b != 2 || !left_ok_), ul = left_ok_ && (b != 1 || !top_ok_);
                v[b] = ut && ul ? (t + l + 4) >> 3 : ut ? (t + 2) >> 2 : ul ? (l + 2) >> 2 : 128;
            }
            for (int b = 0; b < 4; ++b) flat(p + 4 * (b & 1) + 4 * (b >> 1) * static_cast<int>(kS), 4, v[b]);
        }
    }
}

/* ---- macroblock ---- */

void Decoder::pcm() {
    uint8_t* row[3] = {y_ + kS + 4, c_[0] + kS + 4, c_[1] + kS + 4};
    if (!cabac_ && (left_ & 7)) skip(static_cast<uint32_t>(left_ & 7));
    for (int i = 0; i < 3; ++i)
        for (int y = 0, n = i ? 8 : 16; y < n; ++y, row[i] += kS)
            for (int x = 0; x < n; ++x) {
                if (!cabac_) {
                    row[i][x] = static_cast<uint8_t>(bits(8));
                } else if (spare_ >= 8) {
                    spare_ -= 8;
                    row[i][x] = static_cast<uint8_t>(value_ >> (spare_ & ~7) );
                } else {
                    row[i][x] = static_cast<uint8_t>(nal_.byte());
                }
            }
    if (cabac_) {
        value_ = nal_.byte();
        value_ = value_ << 8 | nal_.byte();
        spare_ = 7;
        range_ = 510;
    }
}

void Decoder::residual_luma(uint32_t cbp, bool transform8) {
    const uint32_t per = static_cast<uint32_t>(qp_) / 6, rem = static_cast<uint32_t>(qp_) % 6;
    uint8_t* p = y_ + kS + 4;
    int32_t dc[16];
    const bool i16 = type_ == kI16;
    if (i16) {
        uint32_t n;
        if (cabac_) {
            const uint32_t a = !left_ok_ || lft_.type == kPcm || (lft_.flags & 4), b = !top_ok_ || top_[mx_].type == kPcm || (top_[mx_].flags & 4);
            n = levels_cabac(0, a + 2 * b, 16, 0);
        } else {
            n = levels_cavlc(static_cast<int>(block_context(0, 0, 0, true)), 16, 0, 1);
        }
        std::memset(dc, 0, sizeof(dc));
        if (n) {
            flags_ |= 4;
            int32_t m[16];
            for (int i = 0; i < 16; ++i) {
                m[kZigzag4[i]] = co_[i];
                co_[i] = 0;
            }
            for (int i = 0; i < 4; ++i) {
                int32_t* r = m + 4 * i;
                const int32_t a = r[0] + r[1], b = r[0] - r[1], c = r[2] + r[3], d = r[2] - r[3];
                r[0] = a + c;
                r[1] = a - c;
                r[2] = b - d;
                r[3] = b + d;
            }
            const int32_t scale = static_cast<int32_t>(w4_[0][0] * norm4(rem, 0) << per);
            for (int i = 0; i < 4; ++i) {
                int32_t* r = m + i;
                const int32_t a = r[0] + r[4], b = r[0] - r[4], c = r[8] + r[12], d = r[8] - r[12];
                dc[i] = ((a + c) * scale + 32) >> 6;
                dc[i + 4] = ((a - c) * scale + 32) >> 6;
                dc[i + 8] = ((b - d) * scale + 32) >> 6;
                dc[i + 12] = ((b + d) * scale + 32) >> 6;
            }
        }
    }
    for (uint32_t b8 = 0; b8 < 4 && !error_; ++b8) {
        const uint32_t x8 = (b8 & 1) * 2, y8 = b8 & 2;
        const bool coded = (cbp >> b8) & 1;
        if (transform8) {
            uint8_t* q = p + 4 * x8 + 4 * y8 * kS;
            const uint32_t m = modes_[4 * y8 + x8];
            const bool left = x8 || left_ok_, top = y8 || top_ok_;
            const bool corner = b8 == 0 ? corner_ok_ : b8 == 1 ? top_ok_ : b8 == 2 ? left_ok_ : true;
            const bool right = b8 == 0 ? top_ok_ : b8 == 1 ? right_ok_ : b8 == 2;
            predict8(q, m, left, top, corner, right);
            if (!coded) continue;
            uint32_t n = 0;
            if (cabac_) {
                n = levels_cabac(5, 0, 64, 0);
                for (uint32_t i = 0; i < 4; ++i) nz_[0][4 * (y8 + i / 2) + x8 + (i & 1)] = 1;
            } else {
                for (uint32_t i = 0; i < 4; ++i) {
                    const uint32_t x = x8 + (i & 1), y = y8 + i / 2;
                    const uint32_t c = levels_cavlc(static_cast<int>(block_context(0, x, y, true)), 16, i, 4);
                    nz_[0][4 * y + x] = static_cast<uint8_t>(c);
                    n += c;
                }
            }
            if (!n || error_) continue;
            int32_t t[64];
            for (uint32_t i = 0; i < 64; ++i) {
                const uint32_t z = kZigzag8[i];
                t[z] = co_[i] ? static_cast<int32_t>(static_cast<uint32_t>(co_[i]) * (w8_[i] * norm8(rem, z) << per) + 32) >> 6 : 0;
                co_[i] = 0;
            }
            add8(q, t);
            continue;
        }
        for (uint32_t i = 0; i < 4; ++i) {
            const uint32_t b = 4 * b8 + i, x = kBlockX[b], y = kBlockY[b];
            uint8_t* q = p + 4 * x + 4 * y * kS;
            if (!i16) {
                const bool right = (0x5744u >> b) & 1 ? true : b == 5 ? right_ok_ : b == 0 || b == 1 || b == 4 ? top_ok_ : false;
                predict4(q, modes_[4 * y + x], x || left_ok_, y || top_ok_, right);
            }
            uint32_t n = 0;
            const uint32_t from = i16 ? 1 : 0;
            if (coded) {
                n = cabac_ ? levels_cabac(i16 ? 1 : 2, block_context(0, x, y, false), 16 - from, from)
                           : levels_cavlc(static_cast<int>(block_context(0, x, y, true)), 16 - from, from, 1);
                nz_[0][4 * y + x] = static_cast<uint8_t>(n);
                if (error_) return;
            }
            const int32_t d = i16 ? dc[4 * y + x] : 0;
            if (!n && !d) continue;
            int32_t t[16] = {};
            if (n)
                for (uint32_t k = from; k < 16; ++k)
                    if (co_[k]) {
                        const uint32_t z = kZigzag4[k];
                        t[z] = static_cast<int32_t>(static_cast<uint32_t>(co_[k]) * (w4_[0][k] * norm4(rem, z) << per) + 8) >> 4;
                        co_[k] = 0;
                    }
            if (i16) t[0] = d;
            add4(q, t);
        }
    }
}

bool Decoder::macroblock() {
    left_ok_ = mx_ && mb_ > first_;
    top_ok_ = mb_ >= first_ + w_;
    right_ok_ = mb_ + 1 >= first_ + w_ && my_ && mx_ + 1u < w_;
    corner_ok_ = mx_ && mb_ >= first_ + w_ + 1;
    Info& up = top_[mx_];

    /* neighbouring samples */
    for (uint32_t i = 0; i < 3; ++i) {
        const uint32_t n = i ? 8 : 16;
        uint8_t* a = i ? c_[i - 1] : y_;
        for (uint32_t y = 1; y <= n; ++y) a[y * kS + 3] = a[y * kS + 3 + n];
        a[3] = corner_[i];
        const uint8_t* r = row_[i] + mx_ * n;
        std::memcpy(a + 4, r, n + (!i && right_ok_ ? 8 : 0));
        corner_[i] = r[n - 1];
    }

    const auto ctx = [this](uint32_t i) -> uint8_t& { return ctx_[i < 11 ? i : at60(i)]; };
    uint32_t mode16 = 0;
    cbp_ = 0;
    flags_ = 0;
    std::memset(nz_, 0, sizeof(nz_));
    if (cabac_) {
        const uint32_t c = (left_ok_ && lft_.type > kI8) + (top_ok_ && up.type > kI8);
        if (!bin(ctx_[3 + c])) {
            type_ = kI4;
        } else if (terminate()) {
            type_ = kPcm;
        } else {
            type_ = kI16;
            cbp_ = bin(ctx_[6]) ? 15 : 0;
            if (bin(ctx_[7])) cbp_ |= bin(ctx_[8]) ? 32 : 16;
            mode16 = bin(ctx_[9]) << 1;
            mode16 |= bin(ctx_[10]);
        }
    } else {
        const uint32_t t = ue();
        if (t > 25) return false;
        type_ = t == 0 ? kI4 : t == 25 ? kPcm : kI16;
        if (type_ == kI16) {
            mode16 = (t - 1) & 3;
            cbp_ = static_cast<uint8_t>((t > 12 ? 15 : 0) | ((t - 1) / 4 % 3) << 4);
        }
    }

    if (type_ == kPcm) {
        pcm();
        cbp_ = 0x2f;
        flags_ = 4 | 8 | 16;
        std::memset(nz_, 16, sizeof(nz_));
        std::memset(modes_, 2, sizeof(modes_));
        dqp_last_ = false;
    } else {
        bool t8 = false;
        if (type_ == kI4) {
            if (transform8_)
                t8 = cabac_ ? bin(ctx_[at399(399) + (left_ok_ && (lft_.flags & 2)) + (top_ok_ && (up.flags & 2))]) : bits(1);
            if (t8) {
                type_ = kI8;
                flags_ |= 2;
            }
            for (uint32_t b = 0; b < 16; b += t8 ? 4 : 1) {
                const uint32_t x = kBlockX[b], y = kBlockY[b];
                uint32_t a = 2, t = 2;
                if ((x || left_ok_) && (y || top_ok_)) {
                    a = x ? modes_[4 * y + x - 1] : lft_.mode[y];
                    t = y ? modes_[4 * y + x - 4] : up.mode[x];
                }
                uint32_t m = a < t ? a : t;
                if (!(cabac_ ? bin(ctx(68)) : bits(1))) {
                    uint32_t r;
                    if (cabac_) {
                        r = bin(ctx(69));
                        r |= bin(ctx(69)) << 1;
                        r |= bin(ctx(69)) << 2;
                    } else {
                        r = bits(3);
                    }
                    m = r + (r >= m);
                }
                /* what the mode looks at has to be there: a damaged stream says otherwise */
                const bool l = x || left_ok_, u = y || top_ok_;
                if (((m == 0 || m == 3 || m == 7) && !u) || ((m == 1 || m == 8) && !l) || (m >= 4 && m <= 6 && !(l && u))) return false;
                modes_[4 * y + x] = static_cast<uint8_t>(m);
                if (t8) modes_[4 * y + x + 1] = modes_[4 * y + x + 4] = modes_[4 * y + x + 5] = static_cast<uint8_t>(m);
            }
        } else {
            std::memset(modes_, 2, sizeof(modes_));
        }
        if (cabac_) {
            chroma_mode_ = 0;
            if (bin(ctx(64 + (left_ok_ && (lft_.flags & 1)) + (top_ok_ && (up.flags & 1))))) {
                chroma_mode_ = 1;
                while (chroma_mode_ < 3 && bin(ctx(67))) ++chroma_mode_;
            }
        } else {
            const uint32_t m = ue();
            if (m > 3) return false;
            chroma_mode_ = static_cast<uint8_t>(m);
        }
        if (chroma_mode_) flags_ |= 1;
        if (type_ != kI16) {
            if (cabac_) {
                const uint32_t l = left_ok_ ? lft_.cbp : 0x0f, u = top_ok_ ? up.cbp : 0x0f;
                uint32_t c = 0;
                c |= bin(ctx(73 + !(l & 2) + 2 * !(u & 4)));
                c |= bin(ctx(73 + !(c & 1) + 2 * !(u & 8))) << 1;
                c |= bin(ctx(73 + !(l & 8) + 2 * !(c & 1))) << 2;
                c |= bin(ctx(73 + !(c & 4) + 2 * !(c & 2))) << 3;
                if (bin(ctx(77 + !!(l & 0x30) + 2 * !!(u & 0x30)))) c |= bin(ctx(81 + !!(l & 0x20) + 2 * !!(u & 0x20))) ? 32 : 16;
                cbp_ = static_cast<uint8_t>(c);
            } else {
                const uint32_t c = ue();
                if (c > 47) return false;
                cbp_ = kIntraCbp[c];
            }
        }
        if (cbp_ || type_ == kI16) {
            int32_t d = 0;
            if (cabac_) {
                uint32_t c = dqp_last_, n = 0;
                while (bin(ctx(60 + c))) {
                    c = n ? 3 : 2;
                    if (++n > 104) return false;
                }
                d = n & 1 ? static_cast<int32_t>(n + 1) / 2 : -static_cast<int32_t>(n / 2);
            } else {
                d = se();
            }
            dqp_last_ = d != 0;
            if (d < -26 || d > 25) return false;
            qp_ = (qp_ + d + 52) % 52;
        } else {
            dqp_last_ = false;
        }

        if (type_ == kI16) intra16(mode16);
        if (error_) return false;
        residual_luma(cbp_, t8);
        chroma(chroma_mode_);
        if (error_) return false;
        if (cbp_ & 0x30) {
            int32_t dc[2][4];
            for (uint32_t i = 0; i < 2; ++i) {
                uint32_t n;
                if (cabac_) {
                    const uint32_t f = 8u << i;
                    const uint32_t a = !left_ok_ || (lft_.flags & f), b = !top_ok_ || (up.flags & f);
                    n = levels_cabac(3, a + 2 * b, 4, 0);
                    if (n) flags_ |= static_cast<uint8_t>(f);
                } else {
                    levels_cavlc(-1, 4, 0, 1);
                }
                const int32_t a = co_[0] + co_[1], b = co_[0] - co_[1], c = co_[2] + co_[3], d = co_[2] - co_[3];
                dc[i][0] = a + c;
                dc[i][1] = b + d;
                dc[i][2] = a - c;
                dc[i][3] = b - d;
                co_[0] = co_[1] = co_[2] = co_[3] = 0;
            }
            for (uint32_t i = 0; i < 2; ++i) {
                int q = qp_ + qp_off_[i];
                q = q < 0 ? 0 : q > 51 ? 51 : q;
                if (q >= 30) q = kChromaQp[q - 30];
                const uint32_t per = static_cast<uint32_t>(q) / 6, rem = static_cast<uint32_t>(q) % 6;
                const uint8_t* w = w4_[1 + i];
                for (uint32_t b = 0; b < 4; ++b) {
                    const uint32_t x = b & 1, y = b >> 1;
                    uint32_t n = 0;
                    if (cbp_ & 0x20) {
                        n = cabac_ ? levels_cabac(4, block_context(1 + i, x, y, false), 15, 1)
                                   : levels_cavlc(static_cast<int>(block_context(1 + i, x, y, true)), 15, 1, 1);
                        nz_[1 + i][4 * y + x] = static_cast<uint8_t>(n);
                        if (error_) return false;
                    }
                    int32_t t[16] = {};
                    t[0] = (dc[i][b] * static_cast<int32_t>(w[0] * norm4(rem, 0) << per)) >> 5;
                    if (n)
                        for (uint32_t k = 1; k < 16; ++k)
                            if (co_[k]) {
                                const uint32_t z = kZigzag4[k];
                                t[z] = static_cast<int32_t>(static_cast<uint32_t>(co_[k]) * (w[k] * norm4(rem, z) << per) + 8) >> 4;
                                co_[k] = 0;
                            }
                    if (n || t[0]) add4(c_[i] + kS + 4 + 4 * x + 4 * y * kS, t);
                }
            }
        }
    }
    if (error_) {
        std::memset(co_, 0, sizeof(co_));
        return false;
    }

    /* what the next macroblocks will ask for */
    Info below;
    below.type = lft_.type = type_;
    below.cbp = lft_.cbp = cbp_;
    below.flags = lft_.flags = flags_;
    for (uint32_t i = 0; i < 4; ++i) {
        lft_.nz[i] = nz_[0][4 * i + 3];
        below.nz[i] = nz_[0][12 + i];
        lft_.nz[4 + i] = nz_[1 + i / 2][4 * (i & 1) + 1];
        below.nz[4 + i] = nz_[1 + i / 2][4 + (i & 1)];
        lft_.mode[i] = modes_[4 * i + 3];
        below.mode[i] = modes_[12 + i];
    }
    up = below;
    std::memcpy(row_[0] + mx_ * 16, y_ + 16 * kS + 4, 16);
    std::memcpy(row_[1] + mx_ * 8, c_[0] + 8 * kS + 4, 8);
    std::memcpy(row_[2] + mx_ * 8, c_[1] + 8 * kS + 4, 8);
    return true;
}

}  // namespace h264
