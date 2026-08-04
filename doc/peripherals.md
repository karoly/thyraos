# Peripheral inventory — all ThyraOS target SoCs

The reference list driving the port-then-drivers plan (see ROADMAP.md).
Sources: ST RM0399, Infineon XMC4700/4800 datasheet + reference manual,
NXP i.MX 7Dual RM (IMX7DRM), Intel Cyclone V HPS TRM, SOPHGO SG2000 TRM
(English version exists). The RTD1619B has **no public TRM** — its entry
below is mined from the Realtek vendor device tree and the board
schematic instead, and is marked accordingly. Counts at IP-instance granularity; **pin-level
and instance-count facts get re-verified at bring-up** (project rule —
datasheet recollections have burned us before).

## Cross-SoC matrix

Status: ✅ ThyraOS driver exists (STM32H7 family), ⬜ none yet, — absent.

| class | STM32H745 | XMC4700 | i.MX7D | Cyclone V HPS | SG2000 |
| --- | --- | --- | --- | --- | --- |
| cores | ✅ 1×CM7 + 1×CM4 | ⬜ 1×CM4F @144M | ⬜ 2×A7 + 1×CM4 | ⬜ 2×A9 | ⬜ C906 RV64 1G (or A53) + C906L 700M + 8051 |
| interrupt ctrl | ✅ NVIC | ✅ NVIC | ⬜ GICv2 + NVIC(M4) | ⬜ GIC (A9 MPCore) | ⬜ PLIC (+GIC if A53) |
| sys timer | ✅ SysTick | ✅ SysTick | ⬜ GPT / SysTick(M4) | ⬜ A9 private+global | ⬜ CLINT mtime |
| UART | ✅ USART/UART ×8+LPUART | ⬜ USIC (any of 6 ch) | ⬜ i.MX UART ×7 | ⬜ 16550 ×2 (✅ driver!) | ⬜ 16550 (DW) ×5 (✅ driver!) |
| GPIO | ✅ 11 ports | ⬜ ports P0..P15 (subset) | ⬜ 7×32 | ⬜ 3 banks (DW APB) | ⬜ 4+ banks (DW APB) |
| pin mux | ✅ AF per pin | ⬜ ALT per pin + HWSEL | ⬜ IOMUXC | ⬜ pinmux (handoff) | ⬜ PINMUX/FMUX |
| I2C | ✅ ×4 | ⬜ USIC-IIC | ⬜ ×4 | ⬜ DW ×4 | ⬜ DW ×5 |
| SPI | ✅ ×6 | ⬜ USIC-SPI | ⬜ eCSPI ×4 + QSPI | ⬜ DW 2M+2S + QSPI | ⬜ DW ×4 + SPI-NOR |
| timers/PWM | ✅ TIM/LPTIM/HRTIM | ⬜ CCU4 ×4, CCU8 ×2, POSIF ×2 | ⬜ GPT ×4, PWM ×4 | ⬜ DW timers ×4 | ⬜ timers ×8, PWM ×16 |
| ADC | ✅ ×3 16-bit | ⬜ VADC 4 grp ×8ch + DSD ×4 | ⬜ ×2 12-bit | — (FPGA-side) | ⬜ SARADC (few ch) |
| DAC | ✅ ×1 (2ch) | ⬜ ×2 12-bit | — | — | — |
| RNG/crypto | ✅ RNG (no CRYP on H745) | — (PRNG only) | ⬜ CAAM | — | ⬜ TRNG + crypto engine |
| CRC | ✅ | ⬜ FCE | — (sw) | — (sw) | — (sw) |
| DMA | ✅ DMA1/2+BDMA+MDMA | ⬜ GPDMA ×2 | ⬜ SDMA + APBH | ⬜ DMA-330 | ⬜ DW DMA |
| RTC | ✅ | ⬜ | ⬜ SNVS | — | ⬜ |
| watchdog | ✅ IWDG1 (WWDG ⬜) | ⬜ WDT | ⬜ WDOG ×4 | ⬜ DW ×2 | ⬜ ×3 |
| SD/MMC | ✅ SDMMC ×2 (eMMC on 1) | ⬜ SDMMC | ⬜ uSDHC ×3 | ⬜ DW SD/MMC | ⬜ SDHCI ×2 (SD + SDIO-WiFi) |
| Ethernet MAC | ⬜ (Synopsys) | ⬜ (Synopsys, 10/100) | ⬜ ENET ×2 (GbE) | ⬜ EMAC ×2 (Synopsys GbE) | ⬜ 100M + int. PHY |
| USB | ⬜ OTG HS ×2 | ⬜ OTG FS | ⬜ OTG ×2 + HSIC | ⬜ OTG ×2 (DWC2) | ⬜ 2.0 OTG |
| CAN | ⬜ FDCAN ×2 | ⬜ MultiCAN+ (multi-node) | ⬜ FlexCAN ×2 | ⬜ ×2 (D-CAN) | — |
| WiFi/BT (board) | — | — (plain Relax Kit) | ⬜ BCM4339 (SDIO) | ⬜ module (verify) | ⬜ WiFi6/BT5 module (SDIO) |
| display | ⬜ LTDC | — | ⬜ LCDIF + MIPI-DSI | ⬜ via FPGA (+HDMI tx) | ⬜ MIPI-DSI 2-lane |
| camera | — | — | ⬜ MIPI-CSI | ⬜ via FPGA | ⬜ MIPI-CSI ×2 + ISP |
| audio | ⬜ SAI ×4 (+WM8994 on DISCO) | ⬜ USIC-I2S | ⬜ SAI ×3 | ⬜ via FPGA | ⬜ I2S ×4 |
| inter-core | ✅ shared SRAM (+HSEM ✅) | — (single core) | ⬜ MU mailbox + SEMA4 + RDC | ⬜ shared DDR/SGI | ⬜ mailbox (big↔little↔8051) |
| ext. storage ctrl | ✅ QUADSPI (id read), ⬜ FMC | ⬜ EBU | ⬜ QSPI, EIM | ⬜ QSPI, NAND | ⬜ SPI-NOR/NAND |
| special | ⬜ JPEG, DMA2D (HSEM ✅ above) | ⬜ LEDTS, DSD, ERU | ⬜ PXP, RDC, TEMPMON | ⬜ **FPGA fabric + bridges + FPGA manager** | ⬜ **NPU 0.5 TOPS**, video codec, TEMPSEN |

