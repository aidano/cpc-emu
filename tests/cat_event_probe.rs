// CAT event forensics: boots to READY, types CAT, and watches the frame-fly
// event machinery through the disc operation: the B8B9/B8BB queue links
// (0x0379 path), the flush executions (0x0153/0x01E2 writes), the AMSDOS
// motor event's state (BE5F toggles = C9D6 firings, BE66, the record at
// BE6D), the motor latch, and the FDC dialogue.

use cpc_emu::dsk::Dsk;
use cpc_emu::runtime::{Runtime, LINE_T};

#[test]
#[ignore]
fn cat_event_probe() {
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

    runtime.components.mem.watch_window = Some((0xB800, 0xBFFF));

    for _ in 0..600u32 {
        runtime.run_for_cycles(52 * LINE_T * 6);
    }
    println!("booted: acks={}", runtime.components.interrupts_ack);
    runtime.components.mem.write_watch.clear();
    println!(
        "queues at boot end: B8B9={:02X}{:02X} B8BB={:02X}{:02X} B8BD={:02X}{:02X} B82D={:02X}{:02X} B831={:02X}",
        runtime.components.mem.read(0xB8B9),
        runtime.components.mem.read(0xB8BA),
        runtime.components.mem.read(0xB8BB),
        runtime.components.mem.read(0xB8BC),
        runtime.components.mem.read(0xB8BD),
        runtime.components.mem.read(0xB8BE),
        runtime.components.mem.read(0xB82D),
        runtime.components.mem.read(0xB82E),
        runtime.components.mem.read(0xB831),
    );

    let watch = |runtime: &mut Runtime, frame: u32, tag: &str| {
        let log = std::mem::take(&mut runtime.components.mem.write_watch);
        let mut runs: Vec<(u16, u16, u16, Vec<u8>)> = Vec::new();
        for (_step, pc, addr, value) in log {
            if addr >= 0xBFC0 {
                continue;
            }
            let keep = matches!(pc, 0x0379..=0x0386 | 0x0153..=0x0161 | 0x01B3..=0x01E1)
                || matches!(addr, 0xB8B9..=0xB8BE | 0xB82D..=0xB831 | 0xBE5F..=0xBE73);
            if !keep {
                continue;
            }
            match runs.last_mut() {
                Some((last_pc, _start, end, values))
                    if *last_pc == pc && *end + 1 == addr && values.len() < 24 =>
                {
                    *end = addr;
                    values.push(value);
                }
                _ => runs.push((pc, addr, addr, vec![value])),
            }
        }
        for (pc, start, end, values) in &runs {
            let hex: String = values.iter().map(|b| format!("{b:02X}")).collect();
            println!("  {tag} f{frame}: pc={pc:04X} [{start:04X}-{end:04X}] {hex}");
        }
    };

    // Frames of CAT: press C, A, T, Return with settle frames.
    for (i, ch) in "CAT\n".chars().enumerate() {
        let s = ch.to_string();
        runtime.components.keyboard.press_text(&s);
        for frame in 0..3u32 {
            runtime.run_for_cycles(52 * LINE_T * 6);
            watch(&mut runtime, frame, &format!("key{i}={s:?} press"));
        }
        runtime.components.keyboard.release_text(&s);
        for frame in 0..3u32 {
            runtime.run_for_cycles(52 * LINE_T * 6);
            watch(&mut runtime, frame, &format!("key{i}={s:?} release"));
        }
    }

    // The CAT itself: 200 frames of queue/motor forensics.
    runtime.components.mem.watch_window = Some((0xB800, 0xBFFF));
    for frame in 0..200u32 {
        runtime.run_for_cycles(52 * LINE_T * 6);
        watch(&mut runtime, frame, "cat");
        if frame % 20 == 0 {
            let m = &runtime.components.mem;
            println!(
                "  cat f{frame}: state B5F={:02X} B66={:02X} B67={:02X} rec(BE6D)={:02X} {:02X} {:02X} {:02X} {:02X} {:02X} {:02X} fdc-ports~{}",
                m.read(0xBE5F),
                m.read(0xBE66),
                m.read(0xBE67),
                m.read(0xBE6D),
                m.read(0xBE6E),
                m.read(0xBE6F),
                m.read(0xBE70),
                m.read(0xBE71),
                m.read(0xBE72),
                m.read(0xBE73),
                runtime.components.fdc.motor
            );
        }
    }
}
