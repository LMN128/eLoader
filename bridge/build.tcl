# SPDX-License-Identifier: GPL-3.0-only
# Copyright (c) 2026 Jan Kucera / LMN128
#
# Builds the eLeMeNt Loader bridge bitstreams (Vivado 2026.1 or newer, batch mode).
#
# Usage (from any directory):
#   vivado -mode batch -source bridge/build.tcl -tclargs all
#   vivado -mode batch -source bridge/build.tcl -tclargs a100t_484
#   vivado -mode batch -source bridge/build.tcl -tclargs a100t_484 project   ;# also create an .xpr to inspect
#   vivado -mode batch -source bridge/build.tcl -tclargs rcx                 ;# RetroCoreX (LEDs + NOR flash)
#
# Output: bridge/bin/<variant>.bin (raw bitstream, loaded by eloader over JTAG)
#         bridge/build/<variant>/   (reports, generated XDC, .bit, optional project) – not tracked by git
#
# The flash pins are the dedicated configuration pins, so they are looked up from
# the package (PIN_FUNC) instead of being listed per board.

set script_dir [file dirname [file normalize [info script]]]

# variant -> FPGA part (speed grade -1 also runs on -2 parts)
set VARIANTS [dict create \
    a35t_256  xc7a35tftg256-1  \
    a50t_256  xc7a50tftg256-1  \
    a100t_256 xc7a100tftg256-1 \
    a100t_484 xc7a100tfgg484-1 \
    a200t_484 xc7a200tfbg484-1 \
    s50_484   xc7s50fgga484-1  \
    rcx       xc7a100tfgg484-1 \
]

# Board specific extras (RTL defines + pins), see docs/BRIDGE.md:
#   ELOADER_LEDS  running light on eight user LEDs (led[0..7], active high)
#   ELOADER_NOR   parallel x16 NOR flash on USER3 (SRAM on the same bus held deselected)
# rcx: RetroCoreX 1.2 (KiCad 42-LMN-RetroCoreX_1_2: LED0..7, FLASH1 SST39VF3201C, RAM1)
set VARIANT_DEFINES [dict create \
    rcx {ELOADER_LEDS ELOADER_NOR} \
]
set VARIANT_PINS [dict create \
    rcx {
        led[0] P20  led[1] U21  led[2] P19  led[3] R19
        led[4] T20  led[5] W21  led[6] W22  led[7] N15
        nor_a[0] W6   nor_a[1] W5   nor_a[2] U6   nor_a[3] V5
        nor_a[4] R6   nor_a[5] T6   nor_a[6] Y6   nor_a[7] AA6
        nor_a[8] V7   nor_a[9] W7   nor_a[10] AB7 nor_a[11] AB6
        nor_a[12] V9  nor_a[13] V8  nor_a[14] AA8 nor_a[15] AB8
        nor_a[16] Y8  nor_a[17] Y7  nor_a[18] W9  nor_a[19] Y9
        nor_a[20] U7
        nor_dq[0] W2  nor_dq[1] U3  nor_dq[2] V3  nor_dq[3] AA1
        nor_dq[4] Y2  nor_dq[5] AB1 nor_dq[6] AB2 nor_dq[7] AB3
        nor_dq[8] T1  nor_dq[9] R2  nor_dq[10] U1 nor_dq[11] R3
        nor_dq[12] W1 nor_dq[13] Y1 nor_dq[14] U2 nor_dq[15] V2
        nor_ce_n T5   nor_oe_n R4   nor_we_n T4   nor_wp_n T3
        nor_ryby U5
        ram_ce_n W4   ram_oe_n AA3  ram_we_n AB5  ram_lb_n Y3  ram_ub_n AA5
    } \
]

# Bank 14 (configuration bank) I/O voltage on all supported boards.
set IO_STANDARD LVCMOS33
set CONFIG_VOLTAGE 3.3

# port -> PIN_FUNC pattern of the dedicated configuration pin
set PIN_FUNCS [list \
    spi_cs_n   {*_FCS_B_*}    \
    spi_mosi   {*_D00_MOSI_*} \
    spi_miso   {*_D01_DIN_*}  \
    spi_wp_n   {*_D02_*}      \
    spi_hold_n {*_D03_*}      \
]

proc find_pin {pattern} {
    set pins [get_package_pins -quiet -filter "PIN_FUNC =~ \"$pattern\""]
    if {[llength $pins] != 1} {
        error "expected exactly one package pin for $pattern, found: $pins"
    }
    return [lindex $pins 0]
}

# Vivado helper processes fail on paths with spaces (e.g. "OneDrive - Company"),
# so every variant is built in a temporary folder without spaces and the results
# are copied back to bridge/build/<variant> and bridge/bin.
proc work_root {} {
    foreach var {TEMP TMP} {
        if {[info exists ::env($var)] && [string first " " $::env($var)] < 0} {
            return [file join [file normalize $::env($var)] eloader_bridge]
        }
    }
    if {$::tcl_platform(platform) eq "windows"} {
        return "C:/eloader_bridge_tmp"
    }
    return "/tmp/eloader_bridge"
}

