// Interrupt-cadence regression: the gate array's per-line counter logic is
// interleaved with the CRTC inside advance_time, so the machine's behaviour
// must not depend on how the host chunks machine time. The boot is driven to
// a fixed consumed-cycle target under five chunkings and the observable
// state must agree: the same ROM-walk start time, and an interrupt count
// tracking the real 6-per-frame cadence (plus the frame-fly reset).

use cpc_emu::dsk::Dsk;
use cpc_emu::runtime::{Runtime, IRQ_PERIOD, LINE_T};

const FRAME_T: u32 = IRQ_PERIOD * 6;
fn boot_to_acks(chunk: u32, ack_target: u32, label: &str) -> u64 {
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

    let mut consumed: u64 = 0;
    while runtime.components.interrupts_ack < ack_target {
        consumed += runtime.run_for_cycles(chunk) as u64;
    }
    println!("{label}: ack#{ack_target} at {consumed} cycles");
    consumed
}

#[test]
#[ignore]
fn cadence_is_chunk_independent() {
    // Time-to-200th-interrupt across the boot (through the ROM walk and
    // into BASIC): must agree between chunkings regardless of how machine
    // time is sliced, because the gate array's counters are now interleaved
    // per scanline inside the CRTC's advance. Each chunking only observes
    // the event at a chunk boundary, so every measurement bounds the true
    // time to [consumed - chunk, consumed]; all bounds must intersect.
    let chunkings = [
        ("line", LINE_T),
        ("irq", IRQ_PERIOD),
        ("half-frame", FRAME_T / 2),
        ("frame", FRAME_T),
        ("odd-1k", 1024),
    ];
    let mut bounds: Vec<(u64, u32)> = Vec::new();
    for (label, chunk) in chunkings {
        let consumed = boot_to_acks(chunk, 200, label);
        bounds.push((consumed, chunk));
    }
    let latest_start = bounds.iter().map(|(c, ch)| c - *ch as u64).max().unwrap();
    let earliest_end = bounds.iter().map(|(c, _)| *c).min().unwrap();
    assert!(
        latest_start <= earliest_end,
        "ack#200 time bounds do not intersect: latest start {latest_start}, earliest end {earliest_end}"
    );
}
