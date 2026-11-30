#![cfg(feature = "gui")]

// Ground-truth probe for raster-effect games: boots Gryzor to its title
// screen, then dumps consecutive rendered frames as PNGs plus a per-frame
// diff of the video-relevant registers (CRTC file, gate-array mode/palette),
// so mid-frame reprogramming is visible alongside the pictures.

use cpc_emu::dsk::Dsk;
use cpc_emu::runtime::IRQ_PERIOD;
use cpc_emu::runtime::Runtime;

fn run_frames(runtime: &mut Runtime, frames: usize) {
    for _ in 0..frames {
        runtime.run_for_cycles(IRQ_PERIOD * 6);
    }
}

fn type_text(runtime: &mut Runtime, text: &str) {
    for ch in text.chars() {
        let s = ch.to_string();
        runtime.components.keyboard.press_text(&s);
        run_frames(runtime, 2);
        runtime.components.keyboard.release_text(&s);
        run_frames(runtime, 2);
    }
}


fn decode_screen_text(mem: &cpc_emu::memory::Memory, rom: &[u8]) -> Vec<String> {
    let mut lines = Vec::new();
    for row in 0..25u16 {
        let mut line = String::new();
        for col in 0..40usize {
            let mut glyph = [0u8; 8];
            for sl in 0..8usize {
                let b0 = mem.read_video_ram(0xC000 + row * 0x50 + (sl as u16) * 0x800 + (col as u16) * 2);
                let b1 = mem.read_video_ram(0xC000 + row * 0x50 + (sl as u16) * 0x800 + (col as u16) * 2 + 1);
                let mut bits = 0u8;
                for n in 0..8usize {
                    let byte = if n < 4 { b0 } else { b1 };
                    let in_pixel = n % 4;
                    let pen = (((byte >> (3 - in_pixel)) & 1) << 1) | ((byte >> (7 - in_pixel)) & 1);
                    if pen != 0 {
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
fn gryzor_title_probe() {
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

    let mut prev_crtc = runtime.components.crtc.registers;
    let mut prev_mode = runtime.components.gate_array.mode;
    let mut prev_pens = runtime.components.gate_array.pens;
    let mut prev_border = runtime.components.gate_array.border;
    // Boot to READY, then decode the boot banner rows straight from VRAM
    // (mode 2: one byte per character per scanline, MSB first) and compare
    // with the rendered canvas. The 80-column line is viewed through the
    // R1=40 window, so columns 20-59 are the visible ones.
    run_frames(&mut runtime, 600);
    let rom = std::fs::read("roms/cpc6128.rom").unwrap();
    println!("boot-end screen text:");
    for line in decode_screen_text(&runtime.components.mem, &rom).iter().take(6) {
        println!("|{line}|");
    }
    {
        let mut frame = cpc_emu::video::Frame::new(1, 1);
        runtime.components.video.present(&mut frame);
        let paper: (u8, u8, u8) = (0, 0, 127);
        for row in 3..5u16 {
            let mut mem_profile = Vec::new();
            let mut canvas_profile = Vec::new();
            for scan in 0..8u16 {
                let mut ink = 0;
                for col in 0..40u16 {
                    for half in 0..2u16 {
                        let b = runtime.components.mem.read_video_ram(
                            0xC000 + row * 0x50 + scan * 0x800 + col * 2 + half,
                        );
                        for n in 0..4u16 {
                            let pen = (((b >> (3 - n)) & 1) << 1) | ((b >> (7 - n)) & 1);
                            if pen != 0 { ink += 1; }
                        }
                    }
                }
                mem_profile.push(ink);
                let mut can_ink = 0;
                for x in 0..frame.width {
                    let (r, g, b) = frame.pixel(64 + x, row * 8 + scan);
                    if (r, g, b) != paper { can_ink += 1; }
                }
                canvas_profile.push(can_ink);
            }
            println!("row {row} ink/scanline: memory={mem_profile:?} canvas={canvas_profile:?}");
        }
    }
    run_frames(&mut runtime, 60);
    type_text(&mut runtime, "CAT\n");
    // Capture a burst of frames during the CAT listing: the update glitch
    // the host sees is visible here.
    for frame in 0..200u32 {
        run_frames(&mut runtime, 1);
        let log = std::mem::take(&mut runtime.components.io_log);
        for (pc, port, value, line, is_read) in log {
            let high = port >> 8;
            if high & 0x40 == 0 && matches!(high & 3, 0 | 1) {
                let reg = if high & 3 == 0 { value } else { runtime.components.crtc.reg_select };
                if matches!(reg, 0 | 1 | 6 | 9) {
                    let kind = if high & 3 == 0 { "sel" } else { "val" };
                    println!("cat frame {frame}: line={line:03X} {} R{reg}={value:02X} @ {:04X}", kind, pc);
                }
            }
        }
        if frame >= 20 && frame % 8 == 0 {
            capture_frame(&mut runtime, 200 + frame, &mut prev_crtc, &mut prev_mode, &mut prev_pens, &mut prev_border);
        }
        if frame == 32 {
            // Ink profiles for banner rows 3-4 at the squashed frame: the
            // canvas per scanline vs memory per scanline.
            let mut frame = cpc_emu::video::Frame::new(1, 1);
            runtime.components.video.present(&mut frame);
            let paper: (u8, u8, u8) = (0, 0, 127);
            for row in 3..5u16 {
                let mut mem_profile = Vec::new();
                let mut canvas_profile = Vec::new();
                for scan in 0..8u16 {
                    let mut ink = 0;
                    for col in 0..40u16 {
                        for half in 0..2u16 {
                            let b = runtime.components.mem.read_video_ram(
                                0xC000 + row * 0x50 + scan * 0x800 + col * 2 + half,
                            );
                            for n in 0..4u16 {
                                let pen = (((b >> (3 - n)) & 1) << 1) | ((b >> (7 - n)) & 1);
                                if pen != 0 { ink += 1; }
                            }
                        }
                    }
                    mem_profile.push(ink);
                    let mut can_ink = 0;
                    for x in 0..frame.width {
                        let (r, g, b) = frame.pixel(64 + x, row * 8 + scan);
                        if (r, g, b) != paper { can_ink += 1; }
                    }
                    canvas_profile.push(can_ink);
                }
                println!("squash row {row} ink/scan: memory={mem_profile:?} canvas={canvas_profile:?}");
            }
        }
    }
    type_text(&mut runtime, "RUN\"GRYZOR\n");

    // Diagnostic: where in the raster does the firmware place its CRTC
    // writes during the CAT listing? (Its scroll reprograms R12/R13.)
    for frame in 0..400u32 {
        run_frames(&mut runtime, 1);
        if frame >= 60 {
            let log = std::mem::take(&mut runtime.components.io_log);
            for (pc, port, value, line, is_read) in log {
                let high = port >> 8;
                if high & 0x40 == 0 && matches!(high & 3, 0 | 1) {
                    let kind = if high & 3 == 0 { "sel" } else { "val" };
                    println!("cat frame {frame}: line={line:03X} {:04X} {}={value:02X} @ {:04X}", port, kind, pc);
                }
            }
        }
        // A burst of CAT-listing frames to catch the update glitch.
        if frame >= 40 && frame < 90 && frame % 4 == 0 {
            capture_frame(&mut runtime, 100 + frame, &mut prev_crtc, &mut prev_mode, &mut prev_pens, &mut prev_border);
        }
    }

    // The loader picture, then the title: watch the shape registers across
    // the whole load, and dump CRTC port traffic around the transition.
    let mut prev = [0u8; 16];
    for frame in 0..2700u32 {
        run_frames(&mut runtime, 1);
        let regs = runtime.components.crtc.registers;
        for r in [1usize, 6, 7, 9, 12, 13] {
            if regs[r] != prev[r] {
                println!("frame {frame}: R{r} = {:02X} (was {:02X})", regs[r], prev[r]);
            }
        }
        prev = regs;
        // Dump the port-write trail in the title-init window.
        if frame >= 2450 {
            let log = std::mem::take(&mut runtime.components.io_log);
            for (pc, port, value, line, is_read) in log {
                let kind = match (port >> 8) & 3 {
                    0 => "sel",
                    1 => "val",
                    _ => "   ",
                };
                println!("frame {frame}: line={line:03X} {:04X} {}={value:02X} @ {:04X}", port, kind, pc);
            }
        }
    }

    // The CRTC's write trail: shape/base registers around the title init.
    println!("CRTC shape writes (reg:value, R1/R6/R7/R9/R12/R13):");
    for (reg, value) in runtime.components.crtc.writes.iter() {
        if matches!(reg, 1 | 6 | 7 | 9 | 12 | 13) {
            print!(" R{reg}={value:02X}");
        }
    }
    println!();
    println!("final registers: {:?}", runtime.components.crtc.registers);

    std::fs::create_dir_all("/tmp/opencode/probe").unwrap();
    for frame in 0..6 {
        run_frames(&mut runtime, 1);
        capture_frame(&mut runtime, frame, &mut prev_crtc, &mut prev_mode, &mut prev_pens, &mut prev_border);
    }
    // Twenty seconds later: has the title's animation settled?
    run_frames(&mut runtime, 1000);
    for frame in 6..8 {
        run_frames(&mut runtime, 1);
        capture_frame(&mut runtime, frame, &mut prev_crtc, &mut prev_mode, &mut prev_pens, &mut prev_border);
    }

    // Start the game (Space at the menu) and run into the in-game screen.
    type_text(&mut runtime, " \n");
    let mut prev = [0u8; 16];
    for frame in 0..1200u32 {
        run_frames(&mut runtime, 1);
        let regs = runtime.components.crtc.registers;
        for r in [0usize, 1, 2, 6, 7, 9, 12, 13] {
            if regs[r] != prev[r] {
                println!("ingame frame {frame}: R{r} = {:02X} (was {:02X})", regs[r], prev[r]);
            }
        }
        prev = regs;
        // Drain the I/O trail per frame from here on, tagged with the frame.
        let log = std::mem::take(&mut runtime.components.io_log);
        for (pc, port, value, line, is_read) in log {
            let kind = match (port >> 8) & 3 {
                0 => "sel",
                1 => "val",
                _ => "   ",
            };
            println!("ingame frame {frame}: line={line:03X} {:04X} {}={value:02X} @ {:04X}", port, kind, pc);
        }
        if frame == 600 || frame == 1199 {
            capture_frame(&mut runtime, 10 + frame / 100, &mut prev_crtc, &mut prev_mode, &mut prev_pens, &mut prev_border);
            // Condense the drawing frame's per-line trace into bands.
            let trace = &runtime.components.video.per_line_trace;
            let mut bands = String::new();
            let mut i = 0;
            while i < trace.len() {
                let start = i;
                let key = (trace[i].1, trace[i].2, trace[i].3, trace[i].4, trace[i].5);
                while i < trace.len() && (trace[i].1, trace[i].2, trace[i].3, trace[i].4, trace[i].5) == key {
                    i += 1;
                }
                bands.push_str(&format!(
                    "[L{}-{} m{} r1={} w={:03X} p={:04X}{}]",
                    trace[start].0, trace[i - 1].0, key.0, key.1, key.2, key.3,
                    if key.4 { "" } else { " b" }
                ));
            }
            println!("ingame bands (frame {frame}): {bands}");
            println!("ingame regs: {:?}", runtime.components.crtc.registers);
            println!("ingame mode/pens: {} {:02X?}", runtime.components.gate_array.mode, runtime.components.gate_array.pens);
        }
    }
}

fn capture_frame(
    runtime: &mut Runtime,
    frame: u32,
    prev_crtc: &mut [u8; 16],
    prev_mode: &mut u8,
    prev_pens: &mut [u8; 16],
    prev_border: &mut u8,
) {
    let crtc = &runtime.components.crtc.registers;
    let ga = &runtime.components.gate_array;
        let mut changes = String::new();
        for r in 0..16 {
            if crtc[r] != prev_crtc[r] {
                changes.push_str(&format!(" R{r}:{:02X}->{:02X}", prev_crtc[r], crtc[r]));
            }
        }
        if ga.mode != *prev_mode {
            changes.push_str(&format!(" mode:{}->{}", *prev_mode, ga.mode));
        }
        if ga.pens != *prev_pens {
            changes.push_str(" pens-changed");
        }
        if ga.border != *prev_border {
            changes.push_str(&format!(" border:{:02X}->{:02X}", *prev_border, ga.border));
        }
        println!("frame {frame}: PC={:04X}{}", runtime.components.registers.pc.get(), changes);
        *prev_crtc = *crtc;
        *prev_mode = ga.mode;
        *prev_pens = ga.pens;
        *prev_border = ga.border;

        let mut out = cpc_emu::video::Frame::new(1, 1);
        runtime.components.video.present(&mut out);
        let image = image::RgbaImage::from_raw(out.width as u32, out.height as u32, out.rgba.clone()).unwrap();
        image
            .save(format!("/tmp/opencode/probe/title-{frame}.png"))
            .unwrap();

        if frame == 0 {

            // Decode the score column (chars 0-5, rows 3-12) from both pages
            // using the r1=32 layout (0x40-byte row stride, 0x800 per
            // scanline, 2 bytes per char) and the OS ROM font.
            let rom = std::fs::read("roms/cpc6128.rom").unwrap();
            let mem = &runtime.components.mem;
            for (name, page) in [("C000", 0xC000u16)] {
                for row in 8..17usize {
                    let mut text = format!("  page {name} row {row}: ");
                    for scanline in 0..8usize {
                        let addr = page + (row as u16) * 0x40 + (scanline as u16) * 0x800;
                        let b: Vec<String> = (0..4u16).map(|c| format!("{:02X}", mem.read_video_ram(addr + c))).collect();
                        text.push_str(&format!("{:02X}={} ", scanline, b.join("")));
                    }
                    println!("{text}");
                }
            }
        }
    }
