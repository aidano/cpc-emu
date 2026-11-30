// The video canvas: the frame is built scanline by scanline DURING
// execution, exactly as the beam sees it. Raster-effect games draw and erase
// screen content mid-frame (just-in-time sprite rows, banded text redraws,
// per-band palette/mode/base programming) — a memory snapshot taken at frame
// end can never reproduce what the monitor showed, but a canvas painted at
// every scanline boundary does, because each line is fetched from live
// memory with the hardware state in force at that moment.
//
// Two canvases double-buffer the frame: the CRTC's scanline renderer paints
// the drawing canvas; at the frame's first scanline the completed canvas
// becomes the display side. Hosts present the display canvas cropped to the
// monitor's visible window (the display area plus a fixed border margin),
// so the picture matches a real CPC's output including its border.

use crate::devices::crtc::LatchedGeometry;
use crate::memory::Memory;
use super::hardware_color;
use super::GateArray;

/// Border margin around the display window in the presented picture (the
/// standard emulator visible-screen constants: 4 characters each side).
const BORDER_CHARS: u32 = 4;
/// Border lines shown above and below the display window: a real monitor's
/// visible picture is a fixed 272-line window (36 border lines + the 200
/// standard display lines + 36 more) cut out of the 312-line raster, hiding
/// the ~40 blanking lines around the vsync. The border rows above the
/// window are the ones the beam paints just before it wraps to the frame's
/// first scanline.
const BORDER_LINES: u32 = 36;
/// The monitor's visible picture height in raster lines.
const PICTURE_LINES: u32 = 272;

/// The two-frame canvas pair plus the statistics the present step needs to
/// crop the picture.
#[derive(Debug, Clone)]
pub struct Video {
    canvases: [super::Frame; 2],
    /// Which canvas is on display (the other one is being drawn).
    front: usize,
    /// The geometry the drawing canvas is sized to.
    geometry: LatchedGeometry,
    /// The completed frame's crop statistics, frozen at its wrap: hosts
    /// present between run budgets, by which time the drawing side has
    /// already moved on.
    display_stats: (u32, Option<u32>, u32),
    /// Diagnostic: the drawing frame's per-scanline video state (line,
    /// mode, displayed chars, word base, page, display-window flag),
    /// cleared at each frame wrap. Bounded by the raster height; raster
    /// debugging reads it after a frame completes.
    pub per_line_trace: Vec<(u32, u8, u32, u16, u16, bool)>,
    /// The widest displayed window seen in the frame being drawn (chars).
    max_r1: u32,
    /// First/last displayed raster line of the frame being drawn.
    first_vdisp: Option<u32>,
    last_vdisp: u32,
}

impl Default for Video {
    fn default() -> Video {
        Video {
            canvases: [super::Frame::new(1, 1), super::Frame::new(1, 1)],
            front: 0,
            geometry: LatchedGeometry::default(),
            display_stats: (1, None, 0),
            per_line_trace: Vec::new(),
            max_r1: 0,
            first_vdisp: None,
            last_vdisp: 0,
        }
    }
}

impl Video {
    /// The frame wrap: the just-painted canvas becomes the display side
    /// (with its crop statistics frozen), and the drawing side — the frame
    /// that was on display — is re-purposed and resized to the newly latched
    /// geometry.
    pub fn begin_frame(&mut self, geometry: LatchedGeometry) {
        self.display_stats = (self.max_r1, self.first_vdisp, self.last_vdisp);
        self.per_line_trace.clear();
        self.front = 1 - self.front;
        self.geometry = geometry;
        self.max_r1 = 0;
        self.first_vdisp = None;
        self.last_vdisp = 0;
        let width = (geometry.chars_per_line.max(1) * 16) as u16;
        let height = (geometry.rows_per_frame.max(1) * geometry.lines_per_row.max(1)) as u16;
        let canvas = &mut self.canvases[1 - self.front];
        if canvas.width != width || canvas.height != height {
            *canvas = super::Frame::new(width, height);
        }
    }

