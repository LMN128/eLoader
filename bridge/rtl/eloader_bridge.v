// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
// eLeMeNt Loader JTAG-to-SPI flash bridge for Xilinx 7-series FPGAs.
//
// The FPGA is loaded with this design over JTAG; the loader then talks to the
// configuration SPI flash through the BSCANE2 user scan chains:
//
//   USER1 (IR 0x02)  SPI pass-through. While the TAP is in Shift-DR the flash
//                    chip select is active, TCK drives the flash clock (CCLK via
//                    STARTUPE2), TDI drives MOSI and MISO is returned on TDO.
//                    Every DR scan is exactly one SPI transaction.
//   USER2 (IR 0x03)  32-bit identification register (captured on Capture-DR):
//                    bits 31..8 = "ELB", bits 7..0 = protocol version.
//
// No user clock and no board specific pins are needed: the flash is connected to
// the dedicated configuration pins (FCS_B, D00..D03, CCLK) on every board.
//
// Optional (define ELOADER_LEDS, used by board specific variants such as "rcx"):
// eight user LEDs show a running light ("Knight Rider" with a dimmed tail) while
// the bridge is loaded, i.e. during flash programming, verify and erase. It is
// clocked by the internal configuration oscillator (CFGMCLK, about 65 MHz).
// See docs/BRIDGE.md.

`timescale 1ns / 1ps
`default_nettype none

module eloader_bridge #(
    parameter [7:0] PROTOCOL_VERSION = 8'd1,
    parameter integer LED_DIV_BITS = 23  // running light step = 2^LED_DIV_BITS CFGMCLK cycles
) (
    output wire spi_cs_n,    // FCS_B
    output wire spi_mosi,    // D00_MOSI
    input  wire spi_miso,    // D01_DIN
    output wire spi_wp_n,    // D02 (held high: WP# / IO2)
    output wire spi_hold_n   // D03 (held high: HOLD# / RESET# / IO3)
`ifdef ELOADER_LEDS
    ,
    output wire [7:0] led    // user LEDs, active high
`endif
);

    localparam [31:0] ID_VALUE = {8'h45, 8'h4C, 8'h42, PROTOCOL_VERSION}; // "ELB" + version

    // ---------------------------------------------------------------- USER1: SPI
    wire tck;
    wire tdi1;
    wire sel1;
    wire shift1;

    BSCANE2 #(
        .JTAG_CHAIN(1)
    ) bscan_spi (
        .CAPTURE(),
        .DRCK(),
        .RESET(),
        .RUNTEST(),
        .SEL(sel1),
        .SHIFT(shift1),
        .TCK(tck),
        .TDI(tdi1),
        .TMS(),
        .UPDATE(),
        .TDO(spi_miso)
    );

    assign spi_cs_n   = ~(sel1 & shift1);
    assign spi_mosi   = tdi1;
    assign spi_wp_n   = 1'b1;
    assign spi_hold_n = 1'b1;

    // The flash clock pin (CCLK) is only reachable through STARTUPE2.
    // Note: the first 3 clock edges after start-up are swallowed while CCLK
    // switches to USRCCLKO; the loader sends a dummy transaction first.
    wire cfgmclk;

    STARTUPE2 #(
        .PROG_USR("FALSE"),
        .SIM_CCLK_FREQ(0.0)
    ) startup (
        .CFGCLK(),
        .CFGMCLK(cfgmclk),
        .EOS(),
        .PREQ(),
        .CLK(1'b0),
        .GSR(1'b0),
        .GTS(1'b0),
        .KEYCLEARB(1'b1),
        .PACK(1'b0),
        .USRCCLKO(tck),
        .USRCCLKTS(1'b0),
        .USRDONEO(1'b1),
        .USRDONETS(1'b1)
    );

    // ---------------------------------------------------------------- USER2: ID
    wire tdi2;
    wire sel2;
    wire shift2;
    wire capture2;
    reg  [31:0] id_shift = 32'd0;

    BSCANE2 #(
        .JTAG_CHAIN(2)
    ) bscan_id (
        .CAPTURE(capture2),
        .DRCK(),
        .RESET(),
        .RUNTEST(),
        .SEL(sel2),
        .SHIFT(shift2),
        .TCK(),
        .TDI(tdi2),
        .TMS(),
        .UPDATE(),
        .TDO(id_shift[0])
    );

    always @(posedge tck) begin
        if (sel2) begin
            if (capture2)
                id_shift <= ID_VALUE;
            else if (shift2)
                id_shift <= {tdi2, id_shift[31:1]};
        end
    end

`ifdef ELOADER_LEDS
    // ---------------------------------------------------------------- LEDs: running light
    // 65 MHz / 2^23 = about 7.7 steps per second; 14 steps make one sweep there and back.
    reg [LED_DIV_BITS-1:0] divider = {LED_DIV_BITS{1'b0}};
    reg [3:0]  step     = 4'd0;   // 0..13
    reg [2:0]  position = 3'd0;   // lit LED
    reg [2:0]  previous = 3'd0;   // dimmed tail
    reg [7:0]  pwm      = 8'd0;
    wire [3:0] next_down = 4'd13 - step;  // used for steps 7..13

    always @(posedge cfgmclk) begin
        divider <= divider + 1'b1;
        pwm     <= pwm + 8'd1;
        if (&divider) begin
            step     <= (step == 4'd13) ? 4'd0 : step + 4'd1;
            previous <= position;
            // Position for the next step: 0, 1, ... 7, 6, ... 1, 0, ...
            position <= (step < 4'd7) ? step[2:0] + 3'd1 : next_down[2:0];
        end
    end

    // Tail at 1/8 brightness.
    wire tail_on = (pwm[7:5] == 3'd0);
    genvar i;
    generate
        for (i = 0; i < 8; i = i + 1) begin : g_led
            assign led[i] = (position == i) || (tail_on && previous == i && previous != position);
        end
    endgenerate
`endif

endmodule

`default_nettype wire
