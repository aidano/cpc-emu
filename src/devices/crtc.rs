// MC6845 CRTC: register file plus live scanline counters. The CRTC counts
// 4 T-cycles per character, (R0+1) characters per scanline, (R9+1) scanlines
// per character row and (R4+1) rows per frame; the VSYNC output is asserted
// on character row R7 for the R3 high-nibble width in scanlines (0 => 16).
// The renderer reads the latched frame geometry; the gate array consumes
// scanline edges for its 52-line interrupt counter.

/// T-cycles per CRTC character: the CPC character clock is 1MHz at a 4MHz CPU.
pub const CHAR_T: u32 = 4;

use crate::video::GateArray;

/// The frame-stable geometry the renderer addresses video with. Latched from
/// the register file at each frame's first scanline (the real CRTC's
/// requested-address behaviour): mid-frame writes to R12/R13 and the shape
/// registers take effect at the next frame start, so a raster split that
/// reprograms the screen base mid-frame never tears the running frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatchedGeometry {
    /// Characters per scanline total (R0+1) — the canvas width in chars.
    pub chars_per_line: u32,
    /// Character rows per frame (R4+1).
    pub rows_per_frame: u32,
    /// Scanlines per character row (R9+1).
    pub lines_per_row: u32,
    /// Video page (A15-A14) and word offset (A10-A1) of the screen base.
    pub page: u16,
    pub word_offset: u16,
}

impl Default for LatchedGeometry {
    fn default() -> LatchedGeometry {
        LatchedGeometry {
            chars_per_line: 0,
            rows_per_frame: 0,
            lines_per_row: 1,
            page: 0,
            word_offset: 0,
        }
    }
}

/// The scanline that just ended, with everything the canvas needs to paint
/// it: its position in the frame, whether the vertical window covered it,
/// and the video parameters in force (the page and starting word offset of
/// the line's fetch, and the displayed-character count).
#[derive(Debug, Clone, Copy)]
pub struct EndedLine {
    pub line_index: u32,
    pub char_row: u32,
    pub raster_line: u32,
    pub vdisp: bool,
    pub page: u16,
    pub base_word: u16,
    pub r1: u32,
}

#[derive(Debug, Clone)]
pub struct Crtc {
    pub reg_select: u8,
    pub registers: [u8; 16],
    /// T-cycles elapsed within the current character cell.
    char_t: u32,
    /// Live CRTC counters: character column, raster line within the row,
    /// character row within the frame.
    char_col: u32,
    raster_line: u32,
    char_row: u32,
    /// VSYNC output state, read live by the PPI port B bit 0.
    pub vsync_active: bool,
    /// Scanlines remaining in the VSYNC pulse (the pulse spans row
    /// boundaries; the width can exceed the lines in a character row).
    vsync_lines_left: u32,
    /// Edge flag: VSYNC became active during the last advance. Consumed by
    /// the runtime (the gate array's 2-line-after-VSYNC rule keys off it).
    vsync_start_flag: bool,
    /// Frame-stable geometry, latched at each frame's first scanline.
    pub latched: LatchedGeometry,
    /// Diagnostic ring of recent register writes (register, value) — the
    /// trail a raster-effect game leaves in the CRTC.
    pub writes: Vec<(u8, u8)>,
    /// The scanline the last advance() ended, if it crossed a boundary.
    /// Consumed by the runtime, which paints it onto the video canvas.
    pub ended_line: Option<EndedLine>,
    /// Set when the scanline that just ended was the frame's last: the next
    /// scanline starts a new frame (the runtime swaps the video canvases).
    pub frame_start_flag: bool,
    /// The running MA counter's word offset at the current character row's
    /// start: the previous rows' displayed characters, accumulated. While
    /// the character row counter is 0 the UM6845R re-reads R12/R13 at every
    /// scanline instead.
    ma_row_start: u16,
    /// Lines elapsed in the current frame (the canvas's y position).
    line_index: u32,
    /// Diagnostic: the (row, raster) of every VSYNC-start edge, for
    /// cadence forensics. Capped; drained by probes.
    pub vsync_edge_log: Vec<(u32, u32)>,
}

