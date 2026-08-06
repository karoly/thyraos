# disco-uart-bridge

Turns an STM32H745I-DISCO into a USB↔TTL serial adapter for the XpressReal
T3 console (3.3 V, 460800 8N1), as a stand-in for a lost USB-TTL dongle.

The CM7 firmware pumps bytes between USART3 (PB10/PB11, hardwired to the
ST-LINK V3E virtual COM port) and USART1 (PB6/PB7, Arduino header D1/D0
per UM2488 Table 6. Note that forum posts claiming UART8/PJ8/PJ9 refer to a
different Discovery model). A stub in flash bank 2 parks the CM4 so the
factory demo can't interfere. No HAL/PAC dependencies; runs on the
reset-default 64 MHz HSI. A beacon line repeats on the VCP until the
first real byte flows.

## Build & flash

```sh
./build.sh
# plug the DISCO's ST-LINK USB port into the PC, then:
cp disco-bridge.bin /media/$USER/DIS_H745I/
```

The drive briefly disconnects while the on-board programmer writes flash;
both cores reset into the new firmware. No flashing tools needed.

## Self-test

Jumper Arduino D0 to D1, then run `picocom -b 460800 /dev/ttyACM0`: every
typed character should echo back. Remove the jumper afterwards.

## Wiring to the XpressReal T3

| DISCO (Arduino header) | XpressReal T3 (40-pin) |
| --- | --- |
| D0 (USART1_RX, PB7) | pin 8, UART0 TX |
| D1 (USART1_TX, PB6) | pin 10, UART0 RX |
| GND | pin 6, GND |

Then `picocom -b 460800 /dev/ttyACM0` and power the T3: U-Boot messages
appear; ctrl-q held during power-on enters the recovery console.