(Note: EtherCAT is XMC4800-only — our XMC4700 does not have it.)

## Realtek RTD1619B (XpressReal T3)

No public TRM. **The authority is the board's own vendor kernel**,
[`XpressReal/linux`](https://github.com/XpressReal/linux): SoC device
tree `rtd16xxb.dtsi`, board tree `rtd1619b-bleedingedge.dtsi` (U-Boot
reports this board as "Realtek Bleeding Edge EVB eMMC"), and drivers
under `drivers/`. The table below was first mined from the RTD1619
(non-B) tree and is being migrated; entries not yet re-checked against
`rtd16xxb.dtsi` are inferred.

The distinction is not academic: the RTD1619 and RTD1619**B** thermal
sensors share a register map but need different configuration words, and
the B additionally requires releasing a status latch in the SCPU wrapper.
Using the non-B sequence leaves the sensor reading a constant zero.

SPI numbers are the GIC INTID (device-tree `GIC_SPI n` + 32).

| block | base | INTID | compatible | notes |
| --- | --- | --- | --- | --- |
| GIC v3 | `0xff10_0000` D / `0xff14_0000` R | — | `arm,gic-v3` | **verified** — drives our tick |
| UART0 | `0x9800_7800` | 100 | `snps,dw-apb-uart` | **verified** — our console, `reg_shift 2`, 27 MHz |
| UART1 | `0x9801_b200` | 121 | `snps,dw-apb-uart` | same IP as UART0 |
| UART2 | `0x9801_b400` | 122 | `snps,dw-apb-uart` | same IP as UART0 |
| GPIO (ISO) | `0x9800_7100` | mux 19/20 | `realtek,rtd1619b-iso-gpio` | **verified** — 82 pins, three banks of 32 |
| pin mux | `0x9804_e000` | 72 | `realtek,rtk16xx-pinctrl` | |
| IRQ mux | `0x9801_b000` | 72, 73 | `Realtek,rtk-irq-mux` | **many peripherals hang off this, not the GIC** |
| I2C ×5 | `…7d00`, `…7c00`, `9801_b900/ba00/bb00` | via IRQ mux | `Realtek,rtk-i2c` | I2C0 on GPIO_12/13 |
| SPI | `0x9801_bd00` | — | `Realtek,rtk-dw-apb-ssi` | Designware APB SSI |
| PWM | `0x9800_70d0` | — | `Realtek,rtd1295-pwm` | 4 channels muxed on GPIOs |
| SCPU wrapper | `0x9801_d000` | — | `realtek,rtd1619b-scpu-wrapper` | **verified** — syscon holding the sensor + its latch |
| thermal | `0x9801_db00` | — | `realtek,rtd1619b-thermal-sensor` | **verified** — `temp` reads 48.6 °C |
| eMMC | `0x9801_2000` | 74 | `Realtek,rtk1295-emmc` | holds FydeOS |
| SD | `0x9801_0400` | 76 | `Realtek,rtk1295-sdmmc` | |
| SDIO | `0x9801_0a00` | 77 | `Realtek,rtk1295-sdio` | |
| Ethernet | `0x9801_6000` | 54 | `Realtek,r8168` | GbE |
| hw semaphore | `0x9801_a000` | 68 | `realtek,sb2-sem` | useful for SMP |
| message digest | `0x9800_b000` | 70 | `realtek,md` | hash engine |
| security engine | `0x9800_c000` | 52 | `realtek,se` | crypto |
| clock / reset | `0x9800_0000` (+gates `…0050`–`…005c`) | — | `realtek,clock-controller` | |
| power domain | `0x9800_7000` | — | `realtek,rtd16xx-power-controller` | |
| JPEG / VE1 | `0x9803_e000` / `0x9804_0000` | 84 / 85 | Realtek | |
| GPU | `0x981d_0000` | — | `arm,mali-midgard` | |

Board-level, from the schematic (`doc/XpressReal_V1.2.pdf`): **LED1**
(green) and **LED2** (blue) with 4.7k pull-ups, a user key labelled
`Install/User_KEY` on **GPIO_26**, Ethernet LEDs on GPIO_14/15/23, a
2.54 mm 40-pin header, MIPI-DSI, mini-PCIe, SDIO WiFi and micro-SD. The
GPIO driving LED1/LED2 is not recoverable from the flattened schematic —
get it from the board device tree before writing an `led` command.

## Board-level devices (beyond the SoC)

- **STM32H745I-DISCO**: WM8994 codec + FT5336 touch (I2C4 ✅ scanned),
  4.3" RGB LCD, 4 GB eMMC (✅ identified: Micron Q2J54A, blocks read),
  MT25TL01G QSPI NOR (✅ JEDEC id), GbE PHY (LAN8742, MII), CAN FD
  transceivers, ST-LINK V3E. No µSD slot; the earlier claim of one
  was wrong (checked against the ST BSP and Zephyr trees).
- **XMC4700 Relax Kit**: 10/100 PHY, µSD slot, 2 LEDs + 2 buttons,
  Arduino headers, on-board J-Link (debug + CDC serial). Flashing story:
  probe-rs/J-Link — to be chosen at bring-up.
- **PICO-PI-IMX7**: 512MB DDR3L, 4GB eMMC, BCM4339 WiFi/BT (SDIO),
  GbE PHY, mikroBUS + expansion headers, USB-C powered.
- **Chameleon96**: Cyclone V SE (5CSEBA6), 512MB DDR3, µSD boot,
  WiFi/BT module, HDMI out driven through the FPGA fabric, 96Boards
  CE connectors. (Module/HDMI-tx part numbers: verify at bring-up.)
- **XpressReal T3**: RTD1619B (4× Cortex-A55 @ 1500 MHz per `bdinfo`),
  2 GiB DDR (2666/3201 MT/s dual channel, 3.9 GiB effective), eMMC with
  FydeOS, µSD, GbE, mini-PCIe, SDIO WiFi, MIPI-DSI, 40-pin header,
  console UART0 at **460800** on header pins 8/10.
- **MilkV DuoS**: 512MB DDR3 SiP, eMMC 8GB / µSD, 100M Ethernet jack,
  WiFi6/BT5 module on SDIO, USB2 host, 2× MIPI CSI, MIPI DSI, GPIO
  headers. Big-core A53/C906 selection via boot switch.

## What the matrix implies for the driver phase

Ordered by cross-board leverage (how many SoCs one driver class serves):

1. **UART** — 5/5 (two already covered by the 16550 driver: Cyclone V
   and SG2000; the `reg_shift` parameter finally pays off).
2. **GPIO + pin mux** — 5/5, three of them Designware-style.
3. **Timers, I2C, SPI, DMA, watchdog, SD/MMC** — 5/5 each; the DW APB
   I2C/SPI/GPIO/timer IPs recur on i.MX7*, Cyclone V and SG2000 — one
   `drivers/dw/` family likely serves three SoCs.
4. **Ethernet MAC** — 5/5, and three are Synopsys/DW variants → one MAC
   driver + per-SoC glue, then the network-stack question.
5. **USB (DWC2 on at least two)**, CAN (3), SDIO WiFi (3 boards, same
   class), display/camera/audio (per-board payoff).
6. Board-unique frontiers: FPGA fabric (C96), NPU (SG2000), MU/SEMA4
   AMP hardware (i.MX7D), HSEM (H745).

The recurring lesson encoded here: prefer the driver that unlocks the
same shell-verifiable proof on the most boards.