    /// Renders the scanline that just ended. `line_index` is the line's
    /// position within the frame (0 = the frame's first scanline);
    /// `char_row`/`raster_line` are the line's CRTC counters, `vdisp` says
    /// whether the vertical display window covered it. `page`/`base_word`
    /// carry the frame's latched video page and the line's starting word
    /// offset (the CRTC's running MA, re-read from R12/R13 per scanline
    /// while the character row is 0 — the UM6845R's behaviour). The line is
    /// fetched from live memory with the gate array and CRTC state in force
    /// now — writes the game made during the line are part of it, exactly
    /// as on the beam.
    #[allow(clippy::too_many_arguments)]
    pub fn render_line(
        &mut self,
        line_index: u32,
        char_row: u32,
        raster_line: u32,
        vdisp: bool,
        mem: &Memory,
        ga: &GateArray,
        page: u16,
        base_word: u16,
        r1: u32,
    ) {
        let _ = char_row;
        #[cfg(test)]
        if line_index == 0 {
            eprintln!("PAINT0 line0 page={:04X} base={:03X} r1={} vdisp={} mode={} scan={}", page, base_word, r1, vdisp, ga.mode, raster_line);
        }
        let canvas = &mut self.canvases[1 - self.front];
        let height = canvas.height as u32;
        if line_index >= height {
            return;
        }
        let y = line_index as u16;
        self.max_r1 = self.max_r1.max(r1);
        if vdisp {
            self.first_vdisp.get_or_insert(line_index);
            self.last_vdisp = line_index;
        }
        if self.per_line_trace.len() <= 1024 {
            self.per_line_trace.push((line_index, ga.mode, r1, base_word, page, vdisp));
        }
        let border_color = hardware_color(ga.border);
        let mut width = canvas.width as u32;
        if !vdisp {
            for x in 0..width {
                canvas.set_pixel(x as u16, y, border_color);
            }
            return;
        }

        let ppb = match ga.mode {
            0 => 2,
            1 => 4,
            _ => 8,
        };
        let span = 8 / ppb; // grid px per logical px
        // The window is r1 characters = r1 × 16 grid pixels, starting at the
        // frame's fixed left margin (every scanline begins at the same
        // HSYNC-relative position, so mixed-width bands align on their left
        // edges; wider lines extend right).
        let window_px = r1 * 16;
        let window_left = BORDER_CHARS * 16;
        // The canvas must hold the window plus the border margins the
        // presentation crops with.
        let needed_width = (r1 + 2 * BORDER_CHARS) * 16;
        if needed_width > width {
            // The line outgrew the canvas (the game enlarged R0/R1 after the
            // frame's geometry was latched): grow the drawing canvas,
            // preserving the painted rows left-aligned and border-filling
            // their new right edge.
            let old_w = width as u16;
            let old_h = canvas.height;
            let mut grown = super::Frame::new(needed_width as u16, old_h);
            for row in 0..old_h {
                let src = row as usize * old_w as usize * 4;
                let dst = row as usize * needed_width as usize * 4;
                grown.rgba[dst..dst + old_w as usize * 4]
                    .copy_from_slice(&canvas.rgba[src..src + old_w as usize * 4]);
                for x in old_w..needed_width as u16 {
                    grown.set_pixel(x, row, border_color);
                }
            }
            *canvas = grown;
            width = needed_width;
        }
        let ra = raster_line & 7;
        for x in 0..width {
            let local = x as i64 - window_left as i64;
            if local < 0 || local >= window_px as i64 {
                canvas.set_pixel(x as u16, y, border_color);
                continue;
            }
            let local = local as u32;
            // A byte always spans 8 grid pixels regardless of mode; within
            // it, the logical pixel index divides the span.
            let byte_index = local / 8;
            let in_pixel = ((local % 8) / span) as u8;
            let word = ((u32::from(base_word) + byte_index / 2) & 0x3FF) as u16;
            let address = page
                | ((ra << 11) as u16)
                | (word << 1)
                | (byte_index & 1) as u16;
            let byte = mem.read_video_ram(address);
            let pen = pixel_pen(byte, ga.mode, in_pixel);
            canvas.set_pixel(x as u16, y, hardware_color(ga.pens[pen]));
        }
    }

