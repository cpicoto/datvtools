// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

/* The I slices of an H.264 stream (ITU-T H.264, progressive 4:2:0 8-bit, CAVLC or CABAC, 4x4 and
 * 8x8 transforms), a macroblock at a time, in about 10 KB. It keeps no picture: an I slice only
 * needs the row of samples above it, so the caller gets each macroblock and shows it. Everything
 * else is skipped. No deblocking: intra prediction does not see it, and a small screen hides it. */
#pragma once

#include <cstddef>
#include <cstdint>

namespace h264 {

/* Where the byte stream comes from. Returns the next piece and its size, waiting for it if it
 * has to, or nullptr where data was lost. `quit` ends the wait for good. */
struct Input {
    const uint8_t* (*next)(void* ctx, size_t& n);
    void* ctx;
    volatile bool quit;
};

struct Format {
    uint16_t width, height;  // after cropping
    uint16_t sar_w, sar_h;   // shape of a sample
};

struct Macroblock {
    uint16_t x, y;                  // in macroblocks
    const uint8_t* luma;            // 16x16, kStride to a row
    const uint8_t *cb, *cr;         // 8x8, kStride to a row
};

struct Output {
    /* First macroblock of a picture. False to skip it. */
    bool (*begin)(void* ctx, const Format& f);
    void (*block)(void* ctx, const Macroblock& mb);
    /* The slice ended after the macroblock with this number, or was cut there. Not the end of the
     * picture unless that was the last one; Stats::pictures says whether all of it arrived. */
    void (*end)(void* ctx, uint32_t blocks, bool whole);
    void* ctx;
};

enum class Trouble : uint8_t { kNone, kTooBig, kInterlaced, kFormat };

struct Stats {
    uint32_t pictures;    // I pictures that came out whole
    uint32_t broken;      // I pictures cut short by loss or by an error
    uint32_t others;      // slices that are not I: P and B pictures
    Trouble trouble;      // why nothing is shown
};

/* Bytes of the current NAL unit, without emulation prevention. */
class NalBytes {
   public:
    void init(Input* in) { *this = {}; in_ = in; ended_ = true; }
    /* To the first byte of the next NAL unit. */
    void hunt();
    uint32_t byte();
    bool ended() const { return ended_; }
    bool lost() const { return lost_; }
    uint32_t over() const { return over_; }

   private:
    uint32_t raw();
    Input* in_;
    const uint8_t *p_, *end_;
    uint32_t zeros_, over_;
    bool ended_, lost_, start_;
};

class Decoder {
   public:
    static constexpr uint32_t kStride = 32;
    static constexpr uint32_t kLostPicture = 0xFFFFFFFF;
    static constexpr uint32_t kMaxWidth = 120;  // macroblocks: 1920 samples

    void init(Input* in, const Output& out);
    /* One NAL unit, whatever it is. */
    void nal();
    const Stats& stats() const { return stats_; }

   private:
    enum Type : uint8_t { kNone, kI4, kI8, kI16, kPcm };
    /* What the neighbours below and to the right need of a macroblock. */
    struct Info {
        Type type;
        uint8_t cbp;       // luma 0 to 3, chroma 4 and 5
        uint8_t flags;     // 1 chroma mode not DC, 2 8x8 transform, 4 8 16 DC coefficients
        uint8_t nz[8];     // coefficients of luma 0 to 3, cb 4 and 5, cr 6 and 7
        uint8_t mode[4];
    };

    /* bits */
    void fill();
    uint32_t peek(uint32_t n) { return cache_ >> (32 - n); }
    void skip(uint32_t n) { cache_ <<= n; left_ -= static_cast<int32_t>(n); if (left_ <= 24) fill(); }
    uint32_t bits(uint32_t n) { if (!n) return 0; const uint32_t v = peek(n); skip(n); return v; }
    uint32_t ue();
    int32_t se();
    bool more();
    void start_bits();

    /* arithmetic decoder */
    void start_cabac(int qp);
    uint32_t bin(uint8_t& ctx);
    uint32_t bypass();
    uint32_t terminate();
    void more_value();

    void sps();
    void pps();
    void lists(bool present, bool with8, const uint8_t* fall4, const uint8_t* fall8);
    void list(uint8_t* to, uint32_t n, const uint8_t* standard, const uint8_t* fall);
    void slice(uint32_t header);
    bool macroblock();
    void pcm();
    void intra4(bool transform8);
    void intra16(uint32_t mode);
    void chroma(uint32_t mode);
    void predict4(uint8_t* p, uint32_t mode, bool left, bool top, bool right);
    void predict8(uint8_t* p, uint32_t mode, bool left, bool top, bool corner, bool right);
    uint32_t levels_cavlc(int nc, uint32_t max, uint32_t from, uint32_t step);
    uint32_t levels_cabac(uint32_t cat, uint32_t ctx_cbf, uint32_t max, uint32_t from);
    uint32_t block_context(uint32_t plane, uint32_t bx, uint32_t by, bool sum) const;
    void residual_luma(uint32_t cbp, bool transform8);
    void add4(uint8_t* p, int32_t* c);
    void add8(uint8_t* p, int32_t* c);

    NalBytes nal_;
    Output out_;
    Stats stats_;

    uint32_t cache_;
    int32_t left_;
    uint32_t range_, value_;
    int32_t spare_;
    uint8_t ctx_[264];

    /* SPS and PPS: the last ones seen */
    bool have_sps_, have_pps_, cabac_, transform8_, frame_only_, deblock_ctl_, redundant_, bottom_poc_,
        delta_zero_, unsupported_, mbaff_;
    uint8_t profile_, frame_bits_, poc_type_, poc_bits_, pps_id_, sps_id_;
    int8_t qp_init_, qp_off_[2];
    uint16_t w_, h_;
    Format fmt_;
    uint8_t sps4_[3][16], sps8_[64], w4_[3][16], w8_[64];
    bool sps_lists_;

    /* slice */
    uint32_t next_;            // macroblock that continues the picture, kLostPicture if one is missing
    uint32_t picture_id_[3];   // frame number, IDR number and order count of the picture
    uint32_t first_, mb_, mx_, my_;
    int qp_;
    bool dqp_last_, error_, left_ok_, top_ok_, right_ok_, corner_ok_;
    Type type_;
    uint8_t cbp_, flags_, chroma_mode_;
    uint8_t modes_[16];
    uint8_t nz_[3][16];  // raster, chroma in the first two of each of two rows
    Info lft_;
    Info top_[kMaxWidth];
    uint8_t row_[3][kMaxWidth * 16];  // the samples above; chroma uses half
    uint8_t corner_[3];

    /* Samples with their left column and top row: y_[kStride * (y + 1) + x + 4]. */
    alignas(4) uint8_t y_[kStride * 17];
    alignas(4) uint8_t c_[2][kStride * 9];
    alignas(4) int32_t co_[64];
};

}  // namespace h264
