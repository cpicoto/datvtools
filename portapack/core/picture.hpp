// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

/* From the received packets to still pictures on a 240-pixel-wide screen: finds the H.264 stream
 * in the transport stream, decodes its I pictures and shrinks them on the way to a few rows of
 * RGB565 that the other processor puts on the screen. It takes its packets from a ring that is
 * written without waiting for it, so a slow picture costs pictures, never reception. */
#pragma once

#include <cstddef>
#include <cstdint>

#include "h264.hpp"
#include "rings.hpp"

namespace dvbt {

struct PictureStatus {
    uint16_t width, height;    // of the video
    uint8_t shown_w, shown_h;  // on the screen
    uint8_t video;             // stream_type of the video, 0 if there is none
    h264::Trouble trouble;
    uint32_t pictures, broken, others;
    char service[21];
};

class Picture {
   public:
    /* wait: called when there is nothing to do; false to stop run_one() for good. */
    void init(const PacketRing* in, RowRing* out, bool (*wait)());
    void run_one() { decoder_.nal(); }
    bool stopped() const { return input_.quit; }
    /* The signal went away: forget the programme. Safe from another thread. */
    void forget() { forget_ = true; }
    const PictureStatus& status();

   private:
    const uint8_t* next(size_t& n);
    void section(const uint8_t* p, size_t n, uint32_t pid);
    bool begin(const h264::Format& f);
    void block(const h264::Macroblock& mb);
    bool band_whole() const;
    void publish();

    const PacketRing* in_;
    RowRing* rows_;
    bool (*wait_)();
    uint32_t at_;
    uint32_t pmt_, video_;
    uint8_t counter_;
    bool fresh_, held_;
    volatile bool forget_;
    size_t held_n_;
    const uint8_t* held_p_;
    uint8_t packet_[188];

    int32_t band_;  // macroblock row being filled, -1 for none; slices may share one
    uint32_t band_x_;  // macroblocks it has, from the left without a gap
    uint32_t band_y_, band_n_;
    uint32_t box_x_, box_y_, share_;
    h264::Input input_;
    h264::Format format_;
    PictureStatus st_;
    h264::Decoder decoder_;
};

}  // namespace dvbt
