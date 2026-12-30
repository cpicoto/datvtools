// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

#ifndef __PROC_DVBT_RX_H__
#define __PROC_DVBT_RX_H__

#include <cstddef>

#include "baseband_processor.hpp"
#include "baseband_thread.hpp"
#include "dvbt/dvbt_rx.hpp"
#include "dvbt/front.hpp"
#include "dvbt_shared.hpp"
#include "rssi_thread.hpp"

/* Three threads: the radio's buffers are filtered as they come, a worker below decodes, and
 * whatever time that leaves goes to still pictures. */
class DvbtRxProcessor : public BasebandProcessor {
   public:
    static void* operator new(size_t size);
    static void operator delete(void* p) noexcept;

    DvbtRxProcessor();
    ~DvbtRxProcessor();
    DvbtRxProcessor(const DvbtRxProcessor&) = delete;
    DvbtRxProcessor& operator=(const DvbtRxProcessor&) = delete;

    void execute(const buffer_c8_t& buffer) override;

    void decode_loop();
    void picture_loop();

   private:
    void report();

    dvbt::Receiver receiver_;
    dvbt::Front front_;
    dvbt::Shared shared_;
    dvbt::Picture* picture_;
    uint32_t applied_;
    uint32_t samples_, report_every_;
    BinarySemaphore more_;
    Thread* decode_thread_;
    Thread* picture_thread_;

    /* Last, and started from the constructor's body: see proc_dab.hpp. */
    BasebandThread baseband_thread{1170000, this, baseband::Direction::Receive, /*auto_start*/ false};
    RSSIThread rssi_thread{/*auto_start*/ false};
};

#endif /*__PROC_DVBT_RX_H__*/
