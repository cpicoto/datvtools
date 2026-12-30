// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

/* DVB-T amateur television in channels of 32 to 333 kHz: tuning, signal quality, still pictures
 * and recording. The M4 image dvbt_rx does the receiving. */

#ifndef __UI_DVBT_RX_H__
#define __UI_DVBT_RX_H__

#include <memory>
#include <string>

#include "app_settings.hpp"
#include "dvbt_shared.hpp"
#include "file.hpp"
#include "message.hpp"
#include "radio_state.hpp"
#include "ui_freq_field.hpp"
#include "ui_navigation.hpp"
#include "ui_receiver.hpp"
#include "ui_rssi.hpp"
#include "ui_widget.hpp"

namespace ui::external_app::dvbt_rx {

/* Writes the received packets to the SD card from its own thread, reading the ring the M4
 * fills. Packets the card is too slow for are missing from the file and counted. */
class Recorder {
   public:
    Recorder(const dvbt::PacketRing& ring, File&& file);
    ~Recorder();
    Recorder(const Recorder&) = delete;
    Recorder& operator=(const Recorder&) = delete;

    /* Writes what is left and stops. False if anything could not be written. */
    bool finish();
    uint32_t written() const { return written_; }  // bytes
    uint32_t gaps() const { return gaps_; }
    bool failed() const { return failed_; }

   private:
    static constexpr size_t kChunk = 2048;
    static msg_t entry(void* p);
    void run();

    const dvbt::PacketRing& ring_;
    File file_;
    uint32_t at_;
    volatile uint32_t written_{0}, gaps_{0};
    volatile bool failed_{false}, stop_{false};
    Thread* thread_{nullptr};
    uint8_t buffer_[kChunk + 188]{};
};

/* The stills are drawn straight to the screen; this keeps the place, and shows where the
 * receiver comes from until the first one arrives. */
class Still : public Widget {
   public:
    explicit Still(Rect parent_rect)
        : Widget{parent_rect} {}

    void paint(Painter& painter) override;
    void on_show() override { shown_ = true; }
    void on_hide() override { shown_ = false; }
    bool shown() const { return shown_; }
    void begin_pictures();
    bool pictures() const { return pictures_; }

   private:
    bool shown_{false}, pictures_{false};
};

class DvbtRxView : public View {
   public:
    explicit DvbtRxView(NavigationView& nav);
    ~DvbtRxView();
    DvbtRxView(const DvbtRxView&) = delete;
    DvbtRxView& operator=(const DvbtRxView&) = delete;

    void focus() override;
    std::string title() const override { return "DVB-T RX"; }

   private:
    void set_width(uint32_t index);
    void request();
    void on_shared(dvbt::Shared* shared);
    void draw_rows();
    void toggle_record();
    void stop_record();
    void show_record();

    NavigationView& nav_;
    RxRadioState radio_state_{1265000000, 1750000, 1170286, ReceiverModel::Mode::Capture};
    uint32_t width_{3};
    app_settings::SettingsManager settings_{
        "rx_dvbt",
        app_settings::Mode::RX,
        {
            {"width"sv, &width_},
        }};

    dvbt::Shared* shared_{nullptr};
    uint32_t requests_{0};
    uint32_t rate_{0};  // of the radio
    std::unique_ptr<Recorder> recorder_{};
    std::string file_name_{};

    RxFrequencyField field_frequency{
        {UI_POS_X(0), UI_POS_Y(0)},
        nav_};
    RFAmpField field_rf_amp{
        {UI_POS_X(13), UI_POS_Y(0)}};
    LNAGainField field_lna{
        {UI_POS_X(15), UI_POS_Y(0)}};
    VGAGainField field_vga{
        {UI_POS_X(18), UI_POS_Y(0)}};
    RSSI rssi{
        {UI_POS_X(21), UI_POS_Y(0) + 4, UI_POS_WIDTH_REMAINING(21), 8}};

    OptionsField field_width{
        {UI_POS_X(0), UI_POS_Y(1)},
        7,
        {
            {"32 kHz", 0},
            {"64 kHz", 1},
            {"128 kHz", 2},
            {"256 kHz", 3},
            {"333 kHz", 4},
        }};
    Text text_mode{
        {UI_POS_X(8), UI_POS_Y(1), UI_POS_WIDTH_REMAINING(8), 16},
        "Starting"};
    Text text_quality{
        {UI_POS_X(0), UI_POS_Y(2), UI_POS_MAXWIDTH, 16},
        ""};
    Text text_packets{
        {UI_POS_X(0), UI_POS_Y(3), UI_POS_MAXWIDTH, 16},
        ""};
    Text text_service{
        {UI_POS_X(0), UI_POS_Y(4), UI_POS_MAXWIDTH, 16},
        ""};

    Still still{
        {0, UI_POS_Y(5) + 2, UI_POS_MAXWIDTH, dvbt::RowRing::kHeight}};

    Button button_record{
        {UI_POS_X(0), UI_POS_Y(5) + 2 + dvbt::RowRing::kHeight + 2, UI_POS_WIDTH(8), 20},
        "Record"};
    Text text_record{
        {UI_POS_X(9), UI_POS_Y(5) + 2 + dvbt::RowRing::kHeight + 4, UI_POS_WIDTH_REMAINING(9), 16},
        ""};

    MessageHandlerRegistration message_handler_status{
        Message::ID::DvbtRx,
        [this](const Message* const p) {
            this->on_shared(reinterpret_cast<const DvbtRxMessage*>(p)->shared);
        }};
    MessageHandlerRegistration message_handler_frame_sync{
        Message::ID::DisplayFrameSync,
        [this](const Message* const) {
            this->draw_rows();
        }};
};

}  // namespace ui::external_app::dvbt_rx

#endif /*__UI_DVBT_RX_H__*/
