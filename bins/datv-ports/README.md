# datv-ports

Prints which DATV hardware is on which USB and serial port: HackRF, RTL-SDR, Pluto type boards, USRP
B200/B210, HiDes, and bench instruments such as the tinySA and NanoVNA.

```
datv-ports                  # the map
datv-ports --all            # also the USB devices it does not know
datv-ports --ask COM5,COM6  # also ask these ports whether a HiDes is there
datv-ports --json           # everything, as one JSON array
```

Without `--ask` it reads the system's device lists and nothing else: no port is opened, nothing is
sent, and it works while other programs use the devices.

**USB SOCKET** is the controller and the path of hub ports from it: `2:1.4` is controller 2, port 1,
then port 4 of the hub there. The part
after the colon stays the same for a socket; the controller number can change when devices come or go
(`--json` has the full controller name).

On Windows it ends with the devices that are not connected now and the COM number each one had last. A
device that has gone missing is there; one that came back under another number is in both lists. The
JSON output has only what is connected.

## HiDes receivers and transmitters

A HiDes HV-110/HV-120 or a HiDes transmitter with a serial control port hangs on a USB serial adapter,
and the adapter only names its own chip. `--ask` sends the named ports one query that only reads, at
38400 baud (the HiDes default); the length of the answer tells a receiver from a transmitter. Name only
ports where a HiDes may be. A port that another program has open (HiDesReceiver, for example) cannot be
asked, and a HiDes set to another baud rate does not answer.

The id tables are in `src/identify.rs`. The tool links no OnAir code.
