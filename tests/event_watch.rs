// Write-watch probe: boots with the write watch on the firmware manager and
// event-table area (0xB800-0xBFFF), folding consecutive same-PC writes, so
// the construction of the RAM jumpblock, the event queues and the AMSDOS
// registration are attributed to exact instructions.

use cpc_emu::dsk::Dsk;
use cpc_emu::runtime::{Runtime, LINE_T};

#[test]
#[ignore]
fn event_watch() {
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

    let mut frame = 0u32;
    let mut line_in_frame = 0u32;
    while frame < 40u32 {
        runtime.run_for_cycles(LINE_T);
        line_in_frame += 1;
        if line_in_frame < 312 {
            continue;
        }
        line_in_frame = 0;

        let log = std::mem::take(&mut runtime.components.mem.write_watch);
        // Fold: consecutive entries with the same PC and adjacent addresses.
        let mut runs: Vec<(u16, u16, u16, Vec<u8>)> = Vec::new(); // pc, start, end, values
        for (_step, pc, addr, value) in log {
            if addr >= 0xBFC0 {
                continue; // the interrupt stack — noise
            }
            match runs.last_mut() {
                Some((last_pc, _start, end, values))
                    if *last_pc == pc && *end + 1 == addr && values.len() < 40 =>
                {
                    *end = addr;
                    values.push(value);
                }
                _ => runs.push((pc, addr, addr, vec![value])),
            }
        }
        for (pc, start, end, values) in &runs {
            let hex: String = values.iter().map(|b| format!("{b:02X}")).collect();
            let hex = if hex.len() > 40 { format!("{}…", &hex[..40]) } else { hex };
            println!("f{frame:02} pc={pc:04X} [{start:04X}-{end:04X}] {hex}");
        }

        frame += 1;
    }
}
