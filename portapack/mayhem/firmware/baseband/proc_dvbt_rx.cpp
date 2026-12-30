// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

#include "proc_dvbt_rx.hpp"

#include <cstring>

#include "event_m4.hpp"
#include "memory_map.hpp"
#include "portapack_shared_memory.hpp"

/* Built as an external app, the application would lie behind this image, where the pictures go. */
#if !defined(FLASH_TIER) || FLASH_TIER < 2
#error "dvbt_rx has to be part of the firmware: build with FLASH_TIER 2 (BOARD=PRALINE)"
#endif

extern "C" uint8_t _textdata[], _data[], _edata[];

namespace {

WORKING_AREA(decode_wa, 1536);
WORKING_AREA(picture_wa, 2304);

volatile bool stopping = false;

/* The picture decoder and its rows lie behind this image in the memory for code, which the image
 * does not fill: the rest of the memory is spoken for. */
struct Pictures {
    dvbt::Picture decoder;
    dvbt::RowRing rows;
};
Pictures* pictures_place() {
    const auto& code = portapack::memory::map::m4_code;
    uint32_t at = code.base() + reinterpret_cast<uint32_t>(_textdata) + static_cast<uint32_t>(_edata - _data);
    at = (at + 15) & ~7u;
    return at + sizeof(Pictures) <= code.end() ? reinterpret_cast<Pictures*>(at) : nullptr;
}

}  // namespace

void* DvbtRxProcessor::operator new(size_t size) {
    void* const p = ::operator new(size);
    std::memset(p, 0, size);
    return p;
}

void DvbtRxProcessor::operator delete(void* p) noexcept {
    ::operator delete(p);
}

#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Weffc++"
/* operator new has cleared the members. */
DvbtRxProcessor::DvbtRxProcessor() {
    receiver_.init([](void* c, const uint8_t* p, bool bad) {
        if (!bad) static_cast<DvbtRxProcessor*>(c)->shared_.packets.put(p);
    },
                   this);
    report_every_ = 32768;
    chBSemInit(&more_, TRUE);
    decode_thread_ = chThdCreateStatic(
        decode_wa, sizeof(decode_wa), NORMALPRIO - 10, [](void* p) -> msg_t {
            static_cast<DvbtRxProcessor*>(p)->decode_loop();
            return 0;
        },
        this);
    if (Pictures* const p = pictures_place()) {
        std::memset(&p->rows, 0, sizeof(p->rows));
        picture_ = &p->decoder;
        shared_.rows = &p->rows;
        picture_->init(&shared_.packets, shared_.rows, []() {
            if (stopping) return false;
            chThdSleepMilliseconds(4);
            return true;
        });
        picture_thread_ = chThdCreateStatic(
            picture_wa, sizeof(picture_wa), NORMALPRIO - 20, [](void* p) -> msg_t {
                static_cast<DvbtRxProcessor*>(p)->picture_loop();
                return 0;
            },
            this);
    }
    baseband_thread.start();
    rssi_thread.start();
}
#pragma GCC diagnostic pop

DvbtRxProcessor::~DvbtRxProcessor() {
    stopping = true;
    chBSemSignal(&more_);
    chThdWait(decode_thread_);
    if (picture_) chThdWait(picture_thread_);
}

void DvbtRxProcessor::decode_loop() {
    while (!stopping) {
        chBSemWait(&more_);
        while (!stopping && receiver_.process()) {
        }
    }
}

void DvbtRxProcessor::picture_loop() {
    while (!stopping) picture_->run_one();
}

void DvbtRxProcessor::execute(const buffer_c8_t& buffer) {
    const uint32_t request = shared_.request;
    if (request != applied_) {
        applied_ = request;
        const uint32_t halvings = request & 255;
        front_.init(halvings);
        /* about a tenth of a second at the narrowest and the widest channel */
        report_every_ = halvings == 1 ? 65536 : 32768;
        receiver_.lost_samples();
        if (picture_) picture_->forget();
    }
    if (applied_) {
        if (!front_.run(reinterpret_cast<const int8_t*>(buffer.p), buffer.count, receiver_)) {
            receiver_.lost_samples();
            ++shared_.status.overruns;
        }
        chBSemSignal(&more_);
    }
    samples_ += buffer.count;
    if (samples_ >= report_every_) {
        samples_ = 0;
        report();
    }
}

void DvbtRxProcessor::report() {
    const auto& r = receiver_.status();
    const auto& o = receiver_.outer_stats();
    auto& s = shared_.status;
    s.state = r.state;
    s.guard = r.guard;
    s.modulation = r.modulation;
    s.rate = r.rate;
    s.offset_mhz = r.offset_mhz;
    s.mer_db10 = r.mer_db10;
    s.good = o.packets;
    s.bad = o.bad_packets;
    s.fixed = o.fixed_bytes;
    if (picture_) s.picture = picture_->status();
    const DvbtRxMessage message{&shared_};
    shared_memory.application_queue.push(message);
}

int main() {
    EventDispatcher event_dispatcher{std::make_unique<DvbtRxProcessor>()};
    event_dispatcher.run();
    return 0;
}
