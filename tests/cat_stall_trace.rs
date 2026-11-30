// CAT-stall trace, timing-accurate: the machine advances via run_for_cycles
// (the CRTC, the frame-fly interrupts and the event machinery all run), and
// each frame is sampled for the keyboard-scan strokes, the frame-event far
// calls, the matrix-read results and the FDC dialogue — to pinpoint where
// the catalog listing stalls and why typed keys arrive as garbage.

use cpc_emu::dsk::Dsk;
use cpc_emu::runtime::{Runtime, LINE_T};

#[test]
#[ignore]
fn cat_stall_trace() {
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

    // Boot to READY (frame-aligned chunks).
    for _ in 0..600u32 {
        runtime.run_for_cycles(52 * LINE_T * 6);
    }
    println!("boot complete: acks={}", runtime.components.interrupts_ack);

    // Type CAT (two frames per press and per release).
    for (char_index, ch) in "CAT\n".chars().enumerate() {
        let s = ch.to_string();
        println!("=== typing char {char_index} ({s:?})");
        runtime.components.keyboard.press_text(&s);
        for frame in 0..2u32 {
            let before = runtime.components.registers.pc.get();
            runtime.run_for_cycles(52 * LINE_T);
            let log = std::mem::take(&mut runtime.components.io_log);
            let mut strokes = 0u32;
            let mut non_ff_matrix = 0u32;
            for (pc, port, value, _line, is_read) in log {
                let high = port >> 8;
                if high == 0xF6 && !is_read && (0x40..=0x49).contains(&value) {
                    strokes += 1;
                }
                if is_read && high == 0xF4 && value != 0xFF {
                    non_ff_matrix += 1;
                    println!("  t{char_index}f{frame}: non-FF matrix read value={value:02X} @ {pc:04X}");
                }
            }
            println!(
                "  t{char_index}f{frame}: strokes={strokes} non-ff-reads={non_ff_matrix} matrix(rows 2/6/7)={:02X} {:02X} {:02X}",
                runtime.components.keyboard.row(2),
                runtime.components.keyboard.row(6),
                runtime.components.keyboard.row(7),
            );
            let _ = before;
        }
        runtime.components.keyboard.release_text(&s);
        runtime.run_for_cycles(52 * LINE_T * 2);
    }

    // Trace the post-typing frames: the scan cadence, the event far calls,
    // and the FDC dialogue while the CAT runs (or stalls).
    runtime.components.debug_matrix_trace = true;
    for frame in 0..60u32 {
        let mut strokes = 0u32;
        let mut fdc = 0u32;
        let mut matrix_reads = 0u32;
        let mut non_ff = 0u32;
        let log = std::mem::take(&mut runtime.components.io_log);
        for (pc, port, value, _line, is_read) in log {
            let high = port >> 8;
            if high == 0xF6 && !is_read && (0x40..=0x49).contains(&value) {
                strokes += 1;
            }
            if is_read && high == 0xF4 {
                matrix_reads += 1;
                if value != 0xFF {
                    non_ff += 1;
                    println!("  f{frame}: non-FF matrix read value={value:02X} @ {pc:04X}");
                }
            }
            if matches!(high, 0xFA | 0xFB | 0xFD) {
                fdc += 1;
            }
        }
        println!("f{frame}: PC={:04X} strokes={strokes} matrix={matrix_reads} non-ff={non_ff} fdc={fdc}",
            runtime.components.registers.pc.get());
        let _ = matrix_reads;
    }
}
