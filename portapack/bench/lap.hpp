// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <cstdint>
uint32_t now();
extern uint32_t g_lap[5], g_from;
#define DVBT_LAP(stage)                                  \
    do {                                                 \
        const uint32_t lap_t = now();                    \
        g_lap[stage] += (lap_t - g_from) & 0xFFFFFF;     \
        g_from = lap_t;                                  \
    } while (0)