    /// Copies the display canvas, cropped to the monitor's visible picture,
    /// into `out` (reallocated only when the geometry changes).
    pub fn present(&self, out: &mut super::Frame) {
        let canvas = &self.canvases[self.front];
        let canvas_chars = (canvas.width as u32) / 16;
        let canvas_h = canvas.height as u32;

        // Crop: the frame's fixed left margin through the widest window's
        // right edge plus a border margin; vertically the monitor's fixed
        // 272-line picture, anchored BORDER_LINES above the window's first
        // displayed line. The stats are the completed frame's, frozen at its
        // wrap.
        let (max_r1, first_vdisp, _last_vdisp) = self.display_stats;
        let window_chars = max_r1.max(1);
        // The window starts at the frame's fixed left margin (BORDER_CHARS
        // in), so the crop runs from the canvas's left edge: BORDER_CHARS of
        // border, the widest window, BORDER_CHARS of border.
        let crop_chars = (window_chars + 2 * BORDER_CHARS).min(canvas_chars);
        let crop_left = 0u32;
        let (crop_top, crop_lines) = if let Some(first) = first_vdisp {
            // The picture is a fixed-height window regardless of the game's
            // window size, like a real monitor's blanking: a shorter window
            // gets more border below, a taller one loses its tail into the
            // hidden region. The top border lines come from *before* the
            // window's first line in raster order — which, for a window
            // starting at the raster's top, are the lines the beam painted
            // just before the frame wrap — so the crop's top wraps around
            // the raster boundary.
            let lines = PICTURE_LINES.min(canvas_h);
            let top = (first + canvas_h - BORDER_LINES.min(canvas_h)) % canvas_h;
            (top, lines)
        } else {
            let lines = PICTURE_LINES.min(canvas_h);
            ((canvas_h.saturating_sub(lines)) / 2, lines)
        };

        let out_w = (crop_chars * 16) as u16;
        let out_h = crop_lines as u16;
        if out.width != out_w || out.height != out_h {
            *out = super::Frame::new(out_w, out_h);
        }
        let left = (crop_left * 16) as u16;
        for y in 0..out_h {
            let src_line = (crop_top + u32::from(y)) % canvas_h;
            let src = src_line as usize * canvas.width as usize * 4
                + left as usize * 4;
            let dst = y as usize * out.width as usize * 4;
            let count = out.width as usize * 4;
            out.rgba[dst..dst + count].copy_from_slice(
                &canvas.rgba[src..src + count],
            );
        }
    }
}

