// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

#include "ui.hpp"
#include "ui_dvbt_rx.hpp"
#include "ui_navigation.hpp"
#include "external_app.hpp"

namespace ui::external_app::dvbt_rx {
void initialize_app(ui::NavigationView& nav) {
    nav.push<DvbtRxView>();
}
}  // namespace ui::external_app::dvbt_rx

extern "C" {

__attribute__((section(".external_app.app_dvbt_rx.application_information"), used)) application_information_t _application_information_dvbt_rx = {
    /*.memory_location = */ (uint8_t*)0x00000000,
    /*.externalAppEntry = */ ui::external_app::dvbt_rx::initialize_app,
    /*.header_version = */ CURRENT_HEADER_VERSION,
    /*.app_version = */ VERSION_MD5,

    /*.app_name = */ "DVB-T RX",
    /*.bitmap_data = */ {0x00, 0x00, 0x10, 0x08, 0x20, 0x04, 0x40, 0x02, 0x80, 0x01, 0xFE, 0x7F, 0x02, 0x40, 0xFA, 0x5F, 0x0A, 0x50, 0x0A, 0x50, 0x0A, 0x50, 0xFA, 0x5F, 0x02, 0x40, 0xFE, 0x7F, 0x0C, 0x30, 0x00, 0x00},
    /*.icon_color = */ ui::Color::orange().v,
    /*.menu_location = */ app_location_t::RX,
    /*.desired_menu_position = */ -1,

    /*.m4_app_tag = portapack::spi_flash::image_tag_dvbt_rx */ {'P', 'D', 'V', 'T'},
    /*.m4_app_offset = */ 0x00000000,  // will be filled at compile time
};
}
