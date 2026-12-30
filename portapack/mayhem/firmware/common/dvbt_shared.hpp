// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

/* Between the DVB-T receiver on the M4 and its screen on the M0. It lies in the M4's memory; the
 * M0 learns where from DvbtRxMessage and must not look once the image is stopped. */
#ifndef __DVBT_SHARED_H__
#define __DVBT_SHARED_H__

#include <cstdint>

#include "dvbt/picture.hpp"

namespace dvbt {

struct Shared {
    /* Written by the M0: halvings of the radio's rate in the low byte. Any change starts over. */
    volatile uint32_t request;

    /* Written by the M4, ten times a second. */
    struct {
        uint8_t state, guard, modulation, rate;  // as in RxStatus
        int32_t offset_mhz;
        int32_t mer_db10;
        uint32_t good, bad, fixed;
        uint32_t overruns;  // times the decoder was too slow for the radio
        PictureStatus picture;
    } status;

    PacketRing packets;
    RowRing* rows;  // null if there was no memory for pictures
};

}  // namespace dvbt

#endif /*__DVBT_SHARED_H__*/
