// Boot-sequence trace, timing-accurate: the firmware initialises against
// the real interrupt cadence (the frame-fly event machinery, the ROM walk,
// the AMSDOS install). Frame-aligned run_for_cycles chunks keep the CRTC,
// the interrupts and the event dispatch live while the probe samples.

use cpc_emu::dsk::Dsk;
use cpc_emu::runtime::{Runtime, LINE_T};

#[test]
#[ignore]
fn boot_trace() {
    let mut runtime = Runtime::default();
    let rom = std::fs::read("roms/cpc6128.rom").expect("roms/cpc6128.rom missing");
    runtime.load_rom_from_bytes(&rom);
    let amsdos = std::fs::read("roms/amsdos.rom").expect("roms/amsdos.rom missing");
    let mut expansion = [0u8; 0x4000];
    expansion.copy_from_slice(&amsdos);
    runtime.load_expansion_rom_into_slot(&expansion, 7);
    let dsk_bytes = std::fs::read("dsk/Gryzor (1987)(Ocean Software).dsk").expect("dsk missing");
    let dsk = Dsk::init_from_bytes(&dsk_bytes).expect("dsk parses");
    runtime.insert_disk(Some(dsk));

    let mut prev_rom = runtime.components.mem.upper_rom_number;
    let mut prev_ack = 0u32;
    let mut ack_frames: Vec<u32> = Vec::new();
    let mut iff1_prev = runtime.components.registers.iff1;
    let mut iff1_log: Vec<(u32, u16, bool)> = Vec::new();
    let mut far_calls_total = 0u32;
    let mut first_far_call_frame: Option<u32> = None;
    let mut scan_stroke_frames: Vec<u32> = Vec::new();
    let mut last_scan_frame: Option<u32> = None;

    let mut frame = 0u32;
    let mut line_in_frame = 0u32;
    while frame < 900u32 {
        let pc_before = runtime.components.registers.pc.get();
        if pc_before == 0x0008 {
            far_calls_total += 1;
            if first_far_call_frame.is_none() {
                first_far_call_frame = Some(frame);
            }
        }
        runtime.run_for_cycles(LINE_T);
        line_in_frame += 1;
        if line_in_frame >= 312 {
            line_in_frame = 0;
        } else {
            continue;
        }

        if runtime.components.mem.upper_rom_number != prev_rom {
            prev_rom = runtime.components.mem.upper_rom_number;
            println!("frame {frame}: upper ROM select -> {prev_rom} (pc={pc_before:04X})");
        }
        if runtime.components.interrupts_ack != prev_ack {
            prev_ack = runtime.components.interrupts_ack;
            ack_frames.push(frame);
        }
        if runtime.components.registers.iff1 != iff1_prev {
            iff1_prev = runtime.components.registers.iff1;
            iff1_log.push((frame, pc_before, iff1_prev));
        }

        // The keyboard scan's line-select strokes from the I/O ring: the
        // frame event's port-C dance (0x40-0x49 with the read strobe).
        let log = std::mem::take(&mut runtime.components.io_log);
        let mut strokes_this_frame = 0u32;
        for (_pc, port, value, _line, is_read) in log {
            if !is_read && (port >> 8) == 0xF6 && (0x40..=0x49).contains(&value) {
                strokes_this_frame += 1;
            }
        }
        if strokes_this_frame > 0 {
            scan_stroke_frames.push(frame);
            last_scan_frame = Some(frame);
        }

        frame += 1;
    }

    println!("boot complete: acks={prev_ack}");
    println!("RST-08h far calls: total={far_calls_total} first-frame={first_far_call_frame:?}");
    println!("keyboard-scan frames: count={} first={:?} last={last_scan_frame:?}",
        scan_stroke_frames.len(), scan_stroke_frames.first());
    // The gaps between consecutive scan frames: a healthy frame event scans
    // every frame; gaps reveal the dispatch going quiet.
    let gaps: Vec<u32> = scan_stroke_frames
        .windows(2)
        .map(|w| w[1] - w[0])
        .collect();
    let mut gap_hist: Vec<(u32, usize)> = Vec::new();
    for gap in gaps {
        match gap_hist.iter_mut().find(|(g, _)| *g == gap) {
            Some((_, count)) => *count += 1,
            None => gap_hist.push((gap, 1)),
        }
    }
    gap_hist.sort();
    println!("scan-frame gaps histogram (gap: count):");
    for (gap, count) in gap_hist {
        println!("  {gap}: {count}");
    }
    println!("IFF1 transitions (frame, pc, new state), first 20:");
    for (i, (frame, pc, state)) in iff1_log.iter().enumerate().take(20) {
        let _ = i;
        println!("  frame {frame}: pc={pc:04X} iff1={state}");
    }
    println!("interrupt acks, first 12 frames:");
    for (i, frame) in ack_frames.iter().enumerate().take(12) {
        let _ = i;
        println!("  ack at frame {frame}");
    }
}
