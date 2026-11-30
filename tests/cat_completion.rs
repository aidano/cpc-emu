// CAT completion probe: boots, types CAT, runs 600 frames, and dumps the
// screen text (mode-2 decode via the OS font) plus a timeline of FDC
// activity and the event machinery's state, to see how far the listing
// gets and what it waits on.

use cpc_emu::dsk::Dsk;
use cpc_emu::runtime::{Runtime, LINE_T};

fn decode_screen_text(runtime: &Runtime, rom: &[u8]) -> Vec<String> {
    let mem = &runtime.components.mem;
    let mut lines = Vec::new();
    for row in 0..25u16 {
        let mut line = String::new();
        // Mode 1: 40 chars, 2 bytes per char per scanline (even/odd pixel
        // interleave, 2-bit inks), row stride 0x50, scanline stride 0x800.
        for col in 0..40usize {
            let mut glyph = [0u8; 8];
            for sl in 0..8usize {
                let base = 0xC000 + row * 0x50 + (sl as u16) * 0x800 + (col as u16) * 2;
                let b0 = mem.read_video_ram(base);
                let b1 = mem.read_video_ram(base + 1);
                let mut bits = 0u8;
                for n in 0..8usize {
                    let byte = if n % 2 == 0 { b0 } else { b1 };
                    let pair = n / 2; // 0..4, MSB-first 2-bit fields
                    let ink = (byte >> (6 - 2 * pair)) & 3;
                    if ink != 0 {
                        bits |= 0x80 >> n;
                    }
                }
                glyph[sl] = bits;
            }
            let mut ch = '?';
            for ascii in 32..127u16 {
                let base = 0x3900 + (ascii - 32) * 8;
                if usize::from(base + 8) <= rom.len() && rom[base as usize..base as usize + 8] == glyph {
                    ch = ascii as u8 as char;
                    break;
                }
            }
            if glyph == [0u8; 8] {
                ch = ' ';
            }
            line.push(ch);
        }
        lines.push(line.trim_end().to_string());
    }
    lines
}

#[test]
#[ignore]
fn cat_completion() {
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

    for _ in 0..600u32 {
        runtime.run_for_cycles(52 * LINE_T * 6);
    }
    for ch in "CAT\n".chars() {
        let s = ch.to_string();
        runtime.components.keyboard.press_text(&s);
        runtime.run_for_cycles(52 * LINE_T * 6);
        runtime.components.keyboard.release_text(&s);
        runtime.run_for_cycles(52 * LINE_T * 6);
    }

    // Per-frame timeline: FDC port activity and the event state.
    let mut last_fdc_frame = None;
    let mut fdc_frames = Vec::new();
    let rom_bytes = std::fs::read("roms/cpc6128.rom").unwrap();
    for frame in 0..600u32 {
        runtime.run_for_cycles(52 * LINE_T * 6);
        let log = std::mem::take(&mut runtime.components.io_log);
        let mut fdc = 0u32;
        for (_pc, port, _value, _line, _is_read) in log {
            if matches!(port >> 8, 0xFA | 0xFB) {
                fdc += 1;
            }
        }
        if fdc > 0 {
            fdc_frames.push(frame);
            last_fdc_frame = Some(frame);
        }
        if frame % 40 == 0 {
            let m = &runtime.components.mem;
            println!(
                "f{frame}: B5F={:02X} B66={:02X} B67={:02X} sync(B8BD)={:02X}{:02X} B8B9={:02X}{:02X} B8BB={:02X}{:02X} motor={} fdc_acc={} mode={}",
                m.read(0xBE5F),
                m.read(0xBE66),
                m.read(0xBE67),
                m.read(0xB8BD),
                m.read(0xB8BE),
                m.read(0xB8B9),
                m.read(0xB8BA),
                m.read(0xB8BB),
                m.read(0xB8BC),
                runtime.components.fdc.motor,
                fdc_frames.len(),
                runtime.components.gate_array.mode
            );
        }
        if frame == 100 || frame == 300 {
            println!("--- screen at f{frame} (mode {}):", runtime.components.gate_array.mode);
            for line in decode_screen_text(&runtime, &rom_bytes) {
                if !line.trim().is_empty() {
                    println!("|{line}|");
                }
            }
        }
    }
    println!("last FDC frame: {last_fdc_frame:?}, fdc-active frames: {fdc_frames:?}");

    let rom_bytes = std::fs::read("roms/cpc6128.rom").unwrap();
    for line in decode_screen_text(&runtime, &rom_bytes) {
        if !line.trim().is_empty() {
            println!("|{line}|");
        }
    }
}
