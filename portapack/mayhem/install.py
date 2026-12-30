#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""install.py <mayhem-firmware>: adds the DVB-T receiver to a checkout of PortaPack Mayhem.

Copies the app and the receiver core and registers them in five of Mayhem's files. Running it
again updates the copies. Stops without changing anything if a file is not as expected.
"""
import pathlib
import shutil
import sys

here = pathlib.Path(__file__).resolve().parent
if len(sys.argv) != 2:
    sys.exit(__doc__)
root = pathlib.Path(sys.argv[1]).resolve()

MESSAGE = """
/* DVB-T receiver (dvbt_rx), M4 to M0: where the two share memory. */
namespace dvbt {
struct Shared;
}
class DvbtRxMessage : public Message {
   public:
    constexpr DvbtRxMessage(dvbt::Shared* shared = nullptr)
        : Message{ID::DvbtRx}, shared{shared} {}

    dvbt::Shared* shared;
};

"""
IMAGE = """### DVB-T RX (datvtools). Only the HackRF Pro has the memory for it.
if(BOARD STREQUAL "PRALINE")
	# -Os: pictures use what the image leaves free of its 64 KB. It costs 3% of the speed.
	set(MODE_FLAGS "-Os -falign-functions=2 -Wno-effc++")
	set(MODE_CPPSRC
		proc_dvbt_rx.cpp
		${COMMON}/dab/dab_common.cpp
		${COMMON}/dab/dab_ofdm.cpp
		${COMMON}/dvbt/viterbi.cpp
		${COMMON}/dvbt/outer.cpp
		${COMMON}/dvbt/dvbt_rx.cpp
		${COMMON}/dvbt/h264.cpp
		${COMMON}/dvbt/picture.cpp
	)
	DeclareTargets(PDVT dvbt_rx)
	set(MODE_FLAGS "-O3")
endif()


"""
# file, text to find, text to put before it, text that shows it is there already
EDITS = [
    ("firmware/common/message.hpp", "        MAX\n", "        DvbtRx = {next},\n", "DvbtRx ="),
    ("firmware/common/message.hpp", "#endif /*__MESSAGE_H__*/", MESSAGE, "class DvbtRxMessage"),
    ("firmware/common/spi_image.hpp", "constexpr image_tag_t image_tag_noop{",
     "constexpr image_tag_t image_tag_dvbt_rx{'P', 'D', 'V', 'T'};\n", "image_tag_dvbt_rx"),
    ("firmware/baseband/CMakeLists.txt",
     "###### AFTER THIS LINE ALL LISTED BASEBANDS WILL BE EXTERNAL ON TIER 2", IMAGE, "PDVT dvbt_rx"),
    ("firmware/application/external/external.cmake", "\t#fpv_rx\n",
     "\t#dvbt_rx\n\texternal/dvbt_rx/main.cpp\n\texternal/dvbt_rx/ui_dvbt_rx.cpp\n\n", "external/dvbt_rx/main.cpp"),
    ("firmware/application/external/external.cmake", "\n\tfpv_rx\n", "\n\tdvbt_rx", "\n\tdvbt_rx\n"),
    ("firmware/application/ui_navigation.cpp", '#include "external/protoview/ui_protoview.hpp"\n',
     '#include "external/dvbt_rx/ui_dvbt_rx.hpp"\n', "ui_dvbt_rx.hpp"),
    ("firmware/application/ui_navigation.cpp", '    {"protoview", "ProtoView", RX,',
     '    {"dvbtrx", "DVB-T RX", RX, Color::orange(), &bitmap_icon_sstv, '
     "new ViewFactory<ui::external_app::dvbt_rx::DvbtRxView>()},\n", '"dvbtrx"'),
]

texts = {}
for name, find, add, mark in EDITS:
    path = root / name
    text = texts.get(path) or path.read_text()
    if mark not in text:
        if text.count(find) != 1:
            sys.exit(f"{name}: expected one {find.strip()!r}, found {text.count(find)}. Nothing was changed.")
        if "{next}" in add:
            before = text[: text.index(find)].rstrip().rstrip(",")
            add = add.replace("{next}", str(int(before.rsplit("=", 1)[1]) + 1))
        text = text.replace(find, add + find)
    texts[path] = text
for path, text in texts.items():
    if path.read_text() != text:
        path.write_text(text)
shutil.copytree(here / "firmware", root / "firmware", dirs_exist_ok=True)
core = root / "firmware/common/dvbt"
core.mkdir(exist_ok=True)
for f in sorted((here.parent / "core").iterdir()):
    shutil.copy2(f, core)
print("DVB-T RX added. Build with -DBOARD=PRALINE.")
