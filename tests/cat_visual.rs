// Visual CAT verification: boots, types CAT, waits for the listing, and
// renders the canvas to PNG (the emulator's own presentation path).

use cpc_emu::dsk::Dsk;
use cpc_emu::runtime::{Runtime, LINE_T};

#[test]
#[ignore]
fn cat_visual() {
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
    std::fs::create_dir_all("/tmp/opencode/probe").unwrap();
    let save = |runtime: &mut Runtime, name: &str| {
        let mut out = cpc_emu::video::Frame::new(1, 1);
        runtime.components.video.present(&mut out);
        let image =
            image::RgbaImage::from_raw(out.width as u32, out.height as u32, out.rgba.clone())
                .unwrap();
        image.save(format!("/tmp/opencode/probe/{name}.png")).unwrap();
    };
    save(&mut runtime, "cat-boot");
    for ch in "CAT\n".chars() {
        let s = ch.to_string();
        runtime.components.keyboard.press_text(&s);
        runtime.run_for_cycles(52 * LINE_T * 6);
        runtime.components.keyboard.release_text(&s);
        runtime.run_for_cycles(52 * LINE_T * 6);
    }
    for frame in 0..500u32 {
        runtime.run_for_cycles(52 * LINE_T * 6);
        if frame == 80 {
            save(&mut runtime, "cat-listing");
        }
    }
    save(&mut runtime, "cat-final");
    println!("saved");
}
