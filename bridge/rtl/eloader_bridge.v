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
//
// Optional (define ELOADER_NOR, RetroCoreX): access to a parallel x16 NOR flash
// (SST39VF160x/320x) through USER3. The SRAM sharing its bus is held deselected.
//
//   USER3 (IR 0x22)  48-bit command register. Shifted in (LSB first):
//                      [3:0]   op   0 NOP, 1 SET_ADDR, 2 READ (at the address
//                                   counter, then +1), 3 WRITE (one bus write of
//                                   data to addr), 4 PROGRAM (555/AA, 2AA/55,
//                                   555/A0, then data to the address counter, +1)
//                      [27:4]  addr (word address, A0..A20 used)
//                      [43:28] data
//                    The operation starts in Update-DR and runs on TCK, so the
//                    loader clocks TCK in Run-Test/Idle until it is done
//                    (read 8, write 8, program 32 clocks).
//                    Captured (shifted out): [15:0] last read word, [16] RY/BY#,
//                    [17] busy, [47:32] 0x4E52 ("NR", NOR interface present).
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
`ifdef ELOADER_NOR
    ,
    output reg  [20:0] nor_a    = 21'd0,
    inout  wire [15:0] nor_dq,
    output reg         nor_ce_n = 1'b1,
    output reg         nor_oe_n = 1'b1,
    output reg         nor_we_n = 1'b1,
    output wire        nor_wp_n,     // held high: boot blocks unprotected
    input  wire        nor_ryby,     // open drain, pulled up in the FPGA
    output wire        ram_ce_n,     // SRAM on the same bus: deselected
    output wire        ram_oe_n,
    output wire        ram_we_n,
    output wire        ram_lb_n,
    output wire        ram_ub_n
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

`ifdef ELOADER_NOR
    // ---------------------------------------------------------------- USER3: NOR flash
    assign nor_wp_n = 1'b1;
    assign ram_ce_n = 1'b1;
    assign ram_oe_n = 1'b1;
    assign ram_we_n = 1'b1;
    assign ram_lb_n = 1'b1;
    assign ram_ub_n = 1'b1;

    localparam [3:0] OP_NOP = 4'd0, OP_SET_ADDR = 4'd1, OP_READ = 4'd2,
                     OP_WRITE = 4'd3, OP_PROGRAM = 4'd4;
    localparam [15:0] NOR_MAGIC = 16'h4E52;  // "NR"

    wire tdi3, sel3, shift3, capture3, update3;
    reg  [47:0] dr3 = 48'd0;

    BSCANE2 #(
        .JTAG_CHAIN(3)
    ) bscan_nor (
        .CAPTURE(capture3),
        .DRCK(),
        .RESET(),
        .RUNTEST(),
        .SEL(sel3),
        .SHIFT(shift3),
        .TCK(),
        .TDI(tdi3),
        .TMS(),
        .UPDATE(update3),
        .TDO(dr3[0])
    );

    reg  [15:0] dq_out  = 16'd0;
    reg         dq_oe   = 1'b0;
    reg  [15:0] rdata   = 16'd0;
    reg  [20:0] addr    = 21'd0;   // address counter
    reg  [20:0] w_addr  = 21'd0;   // address / data of a single WRITE
    reg  [15:0] w_data  = 16'd0;
    reg         prog_seq = 1'b0;    // WRITE cycles belong to a PROGRAM sequence
    reg  [1:0]  w_index = 2'd0;    // PROGRAM: cycle 0..3
    reg  [2:0]  phase   = 3'd0;
    reg  [1:0]  state   = 2'd0;

    localparam [1:0] S_IDLE = 2'd0, S_READ = 2'd1, S_WRITE = 2'd2;

    assign nor_dq = dq_oe ? dq_out : 16'bz;

    wire busy = (state != S_IDLE);

    // Bus cycle of a PROGRAM sequence.
    reg [20:0] seq_addr;
    reg [15:0] seq_data;
    always @(*) begin
        case (w_index)
            2'd0:    begin seq_addr = 21'h555; seq_data = 16'h00AA; end
            2'd1:    begin seq_addr = 21'h2AA; seq_data = 16'h0055; end
            2'd2:    begin seq_addr = 21'h555; seq_data = 16'h00A0; end
            default: begin seq_addr = addr;    seq_data = w_data;   end
        endcase
    end

    always @(posedge tck) begin
        // Command register.
        if (sel3) begin
            if (capture3)
                dr3 <= {NOR_MAGIC, 14'd0, busy, nor_ryby, rdata};
            else if (shift3)
                dr3 <= {tdi3, dr3[47:1]};
        end

        case (state)
            S_IDLE: begin
                phase <= 3'd0;
                if (sel3 && update3) begin
                    case (dr3[3:0])
                        OP_SET_ADDR: addr <= dr3[24:4];
                        OP_READ: state <= S_READ;
                        OP_WRITE: begin
                            w_addr  <= dr3[24:4];
                            w_data  <= dr3[43:28];
                            prog_seq <= 1'b0;
                            state   <= S_WRITE;
                        end
                        OP_PROGRAM: begin
                            w_data  <= dr3[43:28];
                            w_index <= 2'd0;
                            prog_seq <= 1'b1;
                            state   <= S_WRITE;
                        end
                        default: ;
                    endcase
                end
            end

            // Read: address, CE#, OE# for 6 clocks (200 ns at 30 MHz, tAA = 70 ns), sample.
            S_READ: begin
                phase <= phase + 3'd1;
                case (phase)
                    3'd0: begin nor_a <= addr; nor_ce_n <= 1'b0; nor_oe_n <= 1'b0; end
                    3'd6: begin
                        rdata    <= nor_dq;
                        nor_ce_n <= 1'b1;
                        nor_oe_n <= 1'b1;
                        addr     <= addr + 21'd1;
                        state    <= S_IDLE;
                    end
                    default: ;
                endcase
            end

            // Write: address/data/CE# set up, WE# low for 3 clocks, hold 2 clocks.
            S_WRITE: begin
                phase <= phase + 3'd1;
                case (phase)
                    3'd0: begin
                        nor_a    <= prog_seq ? seq_addr : w_addr;
                        dq_out   <= prog_seq ? seq_data : w_data;
                        dq_oe    <= 1'b1;
                        nor_ce_n <= 1'b0;
                    end
                    3'd1: nor_we_n <= 1'b0;
                    3'd4: nor_we_n <= 1'b1;
                    3'd6: begin
                        nor_ce_n <= 1'b1;
                        dq_oe    <= 1'b0;
                        phase    <= 3'd0;
                        if (prog_seq && w_index != 2'd3) begin
                            w_index <= w_index + 2'd1;
                        end else begin
                            if (prog_seq)
                                addr <= addr + 21'd1;
                            state <= S_IDLE;
                        end
                    end
                    default: ;
                endcase
            end

            default: state <= S_IDLE;
        endcase
    end
`endif

endmodule

`default_nettype wire