impl Crtc {
    pub fn default() -> Crtc {
        let mut crtc = Crtc {
            reg_select: 0,
            // Power-on screen base per the CPC firmware convention: R12 = 0x30
            // (video page bits 5-4 = 11 -> 0xC000-0xFFFF, word offset 0). The
            // remaining timing registers carry the firmware's display setup:
            // a 40-character by 25-row window of 8-line rows.
            registers: {
                let mut registers = [0x00; 16];
                registers[0] = 63; // 64 characters per line
                registers[1] = 40; // 40 displayed characters
                registers[2] = 46; // HSYNC position
                registers[3] = 0x8E; // sync widths
                registers[4] = 38; // 39 rows per frame
                registers[6] = 25; // 25 displayed rows
                registers[7] = 30; // vsync row
                registers[9] = 7; // 8 scanlines per row
                registers[12] = 0x30;
                registers
            },
            char_t: 0,
            char_col: 0,
            raster_line: 0,
            char_row: 0,
            vsync_active: false,
            vsync_lines_left: 0,
            vsync_start_flag: false,
            latched: LatchedGeometry::default(),
            writes: Vec::new(),
            ended_line: None,
            frame_start_flag: false,
            ma_row_start: 0,
            line_index: 0,
            vsync_edge_log: Vec::new(),
        };
        crtc.latch();
        crtc
    }

    fn chars_per_line(&self) -> u32 {
        (self.registers[0] as u32) + 1
    }

    /// Scanlines per character row (R9+1). The raster counter feeds the
    /// gate array's A13-A11, so each scanline of a row sits 0x800 apart.
    pub fn lines_per_row(&self) -> u32 {
        (self.registers[9] as u32 & 0x1F) + 1
    }

    /// Characters displayed per scanline (R1). This is also the character-row
    /// stride in video memory: the MA counter only advances during displayed
    /// characters and is captured for the next char-line when the raster
    /// counter wraps, so each character row starts R1 words (2·R1 bytes)
    /// after the previous one. Narrow-screen games program R1 = 32 and lay
    /// their screens out on that 64-byte stride.
    pub fn display_chars(&self) -> u32 {
        (self.registers[1] as u32).min(self.chars_per_line())
    }

    /// Character rows displayed per frame (R6).
    pub fn display_rows(&self) -> u32 {
        (self.registers[6] as u32) & 0x7F
    }

    fn rows_per_frame(&self) -> u32 {
        (self.registers[4] as u32 & 0x7F) + 1
    }

    /// VSYNC pulse width in scanlines; a programmed 0 means 16 on the CRTC
    /// types used in the CPC.
    fn vsync_width(&self) -> u32 {
        let width = (self.registers[3] as u32) >> 4;
        if width == 0 { 16 } else { width }
    }

    /// T-cycles remaining until the next scanline boundary.
    pub fn t_to_line_end(&self) -> u32 {
        self.chars_per_line() * CHAR_T - self.char_t
    }

    /// Latches the frame geometry from the current register file. Called at
    /// each frame's first scanline (and by tests that program registers
    /// without running the CRTC).
    pub fn latch(&mut self) {
        let (page, offset) = self.video_origin();
        self.latched = LatchedGeometry {
            chars_per_line: self.chars_per_line(),
            rows_per_frame: self.rows_per_frame(),
            lines_per_row: self.lines_per_row(),
            page,
            word_offset: offset,
        };
        self.ma_row_start = offset;
    }

    /// Advances the CRTC timing by `cycles` T-cycles. Returns the number of
    /// scanline boundaries crossed (the gate array counts one HSYNC falling
    /// edge per scanline). When boundaries are crossed, `ended_line` carries
    /// the LAST scanline that finished — with the video parameters the beam
    /// saw — and `frame_start_flag` marks a frame restart. Long instructions
    /// (block copies) cross many boundaries at once; `advance_cb` reports
    /// every one of them to the caller, which interleaves the gate array's
    /// per-line counters so the interrupt cadence stays frame-locked no
    /// matter how the caller chunks machine time.
    pub fn advance(&mut self, cycles: u32) -> u32 {
        self.advance_cb(cycles, &mut |_, _, _| {})
    }

