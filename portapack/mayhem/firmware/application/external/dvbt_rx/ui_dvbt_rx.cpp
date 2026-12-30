// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

#include "ui_dvbt_rx.hpp"

#include <cstring>

#include "baseband_api.hpp"
#include "portapack.hpp"
#include "rtc_time.hpp"
#include "string_format.hpp"

using namespace portapack;

namespace ui::external_app::dvbt_rx {

namespace {

/* The radio runs at the channel's native rate, width x 8/7, times 2^halvings: as low as leaves
 * the FPGA's decimation the most to do and the M4 the least. */
struct Width {
    uint32_t rate;
    uint8_t halvings;
};
constexpr Width widths[] = {
    {292571, 3},   // 32 kHz
    {292571, 2},   // 64 kHz
    {292571, 1},   // 128 kHz
    {585143, 1},   // 256 kHz
    {761905, 1},   // 333.33 kHz
};
constexpr uint32_t width_count = sizeof(widths) / sizeof(widths[0]);

const char* const states[] = {"Searching", "Signal, no pilots yet", "Signal, reading mode"};
const char* const modulations[] = {"QPSK", "16-QAM", "64-QAM", "?"};
const char* const rates[] = {"1/2", "2/3", "3/4", "5/6", "7/8", "?"};
const char* const guards[] = {"1/32", "1/16", "1/8", "1/4"};

std::string tenths(int32_t v) {
    const uint32_t a = v < 0 ? -v : v;
    std::string s = v < 0 ? "-" : "";
    s += to_string_dec_uint(a / 10);
    s += ".";
    s += to_string_dec_uint(a % 10);
    return s;
}

/* In the image below, OnAir's licence asks for these two lines. Do not remove them. */
const char* const credits[] = {
    "DVB-T receiver from datvtools",
    "github.com/cpicoto/datvtools",
    "GPL-3.0-or-later, no warranty",
    "",
    "Based on OnAir by Kristijonas",
    "Adomaitis - https://on-air.dev",
    "OnAir contributors:",
    "https://github.com/adswill/",
    "OnAir-SDR/blob/main/",
    "CONTRIBUTORS.md",
};

}  // namespace

/* ---- recording ---- */

Recorder::Recorder(const dvbt::PacketRing& ring, File&& file)
    : ring_{ring}, file_{std::move(file)}, at_{ring.head} {
    /* FatFs needs the stack, and the card has to be served before the screen. */
    thread_ = chThdCreateFromHeap(NULL, 1024, NORMALPRIO + 10, Recorder::entry, this);
    if (!thread_) failed_ = true;
}

Recorder::~Recorder() {
    finish();
}

bool Recorder::finish() {
    stop_ = true;
    if (thread_) chThdWait(thread_);
    thread_ = nullptr;
    return !failed_;
}

msg_t Recorder::entry(void* p) {
    static_cast<Recorder*>(p)->run();
    return 0;
}

void Recorder::run() {
    size_t fill = 0;
    while (!stop_) {
        const auto got = ring_.get(at_, buffer_ + fill);
        if (got == dvbt::PacketRing::kNothing) {
            chThdSleepMilliseconds(5);
            continue;
        }
        if (got == dvbt::PacketRing::kLost) {
            gaps_ = gaps_ + 1;
            continue;
        }
        fill += 188;
        if (fill < kChunk) continue;
        const auto r = file_.write(buffer_, kChunk);
        if (r.is_error() || r.value() != kChunk) {
            failed_ = true;
            return;
        }
        written_ = written_ + kChunk;
        fill -= kChunk;
        memmove(buffer_, buffer_ + kChunk, fill);
    }
    if (fill) {
        const auto r = file_.write(buffer_, fill);
        if (r.is_error() || r.value() != fill) failed_ = true;
        written_ = written_ + fill;
    }
    if (file_.sync().is_valid()) failed_ = true;
}

/* ---- picture ---- */

void Still::paint(Painter& painter) {
    const auto r = screen_rect();
    painter.fill_rectangle(r, Color::black());
    if (pictures_) return;
    const auto& style = *Theme::getInstance()->fg_medium;
    Coord y = r.top() + 8;
    for (const char* line : credits) {
        painter.draw_string({r.left(), y}, style, line);
        y += 16;
    }
}

void Still::begin_pictures() {
    if (pictures_) return;
    pictures_ = true;
    if (shown_) display.fill_rectangle(screen_rect(), Color::black());
}

/* ---- the view ---- */

DvbtRxView::DvbtRxView(NavigationView& nav)
    : nav_{nav} {
    baseband::run_image(portapack::spi_flash::image_tag_dvbt_rx);

    add_children({&field_frequency, &field_rf_amp, &field_lna, &field_vga, &rssi, &field_width,
                  &text_mode, &text_quality, &text_packets, &text_service, &still, &button_record,
                  &text_record});

    field_frequency.set_step(1000);
    field_frequency.updated = [this](rf::Frequency) {
        request();
    };

    if (width_ >= width_count) width_ = 3;
    field_width.set_selected_index(width_, false);
    field_width.on_change = [this](size_t, OptionsField::value_t v) {
        set_width(v);
    };
    button_record.on_select = [this](Button&) {
        toggle_record();
    };

    receiver_model.set_modulation(ReceiverModel::Mode::Capture);
    set_width(width_);
    receiver_model.enable();
}

DvbtRxView::~DvbtRxView() {
    /* what is shared goes with the baseband image */
    recorder_.reset();
    shared_ = nullptr;
    receiver_model.disable();
    baseband::shutdown();
}

void DvbtRxView::focus() {
    field_frequency.focus();
}

void DvbtRxView::set_width(uint32_t index) {
    if (index >= width_count) return;
    width_ = index;
    rate_ = widths[index].rate;
    receiver_model.set_sampling_rate(rate_);
    request();
}

/* A new width or frequency: the receiver starts over instead of finding out. */
void DvbtRxView::request() {
    ++requests_;
    if (shared_) shared_->request = requests_ << 8 | widths[width_].halvings;
}

void DvbtRxView::on_shared(dvbt::Shared* shared) {
    if (!shared) return;
    if (!shared_) {
        shared_ = shared;
        request();
        return;
    }
    const auto& s = shared_->status;
    if (s.state < 3) {
        text_mode.set(states[s.state]);
    } else {
        std::string m = modulations[s.modulation < 3 ? s.modulation : 3];
        m += " ";
        m += rates[s.rate < 5 ? s.rate : 5];
        m += " G";
        m += guards[s.guard & 3];
        text_mode.set(m);
    }
    /* the offset arrives in thousandths of a carrier; a carrier is rate / 2^halvings / 2048 */
    const uint32_t spacing_mhz = (rate_ * 125 / 256) >> widths[width_].halvings;
    const int32_t hz = static_cast<int32_t>(static_cast<int64_t>(s.offset_mhz) * spacing_mhz / 1000000);
    text_quality.set(s.state < 2 ? std::string{} : "MER " + tenths(s.mer_db10) + " dB  off " + to_string_dec_int(hz) + " Hz");
    std::string p = "OK " + to_string_dec_uint(s.good) + " bad " + to_string_dec_uint(s.bad) + " fix " + to_string_dec_uint(s.fixed);
    if (s.overruns) p += " slow " + to_string_dec_uint(s.overruns);
    text_packets.set(p);

    const auto& v = s.picture;
    char name[sizeof(v.service)];
    memcpy(name, v.service, sizeof(name));
    name[sizeof(name) - 1] = 0;
    if (strlen(name) > 11) name[11] = 0;
    std::string t = name;
    if (s.state == 3) {
        if (t.size()) t += " ";
        if (!shared_->rows)
            t += "no memory for picture";
        else if (v.video == 0x24)
            t += "H.265: no picture";
        else if (v.video == 0)
            t += "no video found";
        else if (v.video != 0x1b)
            t += "video not H.264";
        else if (v.trouble == h264::Trouble::kInterlaced)
            t += "interlaced video";
        else if (v.trouble != h264::Trouble::kNone)
            t += "video not supported";
        else if (!v.width)
            t += "waiting for picture";
        else
            t += to_string_dec_uint(v.width) + "x" + to_string_dec_uint(v.height) + " #" + to_string_dec_uint(v.pictures);
    }
    text_service.set(t);
    show_record();
}

void DvbtRxView::draw_rows() {
    if (!shared_ || !shared_->rows) return;
    auto& rows = *shared_->rows;
    const uint32_t head = rows.head;
    uint32_t tail = rows.tail;
    if (tail == head) return;
    still.begin_pictures();
    const auto area = still.screen_rect();
    const Coord left = area.left() + (area.width() - static_cast<Dim>(dvbt::RowRing::kWidth)) / 2;
    while (tail != head) {
        const uint32_t slot = tail % dvbt::RowRing::kRows;
        const uint32_t y = rows.y[slot];
        if (still.shown() && y < dvbt::RowRing::kHeight)
            display.render_line({left, static_cast<Coord>(area.top() + y)}, dvbt::RowRing::kWidth, reinterpret_cast<const Color*>(rows.pixel[slot]));
        rows.tail = ++tail;  // the M4 may write there again
    }
}

void DvbtRxView::toggle_record() {
    if (recorder_) {
        stop_record();
        return;
    }
    if (!shared_) return;
    ensure_directory(u"/DVBT");
    file_name_ = "DVBT_" + to_string_timestamp(rtc_time::now()) + ".TS";
    File file;
    if (file.create("/DVBT/" + file_name_).is_valid()) {
        text_record.set("Can't write to SD card");
        return;
    }
    recorder_ = std::make_unique<Recorder>(shared_->packets, std::move(file));
    button_record.set_text("Stop");
    show_record();
}

void DvbtRxView::stop_record() {
    const bool failed = !recorder_->finish();
    recorder_.reset();
    button_record.set_text("Record");
    text_record.set(failed ? "SD card error, stopped" : file_name_);
}

void DvbtRxView::show_record() {
    if (!recorder_) return;
    if (recorder_->failed()) {
        stop_record();
        return;
    }
    std::string t = "Rec " + to_string_dec_uint(recorder_->written() / 1024) + " kB";
    if (recorder_->gaps()) t += " gaps " + to_string_dec_uint(recorder_->gaps());
    text_record.set(t);
}

}  // namespace ui::external_app::dvbt_rx
