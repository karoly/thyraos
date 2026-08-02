# Peripheral inventory — all ThyraOS target SoCs

The reference list driving the port-then-drivers plan (see ROADMAP.md).
Sources: ST RM0399, Infineon XMC4700/4800 datasheet + reference manual,
NXP i.MX 7Dual RM (IMX7DRM), Intel Cyclone V HPS TRM, SOPHGO SG2000 TRM
(English version exists). Counts at IP-instance granularity; **pin-level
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
| DAC | ⬜ ×1 (2ch) | ⬜ ×2 12-bit | — | — | — |
| RNG/crypto | ✅ RNG (no CRYP on H745) | — (PRNG only) | ⬜ CAAM | — | ⬜ TRNG + crypto engine |
| CRC | ✅ | ⬜ FCE | — (sw) | — (sw) | — (sw) |
| DMA | ✅ DMA1/2+BDMA+MDMA | ⬜ GPDMA ×2 | ⬜ SDMA + APBH | ⬜ DMA-330 | ⬜ DW DMA |
| RTC | ⬜ | ⬜ | ⬜ SNVS | — | ⬜ |
| watchdog | ⬜ IWDG/WWDG ×2 | ⬜ WDT | ⬜ WDOG ×4 | ⬜ DW ×2 | ⬜ ×3 |
| SD/MMC | ⬜ SDMMC ×2 | ⬜ SDMMC | ⬜ uSDHC ×3 | ⬜ DW SD/MMC | ⬜ SDHCI ×2 (SD + SDIO-WiFi) |
| Ethernet MAC | ⬜ (Synopsys) | ⬜ (Synopsys, 10/100) | ⬜ ENET ×2 (GbE) | ⬜ EMAC ×2 (Synopsys GbE) | ⬜ 100M + int. PHY |
| USB | ⬜ OTG HS ×2 | ⬜ OTG FS | ⬜ OTG ×2 + HSIC | ⬜ OTG ×2 (DWC2) | ⬜ 2.0 OTG |
| CAN | ⬜ FDCAN ×2 | ⬜ MultiCAN+ (multi-node) | ⬜ FlexCAN ×2 | ⬜ ×2 (D-CAN) | — |
| WiFi/BT (board) | — | — (plain Relax Kit) | ⬜ BCM4339 (SDIO) | ⬜ module (verify) | ⬜ WiFi6/BT5 module (SDIO) |
| display | ⬜ LTDC | — | ⬜ LCDIF + MIPI-DSI | ⬜ via FPGA (+HDMI tx) | ⬜ MIPI-DSI 2-lane |
| camera | — | — | ⬜ MIPI-CSI | ⬜ via FPGA | ⬜ MIPI-CSI ×2 + ISP |
| audio | ⬜ SAI ×4 (+WM8994 on DISCO) | ⬜ USIC-I2S | ⬜ SAI ×3 | ⬜ via FPGA | ⬜ I2S ×4 |
| inter-core | ✅ shared SRAM (+HSEM ⬜) | — (single core) | ⬜ MU mailbox + SEMA4 + RDC | ⬜ shared DDR/SGI | ⬜ mailbox (big↔little↔8051) |
| ext. storage ctrl | ⬜ QUADSPI, FMC | ⬜ EBU | ⬜ QSPI, EIM | ⬜ QSPI, NAND | ⬜ SPI-NOR/NAND |
| special | ⬜ JPEG, DMA2D, HSEM | ⬜ LEDTS, DSD, ERU | ⬜ PXP, RDC, TEMPMON | ⬜ **FPGA fabric + bridges + FPGA manager** | ⬜ **NPU 0.5 TOPS**, video codec, TEMPSEN |

(Note: EtherCAT is XMC4800-only — our XMC4700 does not have it.)

## Board-level devices (beyond the SoC)

- **STM32H745I-DISCO**: WM8994 codec + FT5336 touch (I2C4 ✅ scanned),
  4.3" RGB LCD, µSD, QSPI flash, GbE PHY (LAN8742), ST-LINK V3E.
- **XMC4700 Relax Kit**: 10/100 PHY, µSD slot, 2 LEDs + 2 buttons,
  Arduino headers, on-board J-Link (debug + CDC serial). Flashing story:
  probe-rs/J-Link — to be chosen at bring-up.
- **PICO-PI-IMX7**: 512MB DDR3L, 4GB eMMC, BCM4339 WiFi/BT (SDIO),
  GbE PHY, mikroBUS + expansion headers, USB-C powered.
- **Chameleon96**: Cyclone V SE (5CSEBA6), 512MB DDR3, µSD boot,
  WiFi/BT module, HDMI out driven through the FPGA fabric, 96Boards
  CE connectors. (Module/HDMI-tx part numbers: verify at bring-up.)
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