    /// The per-line-reporting form of `advance`. `on_line` is called once per
    /// scanline boundary with the line that just ended, whether the VSYNC
    /// output rose at that boundary (the frame-fly edge), and — when the
    /// frame restarted at this boundary — the freshly latched geometry.
    pub fn advance_cb(
        &mut self,
        cycles: u32,
        on_line: &mut dyn FnMut(&EndedLine, bool, Option<LatchedGeometry>),
    ) -> u32 {
        let htotal = self.chars_per_line();
        let mut remaining = cycles;
        let mut lines = 0u32;
        self.ended_line = None;
        self.vsync_start_flag = false;
        while remaining > 0 {
            let step = remaining.min(htotal * CHAR_T - self.char_t);
            self.char_t += step;
            remaining -= step;
            if self.char_t >= htotal * CHAR_T {
                self.char_t -= htotal * CHAR_T;
                // The line that just ended, identified by its pre-increment
                // counters: state mutated since the last boundary belongs
                // to it, which is what the beam was showing.
                let ended_row = self.char_row;
                let ended_scanline = self.raster_line;
                let ended_index = self.line_index;
                self.char_col = 0;
                lines += 1;
                self.line_index += 1;
                self.raster_line += 1;
                let mut frame_restarts = false;
                if self.raster_line >= self.lines_per_row() {
                    self.raster_line = 0;
                    self.char_row += 1;
                    if self.char_row >= self.rows_per_frame() {
                        self.char_row = 0;
                        frame_restarts = true;
                    }
                }
                // The ended line's video parameters. While the char-row
                // counter is 0, the UM6845R re-reads R12/R13 at every
                // scanline (page bits included); later rows use the frame's
                // latched page and the MA accumulated to their row start.
                let (page, base_word) = if ended_row == 0 {
                    (((u16::from(self.registers[12]) >> 4) & 3) << 14,
                     ((u16::from(self.registers[12]) & 3) << 8) | u16::from(self.registers[13]))
                } else {
                    (self.latched.page, self.ma_row_start)
                };
                let r1 = self.display_chars();
                let line = EndedLine {
                    line_index: ended_index,
                    char_row: ended_row,
                    raster_line: ended_scanline,
                    vdisp: ended_row < self.display_rows(),
                    page,
                    base_word,
                    r1,
                };
                self.ended_line = Some(line.clone());
                // A char row ended with this boundary: the next row's MA
                // starts where this row's display stopped.
                if self.raster_line == 0 {
                    self.ma_row_start = ((u32::from(base_word) + r1) & 0x3FF) as u16;
                }
                if frame_restarts {
                    // The next scanline begins a new frame: the canvas pair
                    // swaps, the fresh geometry is latched, and the running
                    // MA restarts from the new screen base.
                    self.latch();
                    self.ma_row_start = self.latched.word_offset;
                    self.line_index = 0;
                    self.frame_start_flag = true;
                }
                // VSYNC starts when the vertical counter arrives at row R7
                // and lasts `width` scanlines across row boundaries.
                let row_start = self.raster_line == 0;
                if row_start && self.char_row == self.registers[7] as u32 {
                    self.vsync_lines_left = self.vsync_width();
                }
                let was_active = self.vsync_active;
                self.vsync_active = self.vsync_lines_left > 0;
                if self.vsync_active {
                    self.vsync_lines_left -= 1;
                }
                let vsync_edge = self.vsync_active && !was_active;
                if vsync_edge {
                    self.vsync_start_flag = true;
                    if self.vsync_edge_log.len() < 256 {
                        self.vsync_edge_log.push((self.char_row, self.raster_line));
                    }
                }
                let new_geometry = if frame_restarts { Some(self.latched) } else { None };
                on_line(&line, vsync_edge, new_geometry);
            }
        }
        lines
    }

    /// The live raster position: (character row, scanline within the row).
    pub fn raster_line(&self) -> u32 {
        self.char_row * self.lines_per_row() + self.raster_line
    }

    /// Consumes the VSYNC-start edge (true exactly once per frame).
    pub fn take_vsync_start(&mut self) -> bool {
        let flag = self.vsync_start_flag;
        self.vsync_start_flag = false;
        flag
    }

    /// The video origin, split the way the hardware wires it: the 16K video
    /// page (A15-A14, from R12 bits 5-4) and the word offset within it
    /// (A10-A1, from R12 bits 1-0 + R13).
    ///
    /// Per the CPC video address mapping: A15 = MA13, A14 = MA12, A13-A11 =
    /// the raster line (RA2-RA0), A10-A1 = MA9-MA0, A0 = the byte within
    /// the word (driven by the gate array). MA10/MA11 (R12 bits 3-2) are
    /// not connected on the CPC, so the word offset wraps at 1024 words
    /// (2KB per raster block) instead of addressing further memory.
    pub fn video_origin(&self) -> (u16, u16) {
        let page = (((self.registers[12] as u16) >> 4) & 0x03) << 14;
        let offset = (((self.registers[12] as u16) & 0x03) << 8) | self.registers[13] as u16;
        (page, offset)
    }

