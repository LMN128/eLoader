# FTDI D2XX driver library

`windows-x64/ftd2xx.dll` is the FTDI D2XX library (64-bit, file version 3.2.21.1), © Future Technology
Devices International Ltd. It is **not** covered by the GPL licence of this project.

It is redistributed unmodified under the FTDI Driver Licence Terms, which allow redistribution for use with
FTDI devices only: https://ftdichip.com/driver-licence-terms/

The D2XX library talks to the FTDI kernel driver (FTDIBUS), which Windows installs automatically or which
can be downloaded from https://ftdichip.com/drivers/d2xx-drivers/.

eLeMeNt Loader loads the library at runtime: first from the folder of `eloader.exe`, then from the system.