/// The pen a byte's `in_pixel`-th (logical) pixel selects. In modes 0/1 the
/// bits index pens directly (scrambled — see the Gate Array packing table);
/// in mode 2 only pens 0 (paper) and 1 (ink) are visible.
fn pixel_pen(byte: u8, mode: u8, in_pixel: u8) -> usize {
    match mode {
        0 => {
            // Pixel 0 = bits 7,5,3,1 with pen weights 1,4,2,8;
            // pixel 1 = bits 6,4,2,0 with the same weights.
            if in_pixel == 0 {
                (((byte >> 7) & 1) | (((byte >> 5) & 1) << 2) | (((byte >> 3) & 1) << 1) | (((byte >> 1) & 1) << 3)) as usize
            } else {
                (((byte >> 6) & 1) | (((byte >> 4) & 1) << 2) | (((byte >> 2) & 1) << 1) | ((byte & 1) << 3)) as usize
            }
        }
        1 => {
            // 2 bits per pixel, scrambled: pixel n takes bit (3-n) as pen
            // bit 1 (weight 2) and bit (7-n) as pen bit 0 (weight 1).
            let in_pixel = in_pixel % 4;
            (((byte >> (3 - in_pixel)) & 1) << 1 | ((byte >> (7 - in_pixel)) & 1)) as usize
        }
        _ => {
            // 1 bit per pixel, MSB first: pen 0 = paper, pen 1 = ink.
            let in_pixel = in_pixel % 8;
            ((byte >> (7 - in_pixel)) & 1) as usize
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Video;
    use crate::devices::crtc::Crtc;
    use crate::memory::Memory;
    use crate::runtime::{Runtime, IRQ_PERIOD};
    use super::super::{Frame, GateArray};

    /// Runs `frames` whole machine frames; the budget is frame-aligned so
    /// every call ends exactly at the CRTC's frame wrap.
    fn run_frames(runtime: &mut Runtime, frames: u32) {
        for _ in 0..frames {
            runtime.run_for_cycles(IRQ_PERIOD * 6);
        }
    }

    /// A runtime with the standard ROM, black paper pen, and nothing else.
    fn runtime_with(mode: u8, ink: u8) -> Runtime {
        let mut runtime = Runtime::default();
        park_cpu(&mut runtime);
        runtime.components.gate_array.mode = mode;
        runtime.components.gate_array.pens[0] = 0x14; // true black paper
        runtime.components.gate_array.pens[1] = ink;
        runtime
    }

    /// Stops the CPU at a DI; HALT loop: with no ROM loaded the reset vector
    /// otherwise marches through RAM executing whatever it finds (test
    /// fixture bytes included), and RST pushes stomp memory. The halted
    /// path still advances the CRTC line by line, so the canvas paints.
    fn park_cpu(runtime: &mut Runtime) {
        runtime.components.mem.write(0x0000, 0xF3); // DI
        runtime.components.mem.write(0x0001, 0x76); // HALT
    }

    fn present(runtime: &Runtime) -> Frame {
        let mut frame = Frame::new(1, 1);
        runtime.components.video.present(&mut frame);
        frame
    }

    // With the default firmware geometry (R1 = 40) the presented picture is
    // 768x272 (the 40-char window plus 4 border chars each side, 16 grid px
    // per char; the window starts 64px in). The window sits at the top of
    // the raster, so its 36 top border lines wrap around from the raster's
    // end: displayed raster line L appears at picture y = L + 36.

    #[test]
    fn test_mode2_ink_spread_over_scrambled_rows() {
        let mut runtime = runtime_with(2, 0x12); // bright green ink
        // Scanline 0 of character row 0, then scanline 1 (0x800 further).
        for x_byte in 0..0x50 {
            runtime.components.mem.write(0xC000 + x_byte, 0xFF);
            runtime.components.mem.write(0xC000 + 0x800 + x_byte, 0xFF);
        }
        run_frames(&mut runtime, 2);

        let frame = present(&runtime);
        assert_eq!((frame.width, frame.height), (768, 272));
        assert_eq!(frame.pixel(64, 36), (0x00, 0xFF, 0x00));
        assert_eq!(frame.pixel(703, 37), (0x00, 0xFF, 0x00));
        // Scanline 2 untouched: paper — and the left border column is border.
        assert_eq!(frame.pixel(64, 38), (0x00, 0x00, 0x00));
        assert_eq!(frame.pixel(0, 0), (127, 127, 127), "border colour 0x00 renders grey (not black)");
    }

    #[test]
    fn test_mode2_bit_order() {
        let mut runtime = runtime_with(2, 0x12);
        // Byte 0 of scanline 0: single bit set for pixel 3 (bit 4).
        runtime.components.mem.write(0xC000, 0b0001_0000);
        run_frames(&mut runtime, 2);
        let frame = present(&runtime);
        assert_eq!(frame.pixel(66, 36), (0x00, 0x00, 0x00));
        assert_eq!(frame.pixel(67, 36), (0x00, 0xFF, 0x00));
        assert_eq!(frame.pixel(68, 36), (0x00, 0x00, 0x00));
    }

    #[test]
    fn test_mode1_pens() {
        let mut runtime = Runtime::default();
        park_cpu(&mut runtime);
        runtime.components.gate_array.mode = 1;
        runtime.components.gate_array.pens[0] = 0x14;
        runtime.components.gate_array.pens[1] = 0x04; // royal blue
        runtime.components.gate_array.pens[2] = 0x12; // bright green
        runtime.components.gate_array.pens[3] = 0x0C; // bright red
        // Byte: pixel0 = bits (3,7) = (1,0) -> pen 2; pixel1 = (2,6) = (0,1);
        //       pixel2 = (1,5) = (1,1) -> pen 3; pixel3 = (0,4) = (0,0).
        runtime.components.mem.write(0xC000, 0b0110_1010);
        run_frames(&mut runtime, 2);
        let frame = present(&runtime);
        // Mode 1 logical pixels span 2 grid px each.
        assert_eq!(frame.pixel(64, 36), (0x00, 255, 0x00));
        assert_eq!(frame.pixel(66, 36), (0x00, 0x00, 127));
        assert_eq!(frame.pixel(68, 36), (255, 0x00, 0x00));
        assert_eq!(frame.pixel(70, 36), (0x00, 0x00, 0x00));
    }

    #[test]
    fn test_mode0_pens() {
        let mut runtime = Runtime::default();
        park_cpu(&mut runtime);
        runtime.components.gate_array.mode = 0;
        runtime.components.gate_array.pens[9] = 0x0C; // bright red
        runtime.components.gate_array.pens[6] = 0x12; // bright green
        // Byte: pixel0 = bits (7,5,3,1) = (1,0,0,1) -> 1+8 = pen 9;
        //       pixel1 = bits (6,4,2,0) = (0,1,1,0) -> 4+2 = pen 6.
        runtime.components.mem.write(0xC000, 0b1001_0110);
        run_frames(&mut runtime, 2);
        let frame = present(&runtime);
        assert_eq!((frame.width, frame.height), (768, 272));
        // Mode 0 logical pixels span 4 grid px each.
        assert_eq!(frame.pixel(64, 36), (255, 0x00, 0x00));
        assert_eq!(frame.pixel(68, 36), (0x00, 0xFF, 0x00));
    }

    #[test]
    fn test_scrolled_screen_renders_from_offset() {
        // One firmware text scroll steps the base by one character row:
        // R12/R13 = 0x30/0x28 -> word offset 0x28 -> byte base 0xC050. The
        // write latches at the next frame start; the frame after displays it.
        let mut runtime = runtime_with(2, 0x12);
        for x_byte in 0..0x50 {
            runtime.components.mem.write(0xC050 + x_byte, 0xFF);
        }
        runtime.components.crtc.reg_select = 12;
        runtime.components.crtc.write_register(0x30);
        runtime.components.crtc.reg_select = 13;
        runtime.components.crtc.write_register(0x28);
        run_frames(&mut runtime, 2);

        let frame = present(&runtime);
        assert_eq!(frame.pixel(64, 36), (0x00, 0xFF, 0x00));
        // Row 1 renders from the scrolled base 0xC0A0, not from 0xC000.
        assert_eq!(frame.pixel(64, 44), (0x00, 0x00, 0x00));
    }

    #[test]
    fn test_narrow_window_uses_r1_stride() {
        // R1 = 32 (Cybernoid II / Into the Eagle's Nest style): the window
        // narrows to 32 chars, centred, and character rows sit on the
        // 0x40-byte stride.
        let mut runtime = runtime_with(0, 0x12);
        runtime.components.gate_array.pens[15] = 0x12; // 0xFF selects pen 15 in mode 0
        runtime.components.crtc.reg_select = 1;
        runtime.components.crtc.write_register(32);
        // Row 3, scanline 0 lives at 0xC000 + 3*0x40.
        for x_byte in 0..0x40 {
            runtime.components.mem.write(0xC000 + 3 * 0x40 + x_byte, 0xFF);
        }
        run_frames(&mut runtime, 2);

        let frame = present(&runtime);
        assert_eq!((frame.width, frame.height), (640, 272));
        assert_eq!(frame.pixel(64, 60), (0x00, 0xFF, 0x00));
        assert_eq!(frame.pixel(572, 60), (0x00, 0xFF, 0x00));
        // Scanline 1 of row 3 comes from 0x800 further on.
        assert_eq!(frame.pixel(64, 61), (0x00, 0x00, 0x00));
        // The next char row starts one 0x40 stride later, not 0x50.
        for x_byte in 0..0x40 {
            runtime.components.mem.write(0xC000 + 4 * 0x40 + x_byte, 0xFF);
        }
        run_frames(&mut runtime, 1);
        let frame = present(&runtime);
        assert_eq!(frame.pixel(64, 68), (0x00, 0xFF, 0x00));
    }

    #[test]
    fn test_r6_limits_window_height() {
        // R6 = 24 displays 24 character rows: 192 scanlines (Cybernoid II's
        // window). The picture keeps its fixed 272-line height: 36 border
        // lines above, 44 below — like a real monitor's fixed blanking.
        let mut runtime = runtime_with(2, 0x12);
        runtime.components.crtc.reg_select = 6;
        runtime.components.crtc.write_register(24);
        run_frames(&mut runtime, 2);
        let frame = present(&runtime);
        assert_eq!((frame.width, frame.height), (768, 272));
    }

    #[test]
    fn test_word_offset_wraps_within_2k_blocks() {
        // R12/R13 = 0x33/0xE0 -> word offset 0x3E0: row 0 starts 0x7C0 bytes
        // in and its last 16 bytes wrap to the start of the 2KB raster block
        // (MA10/MA11 are not connected on the CPC).
        let mut runtime = runtime_with(2, 0x12);
        runtime.components.crtc.reg_select = 12;
        runtime.components.crtc.write_register(0x33);
        runtime.components.crtc.reg_select = 13;
        runtime.components.crtc.write_register(0xE0);
        // Words 0x3E0..0x3FF of row 0 live at 0xC7C0-0xC7FF: keep blank.
        for x_byte in 0..0x40 {
            runtime.components.mem.write(0xC7C0 + x_byte, 0x00);
        }
        // Word 0x400 wraps to word 0: bytes 64.. of row 0 come from 0xC000.
        for x_byte in 0..0x10 {
            runtime.components.mem.write(0xC000 + x_byte, 0xFF);
        }
        run_frames(&mut runtime, 2);

        let frame = present(&runtime);
        assert_eq!(frame.pixel(560, 36), (0x00, 0x00, 0x00)); // word 0x3FF
        assert_eq!(frame.pixel(576, 36), (0x00, 0xFF, 0x00)); // word 0x400 -> 0xC000
        // Row 1's word base 0x408 wraps too: its first bytes come from 0xC010.
        runtime.components.mem.write(0xC010, 0xFF);
        run_frames(&mut runtime, 1);
        let frame = present(&runtime);
        assert_eq!(frame.pixel(64, 44), (0x00, 0xFF, 0x00));
    }

    #[test]
    fn test_render_ignores_upper_rom_overlay() {
        // A ROM paged in at &C000 overlays CPU reads only: the gate array's
        // video fetch reads the RAM underneath.
        let mut runtime = runtime_with(2, 0x12);
        let rom = [0x00u8; 0x4000];
        runtime.components.mem.load_expansion_rom_into_slot(&rom, 0);
        for x_byte in 0..0x50 {
            runtime.components.mem.write(0xC000 + x_byte, 0xFF);
        }
        run_frames(&mut runtime, 2);
        let frame = present(&runtime);
        assert_eq!(frame.pixel(64, 36), (0x00, 0xFF, 0x00), "screen RAM must render, not ROM bytes");
    }

    #[test]
    fn test_render_ignores_ram_config_paging() {
        // The RAM configuration pages an expansion bank over &C000, but VRAM
        // always lives in the base 64K.
        let mut runtime = runtime_with(2, 0x12);
        for x_byte in 0..0x50 {
            runtime.components.mem.write(0xC000 + x_byte, 0xFF);
        }
        runtime.components.mem.set_ram_config(0xC2);
        run_frames(&mut runtime, 2);
        let frame = present(&runtime);
        assert_eq!(frame.pixel(64, 36), (0x00, 0xFF, 0x00), "screen RAM must render, not the paged bank");
    }

    // ---- mid-frame reprogramming: the reason the canvas exists ----

    #[test]
    fn test_mid_frame_mode_change_splits_the_frame() {
        // The gate array's mode change lands on the scanline it was made:
        // the frame's first half renders mode 2, its second half mode 0.
        let mut runtime = runtime_with(2, 0x12);
        runtime.components.gate_array.pens[1] = 0x04; // royal blue in mode 2
        runtime.components.gate_array.pens[15] = 0x12; // bright green in mode 0 (0xFF = pen 15)
        // Fill scanline 0 of every character row with ink bytes.
        for row in 0..25u16 {
            for x_byte in 0..0x50 {
                runtime.components.mem.write(0xC000 + row * 0x50 + x_byte, 0xFF);
            }
        }
        // Half a frame in mode 2, then switch to mode 0 for the rest.
        runtime.run_for_cycles(IRQ_PERIOD * 3);
        runtime.components.gate_array.mode = 0;
        runtime.run_for_cycles(IRQ_PERIOD * 3);

        let frame = present(&runtime);
        // Scanline 0 (mode 2): 0xFF = pen 1 = royal blue.
        assert_eq!(frame.pixel(64, 36), (0x00, 0x00, 127));
        // Scanline 160 (row 20, second half: mode 0): 0xFF = pen 9 = green,
        // with mode 0's 4-px-wide logical pixels.
        assert_eq!(frame.pixel(64, 196), (0x00, 0xFF, 0x00));
        assert_eq!(frame.pixel(68, 196), (0x00, 0xFF, 0x00));
        // Scanline 168 (row 21, scanline 0 — second half): mode 0.
        assert_eq!(frame.pixel(64, 204), (0x00, 0xFF, 0x00));
    }

    #[test]
    fn test_mid_frame_base_write_defers_to_next_frame() {
        // The CRTC latches the screen base at the frame's first scanline: a
        // mid-frame R12/R13 write must not disturb the running frame, and
        // the next frame displays it.
        let mut runtime = runtime_with(2, 0x12);
        for x_byte in 0..0x50 {
            runtime.components.mem.write(0xC050 + x_byte, 0xFF); // scrolled base
        }
        // Complete one frame at the unscrolled base.
        run_frames(&mut runtime, 1);
        // Mid-frame: step a few lines, then reprogram the base.
        runtime.run_for_cycles(IRQ_PERIOD * 3);
        runtime.components.crtc.reg_select = 12;
        runtime.components.crtc.write_register(0x30);
        runtime.components.crtc.reg_select = 13;
        runtime.components.crtc.write_register(0x28);
        // Finish this frame: it must still render from 0xC000.
        runtime.run_for_cycles(IRQ_PERIOD * 3);
        let frame = present(&runtime);
        assert_eq!(frame.pixel(64, 36), (0x00, 0x00, 0x00),
            "the running frame keeps its latched base");
        // The next frame displays the scrolled base.
        run_frames(&mut runtime, 1);
        let frame = present(&runtime);
        assert_eq!(frame.pixel(64, 36), (0x00, 0xFF, 0x00),
            "the next frame latches the new base");
    }

    #[test]
    fn test_border_lines_paint_border_color() {
        // R6 = 1: only row 0 displays; everything below is border, in the
        // border colour — including a mid-frame border change.
        let mut runtime = runtime_with(2, 0x12);
        runtime.components.crtc.reg_select = 6;
        runtime.components.crtc.write_register(1);
        for x_byte in 0..0x50 {
            runtime.components.mem.write(0xC000 + x_byte, 0xFF);
        }
        run_frames(&mut runtime, 1);
        // Mid-frame border change: rows rendered after line 100 pick it up.
        runtime.run_for_cycles(IRQ_PERIOD * 3);
        runtime.components.gate_array.border = 0x0A; // bright yellow
        runtime.run_for_cycles(IRQ_PERIOD * 3);
        run_frames(&mut runtime, 1); // a clean frame at yellow border

        let frame = present(&runtime);
        assert_eq!(frame.pixel(200, 36), (0x00, 0xFF, 0x00), "row 0 renders content");
        assert_eq!(frame.pixel(200, 30), (255, 255, 0x00), "border lines paint the border colour");
    }
}

#[cfg(test)]
mod growth_tests {
    use super::super::Frame;
    use super::Video;
    use crate::runtime::{Runtime, IRQ_PERIOD};

    /// A game that enlarges R0/R1 mid-frame (after the frame's geometry was
    /// latched narrow) must grow the drawing canvas instead of overflowing:
    /// the line simply extends right, the painted rows stay left-aligned,
    /// and the presentation crops the grown frame without panicking.
    #[test]
    fn test_line_wider_than_latched_canvas_grows() {
        let mut runtime = Runtime::default();
        // Park the CPU: DI; HALT (no ROM — the reset vector otherwise
        // marches through RAM and RST-pushes stomp memory).
        runtime.components.mem.write(0x0000, 0xF3);
        runtime.components.mem.write(0x0001, 0x76);
        runtime.components.gate_array.mode = 1;
        runtime.components.gate_array.pens[0] = 0x14; // black paper
        runtime.components.gate_array.pens[3] = 0x12; // bright green ink (0xFF = pen 3 in mode 1)

        // Latch a narrow line length: R0 = 31 (32-char raster).
        runtime.components.crtc.reg_select = 0;
        runtime.components.crtc.write_register(31);
        runtime.components.crtc.reg_select = 1;
        runtime.components.crtc.write_register(32);
        for _ in 0..2 {
            runtime.run_for_cycles(IRQ_PERIOD * 6);
        }
        // The window fills the latched 32-char canvas; the presentation
        // grows the canvas to fit its border margins (window + 4 chars
        // each side).
        {
            let frame = {
                let mut f = Frame::new(1, 1);
                runtime.components.video.present(&mut f);
                f
            };
            assert_eq!((frame.width, frame.height), (640, 272));
        }

        // Fill row 10's scanline 0 with ink for the WIDE layout, then
        // enlarge R0/R1 mid-frame: R0 = 63 (64-char raster), R1 = 40.
        for x_byte in 0..0x50u16 {
            runtime.components.mem.write(0xC000 + 10 * 0x50 + x_byte, 0xFF);
        }
        runtime.run_for_cycles(IRQ_PERIOD * 3); // half a frame at the old size
        runtime.components.crtc.reg_select = 0;
        runtime.components.crtc.write_register(63);
        runtime.components.crtc.reg_select = 1;
        runtime.components.crtc.write_register(40);
        runtime.run_for_cycles(IRQ_PERIOD * 3); // the wider second half

        // Complete the next frame so the display side holds the grown one.
        runtime.run_for_cycles(IRQ_PERIOD * 6);

        let frame = {
            let mut f = Frame::new(1, 1);
            runtime.components.video.present(&mut f);
            f
        };
        // The grown canvas frames the 40-char window with 4 border chars.
        assert_eq!((frame.width, frame.height), (768, 272));
        // Row 10's scanline 0: ink, fetched through the wide window's start.
        assert_eq!(frame.pixel(64, 116), (0x00, 0xFF, 0x00));
    }
}