proc build_variant {name part make_project} {
    global script_dir IO_STANDARD CONFIG_VOLTAGE PIN_FUNCS VARIANT_DEFINES VARIANT_PINS
    set defines [expr {[dict exists $VARIANT_DEFINES $name] ? [dict get $VARIANT_DEFINES $name] : {}}]
    set extra_pins [expr {[dict exists $VARIANT_PINS $name] ? [dict get $VARIANT_PINS $name] : {}}]
    puts "=== eloader bridge: $name ($part) ==="
    set out_dir [file join $script_dir build $name]
    file delete -force $out_dir
    file mkdir $out_dir
    set work [file join [work_root] $name]
    file delete -force $work
    file mkdir $work
    puts "Work folder: $work"
    # Vivado writes its .Xil scratch folder into the current directory; keep it out of OneDrive.
    cd $work
    set rtl [file join $work eloader_bridge.v]
    file copy -force [file join $script_dir rtl eloader_bridge.v] $rtl

    # ---- synthesis (non-project flow, fresh in-memory project per variant)
    create_project -in_memory -part $part
    read_verilog [list $rtl]
    set synth_args [list -top eloader_bridge -part $part -flatten_hierarchy rebuilt]
    foreach d $defines {
        lappend synth_args -verilog_define $d
    }
    synth_design {*}$synth_args

    # ---- constraints, generated from the package pinout
    set xdc [file join $work pins.xdc]
    set f [open $xdc w]
    puts $f "# Generated by bridge/build.tcl for $part"
    foreach {port pattern} $PIN_FUNCS {
        set pin [find_pin $pattern]
        puts $f "set_property -dict {PACKAGE_PIN $pin IOSTANDARD $IO_STANDARD} \[get_ports $port\]"
    }
    foreach {port pin} $extra_pins {
        puts $f "set_property -dict {PACKAGE_PIN $pin IOSTANDARD $IO_STANDARD} \[get_ports {$port}\]"
    }
    if {"ELOADER_LEDS" in $defines} {
        puts $f "create_clock -name cfgmclk -period 15.000 \[get_pins -hierarchical -filter {NAME =~ *startup/CFGMCLK}\]"
        puts $f "set_false_path -to \[get_ports {led\[*\]}\]"
    }
    if {"ELOADER_NOR" in $defines} {
        # RY/BY# is open drain; bus timing is set by TCK clock counts, not by STA.
        puts $f "set_property PULLUP TRUE \[get_ports nor_ryby\]"
        puts $f "set_false_path -to \[get_ports {nor_* ram_*}\]"
        puts $f "set_false_path -from \[get_ports {nor_dq\[*\] nor_ryby}\]"
    }
    puts $f "set_property CFGBVS VCCO \[current_design\]"
    puts $f "set_property CONFIG_VOLTAGE $CONFIG_VOLTAGE \[current_design\]"
    puts $f "set_property BITSTREAM.GENERAL.COMPRESS TRUE \[current_design\]"
    puts $f "set_property BITSTREAM.CONFIG.UNUSEDPIN PULLNONE \[current_design\]"
    puts $f "create_clock -name tck -period 50.000 \[get_pins -hierarchical -filter {NAME =~ *bscan_spi/TCK}\]"
    puts $f "set_false_path -to \[get_ports {spi_cs_n spi_mosi spi_wp_n spi_hold_n}\]"
    puts $f "set_false_path -from \[get_ports spi_miso\]"
    close $f
    read_xdc [list $xdc]

    # ---- implementation
    # opt_design fails in Vivado 2026.1 with an empty "Synth 20-411" on this tiny design;
    # it is not needed (47 cells), so a failure is reported and the flow continues.
    if {[catch {opt_design} err]} {
        puts "WARNING: opt_design failed ($err) - continuing without logic optimization"
    }
    place_design
    route_design
    report_utilization -file [file join $work utilization.rpt]
    report_timing_summary -file [file join $work timing.rpt]
    report_io -file [file join $work io.rpt]
    report_drc -file [file join $work drc.rpt]
    write_bitstream -force -bin_file [file join $work eloader_bridge_$name.bit]
    close_design
    close_project

    # ---- copy results back
    foreach f [glob -directory $work *] {
        file copy -force $f $out_dir
    }
    file mkdir [file join $script_dir bin]
    file copy -force [file join $work eloader_bridge_$name.bin] [file join $script_dir bin $name.bin]

    # ---- optional project for inspection in the Vivado GUI (sources inside the project folder)
    if {$make_project} {
        set prj_dir [file join $out_dir project]
        create_project -force eloader_bridge_$name $prj_dir -part $part
        add_files -norecurse [list [file join $script_dir rtl eloader_bridge.v]]
        add_files -fileset constrs_1 -norecurse [list [file join $out_dir pins.xdc]]
        set_property top eloader_bridge [current_fileset]
        if {[llength $defines] > 0} {
            set_property verilog_define $defines [current_fileset]
        }
        close_project
        puts "Project: [file join $prj_dir eloader_bridge_$name.xpr]"
    }
    cd [work_root]
    file delete -force $work
    puts "=== $name done: [file join $script_dir bin $name.bin] ==="
}

# ---- argument handling
set target [expr {[llength $argv] > 0 ? [lindex $argv 0] : "all"}]
set make_project [expr {[lsearch -exact $argv project] >= 0}]

if {$target eq "all"} {
    set names [dict keys $VARIANTS]
} elseif {[dict exists $VARIANTS $target]} {
    set names [list $target]
} else {
    error "unknown variant '$target'; known: all [dict keys $VARIANTS]"
}

# Remove leftovers of earlier (failed) runs: temp work folders and Vivado scratch files.
proc cleanup_temp {} {
    global script_dir
    catch {cd $script_dir}
    file delete -force [work_root]
    foreach leftover {.Xil clockInfo.txt vivado_*.backup.log vivado_pid*.str usage_statistics_webtalk.html usage_statistics_webtalk.xml} {
        foreach f [glob -nocomplain -directory $script_dir $leftover] {
            file delete -force $f
        }
    }
}

cleanup_temp
set failed [catch {
    foreach name $names {
        build_variant $name [dict get $VARIANTS $name] $make_project
    }
} err opts]
# Always clean up, also after an error.
cleanup_temp
if {$failed} {
    return -options $opts $err
}
puts "All done."