    /// The visible screen start address, from registers 12/13.
    pub fn start_address(&self) -> u16 {
        let (page, offset) = self.video_origin();
        page | (offset << 1)
    }

    /// Handles a write to the CRTC data port (0xBDxx).
    pub fn write_register(&mut self, value: u8) {
        if self.reg_select < 16 {
            let masked = match self.reg_select {
                4 | 6 | 7 => value & 0x7F,
                5 | 9 | 11 => value & 0x1F,
                10 => value & 0x7F,
                12 => value & 0x3F,
                _ => value,
            };
            self.registers[self.reg_select as usize] = masked;
            self.writes.push((self.reg_select, masked));
            if self.writes.len() > 8192 {
                self.writes.remove(0);
            }
        }
    }

    /// Handles an IN from the CRTC status port (0xBFxx): registers 12-17 are
    /// readable, everything else returns 0.
    pub fn read_register(&self) -> u8 {
        if (12..=17).contains(&self.reg_select) {
            if self.reg_select < 16 {
                return self.registers[self.reg_select as usize];
            }
            return 0; // registers 16/17 are light-pen; not modelled
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::{Crtc, CHAR_T};

    fn programmed_crtc() -> Crtc {
        // The 6128 boot's values: R0=63 (64 chars/line), R9=7 (8 lines/row),
        // R4=38 (39 rows = 312 lines), R7=30 (vsync row), R3=0x8E (vsync
        // width 8 lines).
        let mut crtc = Crtc::default();
        crtc.registers[0] = 63;
        crtc.registers[3] = 0x8E;
        crtc.registers[4] = 38;
        crtc.registers[7] = 30;
        crtc.registers[9] = 7;
        crtc
    }

    #[test]
    fn test_register_masks() {
        let mut crtc = Crtc::default();
        crtc.reg_select = 12;
        crtc.write_register(0xFF); // masked to 0x3F
        assert_eq!(crtc.registers[12], 0x3F);
        crtc.reg_select = 9;
        crtc.write_register(0xFF); // masked to 0x1F
        assert_eq!(crtc.registers[9], 0x1F);
        crtc.reg_select = 13;
        crtc.write_register(0xAB); // unmasked
        assert_eq!(crtc.registers[13], 0xAB);
    }

    #[test]
    fn test_start_address() {
        let mut crtc = Crtc::default();
        // Firmware default R12 = 0x30: video page 3 (0xC000), offset 0.
        assert_eq!(crtc.start_address(), 0xC000);
        // BASIC overscan example: R12 = 0x30 | page, R13 = word offset.
        // Word offset 0x128 -> byte offset 0x250 (A0 is always 0).
        crtc.reg_select = 12;
        crtc.write_register(0x31);
        crtc.reg_select = 13;
        crtc.write_register(0x28);
        assert_eq!(crtc.start_address(), 0xC250);
        // MA10/MA11 (R12 bits 3-2) are not connected and must not leak in.
        crtc.reg_select = 12;
        crtc.write_register(0x3C);
        crtc.reg_select = 13;
        crtc.write_register(0x00);
        assert_eq!(crtc.start_address(), 0xC000);
    }

    #[test]
    fn test_display_window_accessors() {
        // Firmware-like defaults: a 40x25 window of 8-line rows.
        let mut crtc = Crtc::default();
        assert_eq!(crtc.display_chars(), 40);
        assert_eq!(crtc.display_rows(), 25);
        assert_eq!(crtc.lines_per_row(), 8);
        // Cybernoid II's narrow window: R1 = 32 chars, R6 = 24 rows.
        crtc.registers[1] = 0x20;
        crtc.registers[6] = 0x18;
        assert_eq!(crtc.display_chars(), 32);
        assert_eq!(crtc.display_rows(), 24);
        // R1 is sampled no wider than the line total (R0+1 = 64).
        crtc.registers[1] = 0xFF;
        assert_eq!(crtc.display_chars(), 64);
    }

    #[test]
    fn test_read_range() {
        let mut crtc = Crtc::default();
        crtc.registers[13] = 0x42;
        crtc.reg_select = 13;
        assert_eq!(crtc.read_register(), 0x42);
        crtc.reg_select = 3; // write-only
        assert_eq!(crtc.read_register(), 0);
        crtc.reg_select = 17; // readable per spec, not modelled
        assert_eq!(crtc.read_register(), 0);
    }

    #[test]
    fn test_line_and_frame_cadence() {
        let mut crtc = programmed_crtc();
        // One scanline = 64 chars x 4 T-cycles = 256.
        assert_eq!(crtc.advance(255), 0);
        assert_eq!(crtc.advance(1), 1);
        // A full programmed frame is 312 scanlines.
        let mut lines = 0;
        for _ in 0..312 {
            lines += crtc.advance(256);
        }
        assert_eq!(lines, 312);
    }

    #[test]
    fn test_vsync_window() {
        let mut crtc = programmed_crtc();
        // VSYNC row 30, 8 lines per row: the pulse spans lines 240-247.
        for _ in 0..239 {
            crtc.advance(256);
        }
        assert!(!crtc.vsync_active);
        crtc.advance(256);
        assert!(crtc.vsync_active, "vsync must start on row 30 (line 240)");
        assert!(crtc.take_vsync_start());
        assert!(!crtc.take_vsync_start(), "edge must be consumed once");
        for _ in 0..7 {
            crtc.advance(256);
            assert!(crtc.vsync_active, "pulse width is 8 scanlines");
        }
        crtc.advance(256);
        assert!(!crtc.vsync_active, "line 248 is past the 8-line pulse");
    }

    #[test]
    fn test_vsync_width_zero_means_sixteen() {
        let mut crtc = programmed_crtc();
        crtc.registers[3] = 0x0E; // vsync width nibble 0 => 16 lines
        for _ in 0..239 {
            crtc.advance(256);
        }
        crtc.advance(256);
        assert!(crtc.vsync_active);
        for _ in 0..15 {
            crtc.advance(256);
            assert!(crtc.vsync_active);
        }
        crtc.advance(256);
        assert!(!crtc.vsync_active);
    }

    #[test]
    fn test_char_t_to_line_end() {
        let crtc = programmed_crtc();
        assert_eq!(crtc.t_to_line_end(), 64 * CHAR_T);
    }

    #[test]
    fn test_geometry_latches_only_at_frame_start() {
        // A mid-frame write to the screen base registers must not disturb
        // the running frame: the latch only updates at the frame's first
        // scanline, where the frame-start flag also fires.
        let mut crtc = programmed_crtc();
        for _ in 0..312 {
            crtc.advance(256);
        }
        assert!(crtc.frame_start_flag, "the frame wrap sets the flag");
        crtc.frame_start_flag = false;
        assert_eq!(crtc.latched.page, 0xC000);

        // Half a frame in, reprogram the screen base.
        for _ in 0..156 {
            crtc.frame_start_flag = false;
            crtc.advance(256);
        }
        crtc.reg_select = 12;
        crtc.write_register(0x10); // page bits -> 0x4000
        crtc.reg_select = 13;
        crtc.write_register(0x40);
        assert_eq!(crtc.latched.page, 0xC000, "mid-frame write must not re-latch");
        // Run to the frame's end: the wrap latches the new base.
        for _ in 0..156 {
            crtc.frame_start_flag = false;
            crtc.advance(256);
        }
        assert_eq!(crtc.latched.page, 0x4000, "the new frame latches the new base");
        assert!(crtc.frame_start_flag);
    }

    #[test]
    fn test_ended_line_carries_video_parameters() {
        // Per-scanline ended-line info: position, window membership, and
        // the MA accumulated row base (r1 words per row from the screen
        // base; row 0 re-reads R12/R13 live).
        let mut crtc = programmed_crtc();
        crtc.advance(256); // line 0 ends
        let line = crtc.ended_line.expect("a boundary was crossed");
        assert_eq!((line.line_index, line.char_row, line.raster_line), (0, 0, 0));
        assert!(line.vdisp, "row 0 is inside R6 = 25");
        assert_eq!((line.page, line.base_word), (0xC000, 0), "row 0 reads R12/R13 live");
        assert_eq!(line.r1, 40);

        // Advance to the end of row 1 (line 8's end boundary): its base is
        // the MA accumulated over row 0's 40 characters.
        for _ in 0..7 {
            crtc.advance(256);
            crtc.ended_line = None;
        }
        crtc.advance(256);
        let line = crtc.ended_line.expect("a boundary was crossed");
        assert_eq!((line.line_index, line.char_row, line.raster_line), (8, 1, 0));
        assert_eq!(line.base_word, 40, "row 1 starts after row 0's 40 chars");
    }
}
