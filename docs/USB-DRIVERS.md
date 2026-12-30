# USB drivers

`datv-hackrf-rx` talks to the HackRF directly over USB, so libhackrf is not needed. The operating
system has to let the program open the device (USB id `1d50:6089` for a HackRF One). Check with
`datv-hackrf-rx --list`.

`datv-rtlsdr-rx` does the same with an RTL-SDR (USB id `0bda:2838` or `0bda:2832`, and those of some
older television sticks), without librtlsdr. Check with `datv-rtlsdr-rx --list`; that does not open the
device, so also try a reception.

Only one program can use a radio at a time. Close SDR#, GNU Radio and the like first.

## Windows

The HackRF must use the WinUSB driver. If it does not already:

1. Plug in the HackRF and start [Zadig](https://zadig.akeo.ie/).
2. If it is not in the list, choose Options > List All Devices.
3. Select "HackRF One", choose **WinUSB** as the driver and press Install Driver (or Replace
   Driver). Make sure the HackRF is selected: replacing another device's driver stops that device
   from working.

SDR#, OnAir, GNU Radio and `hackrf_transfer` use the same driver.

For an RTL-SDR the steps are the same, except that it shows up in Zadig as "Bulk-In, Interface
(Interface 0)" (or as "RTL2838UHIDIR"). Windows may have given it a television driver
(RTL28xxBDA): replace it with **WinUSB**. SDR#, SDR++ and the rtl_sdr tools use the same driver.

## Linux

No driver has to be installed, but a normal user needs permission to open the device. The
datvtools Debian package (`.deb`) installs a udev rule for that, and so does the `hackrf`
package of most distributions. Without the package, create
`/etc/udev/rules.d/53-hackrf.rules`:

```
SUBSYSTEM=="usb", ATTR{idVendor}=="1d50", ATTR{idProduct}=="6089", MODE="0660", TAG+="uaccess"
```

For an RTL-SDR, the `.deb` and the `rtl-sdr` package install a rule too; without them:

```
SUBSYSTEM=="usb", ATTR{idVendor}=="0bda", ATTR{idProduct}=="2838", MODE="0660", TAG+="uaccess"
```

The kernel takes an RTL-SDR for a television receiver (`dvb_usb_rtl28xxu`). `datv-rtlsdr-rx` takes it
over while it runs, so nothing has to be blacklisted.

Then reload the rules and plug the radio in again:

```
sudo udevadm control --reload-rules
sudo udevadm trigger
```

`uaccess` gives access to the user logged in at the machine. For a service or an SSH session, add
`GROUP="plugdev"` to the rule (or another group your distribution has) and put the user in that
group.

## macOS

No driver and no permission setup should be needed.

## Tested

Nobody has yet recorded a test with a real HackRF from this repository on any system. CI builds
the program and decodes synthetic recordings; it has no radio.
