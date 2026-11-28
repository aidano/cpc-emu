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

    // Boot to READY, then load the game.
    run_frames(&mut runtime, 600);
    type_text(&mut runtime, "CAT\n");
    run_frames(&mut runtime, 200);
    type_text(&mut runtime, "RUN\"GRYZOR\n");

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
            for (pc, port, value, line) in log {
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
    let mut prev_crtc = runtime.components.crtc.registers;
    let mut prev_mode = runtime.components.gate_array.mode;
    let mut prev_pens = runtime.components.gate_array.pens;
    let mut prev_border = runtime.components.gate_array.border;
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
