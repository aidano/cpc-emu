use std::ops::Add;
use std::thread::{self};
use std::time::{self, SystemTime};

///////////////////////
//
// Runtime components - memory, registers, instruction set
//
/////////////////////
use crate::memory::{Memory, Registers, AddressBus, DataBus};
use crate::instruction_set::{self, Op};
use crate::video::GateArray;
use crate::video::canvas::Video;
use crate::audio::AudioProducer;
use crate::dsk::Dsk;
use crate::devices::{crtc::Crtc, fdc::Fdc, keyboard::Keyboard, ppi::Ppi, psg::Psg};

use log::{debug, error, trace};

/// The gate array raises its interrupt every 52 scanlines; one scanline is
/// 64 characters of 4 T-cycles (256 T-cycles) on the CPC.
pub const LINE_T: u32 = 256;
pub const IRQ_PERIOD: u32 = 52 * LINE_T;

/// The gate array raises its interrupt every 52 HSYNC edges; counted in
/// scanlines so the counter and the VSYNC+2 reset share one clock.
pub const IRQ_LINES: u32 = 52;

/// The machine (Z80, PSG, CRTC) runs at 4MHz: 250ns per T-cycle.
pub const Z80_CLOCK_HZ: u64 = 4_000_000;

/// 50 frames per second at 4MHz: the T-cycles executed per display frame.
pub const CYCLES_PER_FRAME: u32 = 80_000;

/// Audio renders in slices of this many machine cycles (~5ms at 4MHz): PSG
/// register writes reach the audio promptly, and each push to the output
/// ring stays small and smooth.
const AUDIO_SLICE_CYCLES: u64 = 20_000;

pub struct RuntimeComponents {
    pub mem: Memory,
    pub registers: Registers,
    pub address_bus: AddressBus,
    pub data_bus: DataBus,
    pub gate_array: GateArray,
    pub ppi: Ppi,
    pub psg: Psg,
    pub crtc: Crtc,
    pub keyboard: Keyboard,
    /// µPD765 floppy disc controller (the 6128's internal interface).
    pub fdc: Fdc,
    /// T-cycles since the gate array's 52-line interrupt counter last
    /// restarted. Also drives the block-op interrupt-yield projection.
    pub cycles_since_irq: u32,
    /// Gate array interrupt counter in CRTC scanlines since the last
    /// 52-line crossing. Counted on the same HSYNC edges as the VBL reset,
    /// so the frame-anchored crossing and the VSYNC+2 reset can never race
    /// across instruction-boundary quantization.
    pub lines_since_irq: u32,
    /// Diagnostics, drained by the host once per second: acknowledged
    /// interrupts, and for IM 2 the handler address the vector table
    /// produced — a game taking over the interrupt regime is visible here.
    pub interrupts_ack: u32,
    pub last_im2_target: u16,
    /// Frame-fly-aligned interrupt assertions (the VSYNC+2 counter reset
    /// issuing an interrupt while the 52-line counter is below 32): the
    /// firmware keys its keyboard scan to this event, so a rate other than
    /// the frame rate breaks the input machinery's cadence.
    pub frame_fly_fires: u32,
    /// The double-buffered video canvas, painted scanline by scanline as
    /// the CRTC advances, so raster-effect games (mid-frame mode/palette/
    /// base programming, just-in-time sprite draws) appear as the beam
    /// produced them.
    pub video: Video,
    /// Diagnostic ring of recent I/O port accesses (PC, port, value,
    /// raster line, read?) — the chip-select trail a raster game leaves
    /// is visible here.
    pub io_log: Vec<(u16, u16, u8, u32, bool)>,
    /// Diagnostic: when set, every keyboard-matrix read prints to stderr.
    pub debug_matrix_trace: bool,
    /// Diagnostic: the PC each maskable interrupt interrupted (the return
    /// address pushed at acknowledge time), for cadence forensics.
    pub last_interrupt_pc: u16,
    /// Diagnostics: interrupt-assert sources (the 52-line counter wrap and
    /// the VSYNC+2 reset), for cadence forensics.
    pub irq_from_line_cross: u32,
    pub irq_from_vsync_reset: u32,
}

impl RuntimeComponents {
    pub fn default() -> RuntimeComponents {
        let mem = Memory::default();
        let registers: Registers = Registers::default();
        let address_bus = AddressBus { value: 0 };
        let data_bus = DataBus { };
        let gate_array = GateArray::default();
        let ppi = Ppi::default();
        let psg = Psg::default();
        let crtc = Crtc::default();
        let keyboard = Keyboard::default();
        let fdc = Fdc::default();
        // The drawing canvas starts sized to the CRTC's initial latch.
        let mut video = Video::default();
        video.begin_frame(crtc.latched);
        RuntimeComponents { mem, registers, address_bus, data_bus, gate_array, ppi, psg, crtc, keyboard, fdc, cycles_since_irq: 0, lines_since_irq: 0, interrupts_ack: 0, last_im2_target: 0, frame_fly_fires: 0, video, io_log: Vec::new(), debug_matrix_trace: false, last_interrupt_pc: 0, irq_from_line_cross: 0, irq_from_vsync_reset: 0 }
    }

    /// Routes an OUT to the right device. Decode follows the hardware: chips
    /// select on high-byte bit ranges; the RAM configuration
    /// is identified by the written value and can overlap other decodes.
    pub fn port_out(&mut self, port: u16, value: u8) {
        self.log_io(port, value, false);
        let high = (port >> 8) as u8;

        // Gate array: selected when address bits 15-14 are 01 (0x4000-0x7FFF).
        if high & 0xC0 == 0x40 {
            self.gate_array.write(value);
            self.mem.lower_rom_enabled = self.gate_array.lower_rom_enabled;
            self.mem.upper_rom_enabled = self.gate_array.upper_rom_enabled;
            if self.gate_array.pending_interrupt_resync {
                self.gate_array.pending_interrupt_resync = false;
                // The RMR "delay Z80 interrupt" bit clears the gate array's
                // interrupt counter (and any pending INT) so the tick
                // cadence realigns with the firmware.
                self.cycles_since_irq = 0;
                self.gate_array.irq_pending = false;
            }
        }        // RAM configuration: ports 0x0000-0x7FFF with data bits 7-6 = 11.
        if high & 0x80 == 0 && value & 0xC0 == 0xC0 {
            trace!("RAM config -> {:02X}", value);
            self.mem.set_ram_config(value);
        }
        // CRTC: register select (0xBCxx) and data write (0xBDxx).
        if high & 0x40 == 0 {
            match high & 3 {
                0 => {
                    self.crtc.reg_select = value;
                    self.log_io(port, value, false);
                }
                1 => {
                    self.crtc.write_register(value);
                    self.log_io(port, value, false);
                }
                _ => {}
            }
        }
        // Upper ROM select (0xC0xx-0xDFxx): stored; only BASIC is fitted so
        // every selection maps to it.
        if high & 0x20 == 0 {
            self.mem.set_upper_rom_number(value);
        }
        // Floppy disc interface (selected when address bit 10 is reset):
        // &FA7E = motor flip-flop (write bit 0), &FB7F = FDC data register.
        if high == 0xFA {
            self.fdc.set_motor(value & 1 == 1);
        } else if high == 0xFB {
            if port & 1 == 1 {
                self.fdc.write_data(value);
            }
        }
        // Printer port (0xE0xx-0xFFxx with bit 4 clear): data ignored.
        // PPI (0xF0xx-0xF7xx).
        if high & 0x08 == 0 {
            self.ppi.write(high & 3, value, &mut self.psg);
        }
    }

    /// Routes an IN from the right device.
    /// Diagnostic ring: I/O port accesses with the accessing PC and the
    /// CRTC's raster position.
    fn log_io(&mut self, port: u16, value: u8, is_read: bool) {
        if self.io_log.len() >= 8192 {
            self.io_log.remove(0);
        }
        self.io_log.push((self.registers.pc.get(), port, value, self.crtc.raster_line(), is_read));
    }

    /// Routes an IN from the right device.
    pub fn port_in(&mut self, port: u16) -> u8 {
        let value = self.port_in_inner(port);
        self.log_io(port, value, true);
        value
    }

    /// The port decode proper (the diagnostic ring wraps it to capture
    /// reads as well as writes).
    fn port_in_inner(&mut self, port: u16) -> u8 {
        let high = (port >> 8) as u8;

        // CRTC status port (0xBFxx): registers 12-17 readable.
        if high & 0x40 == 0 && high & 3 == 3 {
            return self.crtc.read_register();
        }
        // Floppy disc interface: &FA7E motor latch is write-only;
        // &FB7E = main status register, &FB7F = data register.
        if high == 0xFA {
            return 0xFF;
        }
        if high == 0xFB {
            return match port & 1 {
                0 => self.fdc.read_status(),
                _ => self.fdc.read_data(),
            };
        }
        // PPI (0xF0xx-0xF7xx).
        if high & 0x08 == 0 {
            let vsync = self.crtc.vsync_active;
            let row = self.keyboard.row(self.ppi.keyboard_line & 0x0F);
            let value = self.ppi.read(high & 3, Some(row), vsync, &self.psg);
            if self.debug_matrix_trace
                && self.ppi.last_read_was_matrix
                && self.crtc.raster_line() < 600
            {
                eprintln!(
                    "MATRIX read line={} value={:02X} row_given={:02X} psg.ctrl={:02X} sel={} reg7={:02X} @ {:04X}",
                    self.ppi.keyboard_line & 0x0F,
                    value,
                    row,
                    self.psg.control,
                    self.psg.reg_select,
                    self.psg.registers[7],
                    self.registers.pc.get()
                );
            }
            // Attribute matrix reads to the reading code: the firmware's
            // scan routine and a game's own polling loop are told apart by
            // their PCs in the once-per-second diagnostics.
            if self.ppi.last_read_was_matrix {
                let pc = self.registers.pc.get();
                *self.ppi.keyboard_read_pcs.entry(pc).or_insert(0) += 1;
            }
            return value;
        }
        0xFF
    }
}

pub struct Runtime {
    pub components: RuntimeComponents,
    /// Sample producer for the live audio stream; absent when audio is
    /// muted, unsupported, or no device opened.
    pub audio: Option<AudioProducer>,
    /// Scratch buffer reused across audio renders.
    audio_scratch: Vec<f32>,
    /// Audio production owed by executed machine time but not yet rendered,
    /// in exact units of T-cycles × sample rate (no fractional loss).
    audio_owed_x: u64,
    // Once-per-second audio diagnostics.
    audio_diag_last_log: Option<std::time::Instant>,
    audio_diag_calls: u32,
    audio_diag_samples: u64,
    /// Machine T-cycles executed since the last diagnostics line.
    audio_diag_cycles: u64,
}

impl Runtime {

    pub fn default() -> Runtime {
        Runtime {
            components: RuntimeComponents::default(),
            audio: None,
            audio_scratch: Vec::new(),
            audio_owed_x: 0,
            audio_diag_last_log: None,
            audio_diag_calls: 0,
            audio_diag_samples: 0,
            audio_diag_cycles: 0,
        }
    }

    pub fn load_rom_from_bytes(&mut self, bytes: &[u8]) {
        match bytes.len() {
            0x4000 => {
                let mut rom = [0u8; 0x4000];
                rom.copy_from_slice(bytes);
                self.components.mem.load_os_rom(&rom);
            },
            0x8000 => {
                let (os, expansion) = bytes.split_at(0x4000);
                let mut os_rom = [0u8; 0x4000];
                os_rom.copy_from_slice(os);
                let mut expansion_rom = [0u8; 0x4000];
                expansion_rom.copy_from_slice(expansion);
                self.components.mem.load_os_rom(&os_rom);
                self.components.mem.load_expansion_rom(&expansion_rom);
            },
            _ => {
                error!("Unexpected ROM size: {}", bytes.len());
                assert!(false);
            }
        }
    }

    /// Fits an expansion ROM into the given upper ROM slot (e.g. AMSDOS
    /// into slot 7, the 6128's internal disc interface convention).
    pub fn load_expansion_rom_into_slot(&mut self, bytes: &[u8; 0x4000], slot: u8) {
        self.components.mem.load_expansion_rom_into_slot(bytes, slot);
    }

    /// Inserts (or removes, with None) the disc image in drive 0.
    pub fn insert_disk(&mut self, disk: Option<Dsk>) {
        self.components.fdc.set_disk(disk);
    }

    /// Returns the machine to its power-on state, like a hardware reset:
    /// the CPU and peripherals reinitialise and ROMs page back in, while
    /// the ROM images and the inserted disc survive (a reset does not
    /// eject drives) and RAM keeps its contents (the firmware wipes what
    /// it needs during boot). The audio device rate set up at startup is
    /// preserved.
    pub fn reset(&mut self) {
        let sample_rate = self.components.psg.sample_rate;
        self.components.mem.reset_keep_contents();
        self.components.registers = Registers::default();
        self.components.gate_array = GateArray::default();
        self.components.ppi = Ppi::default();
        self.components.psg = Psg::default();
        self.components.psg.sample_rate = sample_rate;
        self.components.crtc = Crtc::default();
        self.components.keyboard = Keyboard::default();
        self.components.fdc.reset();
        self.components.cycles_since_irq = 0;
        self.components.lines_since_irq = 0;
        self.components.interrupts_ack = 0;
        self.components.last_im2_target = 0;
        self.components.frame_fly_fires = 0;
        self.components.last_interrupt_pc = 0;
        self.components.irq_from_line_cross = 0;
        self.components.irq_from_vsync_reset = 0;
        self.audio_owed_x = 0;
    }

    /// Fetches, decodes and executes a single instruction.
    /// Returns the number of T-cycles consumed.
    pub fn step(&mut self) -> u32 {
        self.components.mem.diagnostics_step += 1;
        let pc_before = self.components.registers.pc.get();
        self.components.mem.watch_pc = pc_before;

        let op = instruction_set::decode::decode(&self.components.mem, &mut self.components.registers.pc);
        let pc_after = self.components.registers.pc.get();

        let cycles = instruction_set::ops::execute(&op, &mut self.components);

        // EI takes effect after the instruction following it: the delay flag
        // survives this boundary only when EI itself just executed.
        if !matches!(op, Op::Ei) {
            self.components.registers.ei_delay = false;
        }

        // The R register is incremented on every opcode fetch (M1 cycle).
        let r = self.components.registers.r.get();
        self.components.registers.r.set((r & 0x80) | ((r.wrapping_add(1)) & 0x7F));

        // The instruction trace is only materialised when trace logging is
        // on: building it for every fetch would emit millions of lines a
        // second and throttle the machine, so `RUST_LOG=debug` stays quiet
        // and fast; `RUST_LOG=cpc_emu::runtime=trace` opts into the flood.
        if log::log_enabled!(log::Level::Trace) {
            let machine_code: String = (pc_before..pc_after)
                .map(|addr| format!("{:02X}", self.components.mem.read(addr)))
                .collect::<Vec<String>>()
                .join(" ");
            let assembly = instruction_set::assembly(&op);
            let hl = self.components.registers.get16(crate::memory::R16::HL);
            let bc = self.components.registers.get16(crate::memory::R16::BC);
            let de = self.components.registers.get16(crate::memory::R16::DE);
            let iy = self.components.registers.get16(crate::memory::R16::IY);
            let af = self.components.registers.get16(crate::memory::R16::AF);
            trace!("{:0>8X} {:0>4X}\t{: <14}\t{: <20}\t({} cycles)\tAF:{:04X} HL:{:04X} DE:{:04X} BC:{:04X} IY:{:04X} SP:{:04X}", self.components.mem.diagnostics_step, pc_before, machine_code, assembly, cycles, af, hl, de, bc, iy, self.components.registers.sp.get());
        }
        cycles
    }

    /// Runs for approximately `budget` T-cycles, servicing the gate array's
    /// 52-scanline interrupt as boundaries are crossed. Returns the cycles
    /// actually consumed. Audio owed by the executed machine time is
    /// rendered in lockstep (see `clock_audio`).
    pub fn run_for_cycles(&mut self, budget: u32) -> u32 {
        let mut consumed: u32 = 0;
        while consumed < budget {
            if self.components.registers.halted {
                // A halted CPU only wakes via interrupts. Burn in line-sized
                // chunks so the CRTC/gate-array counters keep pace; if
                // interrupts are off, the halt is permanent for this budget
                // (matches the real lock-up).
                let burn = (budget - consumed).min(self.components.crtc.t_to_line_end());
                consumed += burn;
                self.audio_diag_cycles += burn as u64;
                self.advance_time(burn);
                self.clock_audio(burn);
                continue;
            }

            let cycles = self.step();
            consumed += cycles;
            self.audio_diag_cycles += cycles as u64;
            self.advance_time(cycles);
            self.clock_audio(cycles);
        }
        consumed
    }

    /// Accrues the audio owed by `cycles` of machine time and renders it in
    /// ~5ms slices.
    ///
    /// Production is tied to executed T-cycles, not host wall time, so the
    /// audio timeline always matches the machine's: a slow or jittery host
    /// slows sound and video together coherently instead of letting audio
    /// race ahead of (or behind) what is on screen, and PSG register writes
    /// land in the audio within one slice.
    fn clock_audio(&mut self, cycles: u32) {
        if self.audio.is_none() {
            return;
        }
        let rate = self.components.psg.sample_rate as u64;
        self.audio_owed_x = self.audio_owed_x.saturating_add(cycles as u64 * rate);
        self.render_owed_audio(false);
    }

    /// Renders any owed audio even below the slice threshold: hosts call
    /// this when pausing or shutting down so the stream ends clean.
    pub fn flush_audio(&mut self) {
        self.render_owed_audio(true);
    }

    /// Converts the owed machine time into samples and pushes them to the
    /// output ring. With `force` cleared, nothing renders until a full
    /// slice is owed; forced renders emit everything owed.
    fn render_owed_audio(&mut self, force: bool) {
        let Some(producer) = &self.audio else { return };
        let rate = self.components.psg.sample_rate as u64;
        if !force && self.audio_owed_x < AUDIO_SLICE_CYCLES * rate {
            return;
        }
        let mut samples = (self.audio_owed_x / Z80_CLOCK_HZ) as usize;
        self.audio_owed_x -= samples as u64 * Z80_CLOCK_HZ;

        // Trim for the few-ppm drift between the host pacing clock and the
        // audio device clock: when the ring creeps past a water mark, shed
        // (or add) one sample per render until it drifts back. The ~0.5%
        // speed modulation is inaudible, and the ring level stays bounded
        // forever instead of walking to overflow or underrun.
        let capacity = producer.capacity();
        let level = producer.len();
        if level * 2 >= capacity {
            samples = samples.saturating_sub(1);
        } else if level * 4 < capacity {
            samples += 1;
        }
        if samples == 0 {
            return;
        }
        if self.audio_scratch.len() < samples {
            self.audio_scratch.resize(samples, 0.0);
        }
        let scratch = &mut self.audio_scratch[..samples];
        self.components.psg.render_samples(scratch);
        producer.push(scratch);

        // Once-per-second metering: with RUST_LOG=debug this pins down any
        // mismatch between the machine-time production rate and the output
        // stream's drain rate.
        self.audio_diag_calls += 1;
        self.audio_diag_samples += samples as u64;
        let now = std::time::Instant::now();
        let elapsed_secs = match self.audio_diag_last_log {
            None => {
                self.audio_diag_last_log = Some(now);
                0.0
            }
            Some(prev) => now.duration_since(prev).as_secs_f64(),
        };
        if elapsed_secs >= 1.0 {
            let cycles_rate = self.audio_diag_cycles as f64 / elapsed_secs;
            debug!(
                "audio: {:.1} render calls/s, {:.0} samples/s, ring {}/{}, machine {:.0}% ({} T-cycles/s of 4MHz)",
                self.audio_diag_calls as f64 / elapsed_secs,
                self.audio_diag_samples as f64 / elapsed_secs,
                level,
                capacity - 1,
                cycles_rate / Z80_CLOCK_HZ as f64 * 100.0,
                cycles_rate,
            );
            self.audio_diag_last_log = Some(now);
            self.audio_diag_calls = 0;
            self.audio_diag_samples = 0;
            self.audio_diag_cycles = 0;
        }
    }

    /// Advances the CRTC and gate array timing by `cycles` T-cycles and
    /// services a held interrupt if one is pending.
    ///
    /// Interrupt semantics follow the gate array: a 6-bit counter increments
    /// on every HSYNC falling edge (one per scanline); at 52 it asserts INT
    /// and restarts. The counter is counted in CRTC lines — the same edges
    /// the VSYNC+2 reset uses — so a crossing that coincides with the reset
    /// is always processed first and never erased by instruction-boundary
    /// quantization. INT stays asserted until acknowledged, so crossings
    /// under DI latch at most one pending interrupt. Two HSYNCs after a
    /// VSYNC the counter is reset, issuing an interrupt only when the
    /// counter is below 32 (the frame-fly alignment the firmware relies on).
    /// On acknowledgement bit 5 of the counter clears, so the next interrupt
    /// cannot occur fewer than 32 scanlines later.
    fn advance_time(&mut self, cycles: u32) {
        self.components.cycles_since_irq += cycles;
        // The gate array's counters run per scanline boundary, interleaved
        // with the CRTC's advance: one HSYNC per line, the VSYNC+2 counter
        // reset two HSYNCs after a VSYNC edge, and the 52-line wrap. Long
        // instructions (block copies cross many lines at once) must produce
        // exactly the same cadence as line-granular execution — the
        // firmware's boot delay and its event machinery both count these
        // edges, so a chunk-dependent cadence reshuffles the boot order.
        // The canvas is painted line by line inside the same walk, so the
        // beam's output during a block copy is painted too.
        let ga = &mut self.components.gate_array;
        let lines_since_irq = &mut self.components.lines_since_irq;
        let cycles_since_irq = &mut self.components.cycles_since_irq;
        let frame_fly_fires = &mut self.components.frame_fly_fires;
        let irq_from_line_cross = &mut self.components.irq_from_line_cross;
        let irq_from_vsync_reset = &mut self.components.irq_from_vsync_reset;
        let video = &mut self.components.video;
        let mem = &self.components.mem;
        self.components.crtc.advance_cb(cycles, &mut |line, vsync_edge, new_geometry| {
            video.render_line(
                line.line_index,
                line.char_row,
                line.raster_line,
                line.vdisp,
                mem,
                ga,
                line.page,
                line.base_word,
                line.r1,
            );
            if let Some(geometry) = new_geometry {
                video.begin_frame(geometry);
            }
            // The gate array counts one HSYNC per scanline; at 52 it asserts
            // INT and restarts the counter (so a coinciding post-VSYNC check
            // sees the wrapped value).
            *lines_since_irq += 1;
            if *lines_since_irq >= IRQ_LINES {
                *lines_since_irq -= IRQ_LINES;
                *cycles_since_irq = 0;
                ga.irq_pending = true;
                *irq_from_line_cross += 1;
            }
            // Two HSYNCs after a VSYNC the counter is reset, issuing an
            // interrupt only when the counter is below 32 (the frame-fly
            // alignment the firmware relies on). The decrement counts the
            // edge's own line, matching the bulk semantics this replaces.
            if vsync_edge {
                ga.vsync_wait = 2;
            }
            if ga.vsync_wait > 0 {
                ga.vsync_wait -= 1;
                if ga.vsync_wait == 0 {
                    let below_32 = *lines_since_irq < 32;
                    *lines_since_irq = 0;
                    *cycles_since_irq = 0;
                    if below_32 {
                        ga.irq_pending = true;
                        *frame_fly_fires += 1;
                        *irq_from_vsync_reset += 1;
                    }
                }
            }
        });
        if self.components.gate_array.irq_pending {
            self.service_interrupt();
        }
    }

    /// Services a maskable interrupt if the gate array INT line is asserted,
    /// IFF1 is set and the EI delay has elapsed.
    fn service_interrupt(&mut self) {
        let registers = &mut self.components.registers;
        if !self.components.gate_array.irq_pending
            || !registers.iff1
            || registers.ei_delay
        {
            return;
        }
        self.components.gate_array.irq_pending = false;
        // Acknowledging the interrupt clears bit 5 of the gate array's
        // counter: the next interrupt cannot occur fewer than 32 scanlines
        // later.
        self.components.lines_since_irq %= 32;
        self.components.cycles_since_irq %= 32 * LINE_T;
        let return_address = registers.pc.get();
        self.components.last_interrupt_pc = return_address;
        registers.sp.push(&mut self.components.mem, return_address);
        self.components.interrupts_ack += 1;
        match registers.interrupt_mode {
            0 => {
                // Data bus acknowledges with 0xFF on a CPC, which decodes as RST 38h.
                registers.pc.set(0x0038);
                self.components.last_im2_target = 0;
            }
            2 => {
                let vector = ((registers.i.get() as u16) << 8) | 0xFF;
                let target = self.components.mem.read16(vector);
                registers.pc.set(target);
                self.components.last_im2_target = target;
            }
            _ => {
                registers.pc.set(0x0038);
                self.components.last_im2_target = 0;
            }
        }
        registers.iff1 = false;
        registers.iff2 = false;
        registers.halted = false;
        registers.ei_delay = false;
    }

    /// Headless run with real-time pacing. Display hosts use run_for_cycles instead.
    pub fn run(&mut self, start_address: u16) {
        self.components.registers.pc.set(start_address);
        loop {
            if self.components.registers.halted && !self.components.registers.iff1 {
                debug!("HALT with interrupts disabled at #{:04X}; stopping", self.components.registers.pc.get());
                return;
            }
            let cycles = self.run_for_cycles(IRQ_PERIOD);

            let start_time = SystemTime::now();
            let target_elapsed = cycles as u128 * 250u128; // 1 cycle is 250 nanoseconds on a 4Mhz chip.
            let mut elapsed = start_time.elapsed().unwrap().as_nanos();
            while elapsed < target_elapsed {
                thread::sleep(time::Duration::from_nanos(1));
                elapsed = start_time.elapsed().unwrap().as_nanos();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Runtime, RuntimeComponents, IRQ_PERIOD};
    use crate::instruction_set::{decode, ops, assembly, Op};
    use crate::memory::{AddressBus, DataBus, FlagsRegister, Memory, Registers, R16, R8};

    pub fn runtime() -> Runtime {
        Runtime::default()
    }

    /// Writes the given bytes at 0x0000 and steps the runtime, returning cycles.
    pub fn step_bytes(runtime: &mut Runtime, bytes: &[u8]) -> u32 {
        for (i, b) in bytes.iter().enumerate() {
            runtime.components.mem.write(i as u16, *b);
        }
        runtime.components.registers.pc.set(0);
        runtime.step()
    }

    #[test]
    fn test_call_ret_round_trip() {
        let mut rt = runtime();

        // CALL 0x0100: pushes the address of the *next* instruction (0x0003)
        let cycles = step_bytes(&mut rt, &[0xCD, 0x00, 0x01]);
        assert_eq!(cycles, 17);
        assert_eq!(rt.components.registers.pc.get(), 0x0100);
        assert_eq!(rt.components.registers.sp.get(), 0xFFFD);
        assert_eq!(rt.components.mem.read(0xFFFE), 0x00); // return address, high byte
        assert_eq!(rt.components.mem.read(0xFFFD), 0x03); // return address, low byte = next instruction

        // RET at the target resumes at the instruction after the CALL
        rt.components.mem.write(0x0100, 0xC9);
        let cycles = rt.step();
        assert_eq!(cycles, 10);
        assert_eq!(rt.components.registers.pc.get(), 0x0003);
        assert_eq!(rt.components.registers.sp.get(), 0xFFFF);
    }

    #[test]
    fn test_jr_cond_taken_and_not_taken() {
        let mut rt = runtime();

        // Taken: JR NZ,+4 with Z unset. PC after fetch is 2, target = 2 + 4 = 6.
        rt.components.registers.f.set_zero(false);
        let cycles = step_bytes(&mut rt, &[0x20, 0x04]);
        assert_eq!(cycles, 12);
        assert_eq!(rt.components.registers.pc.get(), 6);

        // Not taken: JR NZ,+4 with Z set. PC still advances past the instruction.
        rt.components.registers.f.set_zero(true);
        let cycles = step_bytes(&mut rt, &[0x20, 0x04]);
        assert_eq!(cycles, 7);
        assert_eq!(rt.components.registers.pc.get(), 2);
    }

    #[test]
    fn test_jp_hl_via_pointer() {
        let mut rt = runtime();
        rt.components.registers.h.set(0x12);
        rt.components.registers.l.set(0x34);
        let cycles = step_bytes(&mut rt, &[0xE9]);
        assert_eq!(cycles, 4);
        assert_eq!(rt.components.registers.pc.get(), 0x1234);
    }

    #[test]
    fn test_step_ld_bc_nn() {
        let mut rt = runtime();
        let cycles = step_bytes(&mut rt, &[0x01, 0x34, 0x12]);
        assert_eq!(cycles, 10);
        assert_eq!(rt.components.registers.b.get(), 0x12);
        assert_eq!(rt.components.registers.c.get(), 0x34);
        assert_eq!(rt.components.registers.pc.get(), 3);
    }

    #[test]
    fn test_step_jr_negative() {
        let mut rt = runtime();
        // JR -2 at 0x0000: PC after fetch is 2; 2 - 2 = 0
        let cycles = step_bytes(&mut rt, &[0x18, 0xFE]);
        assert_eq!(cycles, 12);
        assert_eq!(rt.components.registers.pc.get(), 0);
    }

    #[test]
    fn test_step_xor_a() {
        let mut rt = runtime();
        rt.components.registers.a.set(0xAA);
        step_bytes(&mut rt, &[0xAF]);
        assert_eq!(rt.components.registers.a.get(), 0);
        assert!(rt.components.registers.f.zero());
        assert!(!rt.components.registers.f.carry());
    }

    #[test]
    fn test_step_ld_addr_hl_writes_both_bytes() {
        let mut rt = runtime();
        rt.components.registers.h.set(0x40);
        rt.components.registers.l.set(0x00);
        rt.components.registers.b.set(0x12);
        rt.components.registers.c.set(0x34);
        // LD (0x8000),HL then LD (0x8002),BC
        step_bytes(&mut rt, &[0x22, 0x00, 0x80]);
        step_bytes(&mut rt, &[0xED, 0x43, 0x02, 0x80]);
        assert_eq!(rt.components.mem.read(0x8000), 0x00);
        assert_eq!(rt.components.mem.read(0x8001), 0x40);
        assert_eq!(rt.components.mem.read(0x8002), 0x34);
        assert_eq!(rt.components.mem.read(0x8003), 0x12);
    }

    #[test]
    fn test_step_push_pop_ix() {
        let mut rt = runtime();
        rt.components.registers.ixh.set(0xAB);
        rt.components.registers.ixl.set(0xCD);
        step_bytes(&mut rt, &[0xDD, 0xE5]); // PUSH IX
        assert_eq!(rt.components.registers.sp.get(), 0xFFFD);
        rt.components.registers.ixh.set(0);
        rt.components.registers.ixl.set(0);
        step_bytes(&mut rt, &[0xDD, 0xE1]); // POP IX
        assert_eq!(rt.components.registers.get16(crate::memory::R16::IX), 0xABCD);
    }

    #[test]
    fn test_step_ld_ix_plus_d() {
        let mut rt = runtime();
        rt.components.registers.ixh.set(0x80);
        rt.components.registers.ixl.set(0x00);
        // DD 46 05 = LD B,(IX+5)
        let cycles = step_bytes(&mut rt, &[0xDD, 0x46, 0x05]);
        assert_eq!(cycles, 19);
        assert_eq!(rt.components.registers.b.get(), rt.components.mem.read(0x8005));
    }

    #[test]
    fn test_step_rlca() {
        let mut rt = runtime();
        rt.components.registers.a.set(1);
        step_bytes(&mut rt, &[0x07]);
        assert_eq!(rt.components.registers.a.get(), 2);
        rt.components.registers.a.set(255);
        step_bytes(&mut rt, &[0x07]);
        assert_eq!(rt.components.registers.a.get(), 255);
        assert!(rt.components.registers.f.carry());
    }

    #[test]
    fn test_step_djnz() {
        let mut rt = runtime();
        rt.components.registers.b.set(2);
        // DJNZ 0x04: B=2 -> 1, jump taken, target = 2 + 4 = 6
        let cycles = step_bytes(&mut rt, &[0x10, 0x04]);
        assert_eq!(cycles, 13);
        assert_eq!(rt.components.registers.pc.get(), 6);
        assert_eq!(rt.components.registers.b.get(), 1);
    }

    #[test]
    fn test_step_sbc_a_n() {
        let mut rt = runtime();
        rt.components.registers.a.set(0x11);
        rt.components.registers.f.set(0x01); // carry set
        let cycles = step_bytes(&mut rt, &[0xDE, 0x01]);
        assert_eq!(cycles, 7);
        assert_eq!(rt.components.registers.a.get(), 0x0F);
    }

    #[test]
    fn test_step_sub_n_cycles() {
        let mut rt = runtime();
        rt.components.registers.a.set(5);
        let cycles = step_bytes(&mut rt, &[0xD6, 0x03]);
        assert_eq!(cycles, 7);
        assert_eq!(rt.components.registers.a.get(), 2);
    }

    #[test]
    fn test_step_ldir_copies_block() {
        let mut rt = runtime();
        rt.components.registers.h.set(0x10);
        rt.components.registers.l.set(0x00);
        rt.components.registers.d.set(0x20);
        rt.components.registers.e.set(0x00);
        rt.components.registers.b.set(0x00);
        rt.components.registers.c.set(0x03);
        for i in 0..3 {
            rt.components.mem.write(0x1000 + i, 0xA0 + i as u8);
        }
        let cycles = step_bytes(&mut rt, &[0xED, 0xB0]);
        assert_eq!(cycles, 16 + 21 * 2);
        assert_eq!(rt.components.mem.read(0x2000), 0xA0);
        assert_eq!(rt.components.mem.read(0x2001), 0xA1);
        assert_eq!(rt.components.mem.read(0x2002), 0xA2);
        assert_eq!(rt.components.registers.get16(crate::memory::R16::BC), 0);
        assert_eq!(rt.components.registers.get16(crate::memory::R16::HL), 0x1003);
        assert_eq!(rt.components.registers.get16(crate::memory::R16::DE), 0x2003);
    }

    #[test]
    fn test_step_rst() {
        let mut rt = runtime();
        let cycles = step_bytes(&mut rt, &[0xFF]); // RST 38h
        assert_eq!(cycles, 11);
        assert_eq!(rt.components.registers.pc.get(), 0x38);
        assert_eq!(rt.components.registers.sp.get(), 0xFFFD);
        assert_eq!(rt.components.mem.read(0xFFFE), 0x00); // pushed PC (high byte)
        assert_eq!(rt.components.mem.read(0xFFFD), 0x01); // pushed PC (low byte)
    }

    #[test]
    fn test_step_halt_sets_flag() {
        let mut rt = runtime();
        step_bytes(&mut rt, &[0x76]);
        assert!(rt.components.registers.halted);
    }

    #[test]
    fn test_interrupt_pushes_return_address_and_returns() {
        let mut rt = runtime();
        // EI at 0x0000, then JR -2 self-loop at 0x0001
        rt.components.mem.write(0x0000, 0xFB);
        rt.components.mem.write(0x0001, 0x18);
        rt.components.mem.write(0x0002, 0xFE);
        // IRQ handler at 0x0038: INC A; RET
        rt.components.mem.write(0x0038, 0x3C);
        rt.components.mem.write(0x0039, 0xC9);
        rt.components.registers.pc.set(0);
        rt.step(); // EI (delay active)
        rt.step(); // JR self-loop

        rt.run_for_cycles(IRQ_PERIOD * 3);

        assert!(rt.components.registers.a.get() >= 1, "handler should have run at least once");
        assert_eq!(rt.components.registers.sp.get(), 0xFFFF, "handler RET must restore SP");
    }

    #[test]
    fn test_interrupt_wakes_halt() {
        let mut rt = runtime();
        // EI; HALT
        rt.components.mem.write(0x0000, 0xFB);
        rt.components.mem.write(0x0001, 0x76);
        // Handler: INC A; JR -3 (loop back to 0x38)
        rt.components.mem.write(0x0038, 0x3C);
        rt.components.mem.write(0x0039, 0x18);
        rt.components.mem.write(0x003A, 0xFD);
        rt.components.registers.pc.set(0);
        rt.step(); // EI
        rt.step(); // HALT
        assert!(rt.components.registers.halted);

        rt.run_for_cycles(IRQ_PERIOD * 2);
        assert!(!rt.components.registers.halted, "interrupt should wake the CPU from HALT");
        assert!(rt.components.registers.a.get() >= 1);
    }

    #[test]
    fn test_ei_di_blocks_interrupt() {
        let mut rt = runtime();
        // EI; DI; JR -2 self-loop
        rt.components.mem.write(0x0000, 0xFB);
        rt.components.mem.write(0x0001, 0xF3);
        rt.components.mem.write(0x0002, 0x18);
        rt.components.mem.write(0x0003, 0xFE);
        rt.components.mem.write(0x0038, 0x3C); // handler: INC A
        rt.components.registers.pc.set(0);
        rt.step(); // EI
        rt.step(); // DI
        rt.step(); // JR

        rt.run_for_cycles(IRQ_PERIOD * 3);

        assert_eq!(rt.components.registers.pc.get(), 2, "no interrupt may fire after EI;DI");
        assert_eq!(rt.components.registers.a.get(), 0);
    }

    #[test]
    fn test_di_blocks_interrupt() {
        let mut rt = runtime();
        // DI; JR -2 self-loop
        rt.components.mem.write(0x0000, 0xF3);
        rt.components.mem.write(0x0001, 0x18);
        rt.components.mem.write(0x0002, 0xFE);
        rt.components.mem.write(0x0038, 0x3C);
        rt.components.registers.pc.set(0);
        rt.step(); // DI
        rt.step(); // JR

        rt.run_for_cycles(IRQ_PERIOD * 2);
        assert_eq!(rt.components.registers.a.get(), 0);
    }

    #[test]
    fn test_keyboard_reads_attributed_to_the_reading_pc() {
        let mut rt = runtime();
        // The firmware's scan protocol through the real port addresses:
        // latch PSG register 14, then port A input with the PSG control
        // lines in read mode and matrix line 7 in port C.
        rt.components.port_out(0xF700, 0x80); // all ports output
        rt.components.port_out(0xF600, 0xC0); // PSG latch-address mode
        rt.components.port_out(0xF400, 14);   // select PSG register 14
        rt.components.port_out(0xF700, 0x92); // port A input, port C output
        rt.components.port_out(0xF600, 0x47); // PSG read mode, matrix line 7
        rt.components.registers.pc.set(0x1234);
        let _ = rt.components.port_in(0xF400);
        assert_eq!(rt.components.ppi.keyboard_reads[7], 1);
        assert_eq!(
            rt.components.ppi.keyboard_read_pcs.get(&0x1234),
            Some(&1),
            "the matrix read is attributed to the executing PC"
        );
    }

    #[test]
    fn test_interrupt_diagnostics_counters() {
        let mut rt = runtime();
        // IM2; EI; JR -2 self-loop; the vector table at 0x40FF points to
        // the handler at 0x1234: INC A; RET.
        rt.components.mem.write(0x0000, 0xED);
        rt.components.mem.write(0x0001, 0x5E);
        rt.components.mem.write(0x0002, 0xFB);
        rt.components.mem.write(0x0003, 0x18);
        rt.components.mem.write(0x0004, 0xFE);
        rt.components.mem.write16(0x40FF, 0x1234);
        rt.components.mem.write(0x1234, 0x3C);
        rt.components.mem.write(0x1235, 0xC9);
        rt.components.registers.i.set(0x40);
        rt.components.registers.pc.set(0);
        rt.step(); // IM2
        rt.step(); // EI
        rt.step(); // JR

        rt.run_for_cycles(IRQ_PERIOD * 2);

        assert!(rt.components.interrupts_ack >= 1, "acknowledged interrupts must count");
        assert_eq!(rt.components.last_im2_target, 0x1234);
        assert_eq!(rt.components.registers.interrupt_mode, 2);
        // A reset clears the diagnostics with everything else.
        rt.reset();
        assert_eq!(rt.components.interrupts_ack, 0);
        assert_eq!(rt.components.last_im2_target, 0);
        assert_eq!(rt.components.frame_fly_fires, 0);
    }

    #[test]
    fn test_im2_vectors_through_i_register() {
        let mut rt = runtime();
        rt.components.registers.i.set(0x40);
        // IM2; EI; JR -2 self-loop
        rt.components.mem.write(0x0000, 0xED);
        rt.components.mem.write(0x0001, 0x5E);
        rt.components.mem.write(0x0002, 0xFB);
        rt.components.mem.write(0x0003, 0x18);
        rt.components.mem.write(0x0004, 0xFE); // JR -2 back to 0x0003
        // Vector table at 0x40FF points to handler at 0x1234: INC A; RET
        rt.components.mem.write16(0x40FF, 0x1234);
        rt.components.mem.write(0x1234, 0x3C);
        rt.components.mem.write(0x1235, 0xC9);
        rt.components.registers.pc.set(0);
        rt.step(); // IM2
        rt.step(); // EI
        rt.step(); // JR

        rt.run_for_cycles(IRQ_PERIOD * 2);
        assert!(rt.components.registers.a.get() >= 1, "IM2 should vector to the handler at 0x1234");
        assert_eq!(rt.components.registers.sp.get(), 0xFFFF);
    }

    #[test]
    fn test_gate_array_port_write_changes_mode() {
        let mut rt = runtime();
        // OUT (0x7Fxx) via BC: LD BC,0x7F00; LD A,0x8E (mode 2, ROMs off); OUT (C),A
        step_bytes(&mut rt, &[0x01, 0x00, 0x7F]);
        step_bytes(&mut rt, &[0x3E, 0x8E]);
        step_bytes(&mut rt, &[0xED, 0x79]);
        assert_eq!(rt.components.gate_array.mode, 2);
        assert!(!rt.components.mem.lower_rom_enabled);
        assert!(!rt.components.mem.upper_rom_enabled);
    }

    #[test]
    fn test_fdc_ports_leave_the_ppi_untouched() {
        let mut rt = runtime();
        // The PPI latches as the firmware leaves them after init: control
        // 0x92 (port A input, port C output), a keyboard line selected in
        // port C.
        rt.components.ppi.control = 0x92;
        rt.components.ppi.port_c = 0x44;
        rt.components.ppi.keyboard_line = 0x44;
        // The disc interface ports (0xFAxx/0xFBxx) must decode apart from
        // the PPI (0xF4xx-0xF7xx): motor, data-register and status accesses
        // during AMSDOS's init must not write the PPI or the PSG behind it.
        rt.components.port_out(0xFA7E, 0x01);
        rt.components.port_out(0xFB7F, 0xFF);
        rt.components.port_out(0xFB7F, 0x46);
        let _status = rt.components.port_in(0xFB7E);
        assert_eq!(rt.components.ppi.control, 0x92);
        assert_eq!(rt.components.ppi.port_c, 0x44);
        assert_eq!(rt.components.ppi.keyboard_line, 0x44);
        assert!(rt.components.fdc.motor, "the motor latch write must reach the FDC");
        // The real PPI range still works normally.
        rt.components.port_out(0xF610, 0x40);
        assert_eq!(rt.components.ppi.port_c, 0x40);
        assert_eq!(rt.components.ppi.keyboard_line, 0x40);
    }

    #[test]
    fn test_step_ddcb_srl_ix_d() {
        let mut rt = runtime();
        rt.components.registers.ixh.set(0x80);
        rt.components.registers.ixl.set(0x00);
        rt.components.mem.write(0x8001, 0x05);
        // DD CB 01 38 = SRL (IX+1)
        let cycles = step_bytes(&mut rt, &[0xDD, 0xCB, 0x01, 0x38]);
        assert_eq!(cycles, 23);
        assert_eq!(rt.components.mem.read(0x8001), 0x02);
        assert!(rt.components.registers.f.carry());
    }

    #[test]
    fn test_assembly_output() {
        let op = Op::LdR16N(crate::memory::R16::HL, 0x1234);
        assert_eq!(assembly(&op), "LD HL,1234");
    }

    #[test]
    fn test_audio_production_tracks_machine_cycles() {
        use crate::audio::audio_ring;
        use crate::devices::psg::{PSG_REG_SELECT, PSG_REG_WRITE};

        let mut rt = runtime();
        let (producer, consumer) = audio_ring();
        rt.audio = Some(producer);
        rt.components.psg.sample_rate = 44_100;
        // Program a tone through the register protocol: period 142 is
        // concert A (440Hz) on the 1MHz PSG.
        for (reg, value) in [(0u8, 142u8), (1u8, 0u8), (7u8, 0x3E), (8u8, 15)] {
            let psg = &mut rt.components.psg;
            psg.control = PSG_REG_SELECT;
            psg.write_data(reg);
            psg.control = PSG_REG_WRITE;
            psg.write_data(value);
        }
        // Audio is produced in lockstep with executed machine time: ten
        // frames of 80k T-cycles at 4MHz owe exactly 882 samples each at
        // 44.1kHz. The drift trim may adjust by one sample per ~5ms render
        // slice (≤40 slices here), so the flushed total lands in a small
        // band around the exact machine-time figure; what must hold is that
        // production tracks machine cycles, not host wall time (a wall-clock
        // scheme would produce ~nothing for ten instantly-executed frames).
        let mut total = 0usize;
        let mut peak = 0.0f32;
        let mut buf = [0f32; 4096];
        for _ in 0..10 {
            rt.run_for_cycles(80_000);
            loop {
                let got = consumer.pop(&mut buf);
                if got == 0 {
                    break;
                }
                total += got;
                for &value in &buf[..got] {
                    peak = peak.max(value.abs());
                }
            }
        }
        rt.flush_audio();
        loop {
            let got = consumer.pop(&mut buf);
            if got == 0 {
                break;
            }
            total += got;
            for &value in &buf[..got] {
                peak = peak.max(value.abs());
            }
        }
        assert!(
            (8_740..=8_900).contains(&total),
            "ten 80k-cycle frames must owe ~8820 samples at 44.1kHz, got {}",
            total
        );
        assert!(peak > 0.05, "a programmed tone must be audible, peak {}", peak);
    }

    #[test]
    fn test_add16_flags_preserved() {
        let mut rt = runtime();
        rt.components.registers.f.set(0x40); // Z set - must be preserved by ADD HL
        rt.components.registers.h.set(0x00);
        rt.components.registers.l.set(0xFF);
        rt.components.registers.b.set(0x00);
        rt.components.registers.c.set(0x01);
        step_bytes(&mut rt, &[0x09]); // ADD HL,BC
        assert_eq!(rt.components.registers.get16(crate::memory::R16::HL), 0x0100);
        assert!(rt.components.registers.f.zero()); // preserved
        assert!(!rt.components.registers.f.carry());
    }

    #[test]
    fn test_reset_restores_cpu_and_rom_paging() {
        let mut rt = runtime();
        rt.load_rom_from_bytes(&vec![0xC9; 0x4000]); // RET-filled OS ROM
        // Dirty everything the reset must restore: run far past the boot
        // state and page the OS ROM out through the gate array.
        rt.components.registers.pc.set(0x1234);
        rt.components.registers.halted = true;
        rt.components.registers.iff1 = true;
        rt.components.keyboard.press_text("a");
        rt.components.gate_array.lower_rom_enabled = false;
        rt.components.mem.lower_rom_enabled = false;
        assert_ne!(rt.components.mem.read(0x0000), 0xC9, "ROM must be paged out pre-reset");

        rt.reset();

        assert_eq!(rt.components.registers.pc.get(), 0x0000);
        assert!(!rt.components.registers.halted);
        assert!(!rt.components.registers.iff1);
        assert_eq!(rt.components.keyboard.row(8), 0xFF, "reset must release held keys");
        assert_eq!(rt.components.mem.read(0x0000), 0xC9, "reset must page the OS ROM back in");
        assert_eq!(rt.components.cycles_since_irq, 0);
        assert_eq!(rt.components.lines_since_irq, 0);
    }

    #[test]
    fn test_reset_keeps_rom_image_disc_and_sample_rate() {
        use crate::devices::fdc;
        let mut rt = runtime();
        rt.load_rom_from_bytes(&vec![0x00; 0x4000]);
        rt.insert_disk(Some(crate::dsk::Dsk::init_from_bytes(&fdc::synthetic_dsk()).unwrap()));
        rt.components.psg.sample_rate = 48_000;

        rt.reset();

        assert!(rt.components.fdc.disk.is_some(), "reset must not eject the disc");
        assert_eq!(rt.components.psg.sample_rate, 48_000);
        // The OS ROM image itself survives, and the reset paging state has
        // it paged back in (the state the boot firmware starts from).
        assert_eq!(rt.components.mem.read(0x0000), 0x00);
    }

    // ---- ED block-IO family (INI/IND/OUTI/OUTD + repeat forms) ----

    /// A key detail of this family: B *is* the port's high byte, so an IN
    /// with a large B reads a port like 0xF4xx. With the PPI/PSG latched to
    /// the keyboard row (the firmware's scan protocol), port 0xF4xx returns
    /// the matrix row — 0xFF with no keys pressed. C=0x7C keeps the k-quirk
    /// arithmetic easy to follow.
    fn psg_keyboard_port_setup(rt: &mut Runtime) {
        rt.components.port_out(0xF700, 0x80); // all ports output
        rt.components.port_out(0xF600, 0xC0); // PSG latch-address mode
        rt.components.port_out(0xF400, 14);   // select PSG register 14
        rt.components.port_out(0xF700, 0x92); // port A input, port C output
        rt.components.port_out(0xF600, 0x47); // PSG read mode, matrix line 7
    }

    #[test]
    fn test_ini_moves_the_port_byte_into_memory() {
        let mut rt = runtime();
        psg_keyboard_port_setup(&mut rt);
        rt.components.registers.set16(R16::BC, 0xF47C);
        rt.components.registers.set16(R16::HL, 0x8000);
        rt.components.mem.write(0x8000, 0x42);

        let cycles = step_bytes(&mut rt, &[0xED, 0xA2]);

        assert_eq!(cycles, 16);
        assert_eq!(rt.components.mem.read(0x8000), 0xFF, "the keyboard row's byte lands in memory");
        assert_eq!(rt.components.registers.get8(R8::B), 0xF3);
        assert_eq!(rt.components.registers.get16(R16::HL), 0x8001);
        let f = rt.components.registers.f.get();
        assert_eq!(f & FlagsRegister::ZERO, 0, "B is 0xF3, not zero");
        assert_eq!(f & FlagsRegister::SIGN, FlagsRegister::SIGN, "S from B = 0xF3");
        assert_eq!(f & FlagsRegister::HALF_CARRY, FlagsRegister::HALF_CARRY,
            "k = (C+1)+data = 0x7D + 0xFF = 0x17C overflows bit 8");
        assert_eq!(f & FlagsRegister::CARRY, FlagsRegister::CARRY, "H and C are set together");
        assert_eq!(f & FlagsRegister::ADD_SUBTRACT, FlagsRegister::ADD_SUBTRACT,
            "N copies the data's bit 7 (0xFF), like the real silicon");
        assert_eq!(f & FlagsRegister::PARITY_OVERFLOW, FlagsRegister::PARITY_OVERFLOW,
            "parity quirk: 0 ^ 1 ^ 1 ^ 1 = 1 for B=0xF3, C=0x7C, data=0xFF");
    }

    #[test]
    fn test_ind_decrements_hl_and_uses_c_minus_one_for_the_quirk() {
        let mut rt = runtime();
        psg_keyboard_port_setup(&mut rt);
        rt.components.registers.set16(R16::BC, 0xF47C);
        rt.components.registers.set16(R16::HL, 0x8000);
        rt.components.mem.write(0x8000, 0x42);

        let cycles = step_bytes(&mut rt, &[0xED, 0xAA]);

        assert_eq!(cycles, 16);
        assert_eq!(rt.components.mem.read(0x8000), 0xFF);
        assert_eq!(rt.components.registers.get8(R8::B), 0xF3);
        assert_eq!(rt.components.registers.get16(R16::HL), 0x7FFF, "IND walks HL backwards");
        let f = rt.components.registers.f.get();
        assert_eq!(f & FlagsRegister::HALF_CARRY, FlagsRegister::HALF_CARRY,
            "k = (C-1)+data = 0x7B + 0xFF = 0x17A overflows bit 8");
        assert_eq!(f & FlagsRegister::PARITY_OVERFLOW, FlagsRegister::PARITY_OVERFLOW,
            "decrement family's parity table folds to 1 here");
    }

    #[test]
    fn test_outi_writes_the_port_with_the_decremented_b_on_the_bus() {
        let mut rt = runtime();
        // B decrements BEFORE the write, so the bus address is 0xBC00 (the
        // CRTC register-select port), not 0xBD00.
        rt.components.registers.set16(R16::BC, 0xBD00);
        rt.components.registers.set16(R16::HL, 0x8000);
        rt.components.mem.write(0x8000, 0x31);

        let cycles = step_bytes(&mut rt, &[0xED, 0xA3]);

        assert_eq!(cycles, 16);
        assert_eq!(rt.components.crtc.reg_select, 0x31,
            "the memory byte reaches the CRTC with B already decremented");
        assert_eq!(rt.components.registers.get8(R8::B), 0xBC);
        assert_eq!(rt.components.registers.get16(R16::HL), 0x8001);
        let f = rt.components.registers.f.get();
        assert_eq!(f & FlagsRegister::SIGN, FlagsRegister::SIGN, "S from B = 0xBC");
        assert_eq!(f & FlagsRegister::FLAG_X1, FlagsRegister::FLAG_X1, "undocumented bit 5 from B");
        assert_eq!(f & FlagsRegister::FLAG_X2, FlagsRegister::FLAG_X2, "undocumented bit 3 from B");
        assert_eq!(f & FlagsRegister::ZERO, 0);
        assert_eq!(f & FlagsRegister::ADD_SUBTRACT, 0, "N copies the data's bit 7 (0x31 has none)");
        assert_eq!(f & FlagsRegister::HALF_CARRY, 0, "k = (C+1)+data = 0x01 + 0x31 = 0x32");
        assert_eq!(f & FlagsRegister::CARRY, 0, "no bit-8 overflow in k");
        assert_eq!(f & FlagsRegister::PARITY_OVERFLOW, 0, "parity quirk folds to 0 here");
    }

    #[test]
    fn test_outd_hits_the_gate_array_with_decremented_b() {
        let mut rt = runtime();
        // B decrements 0x80 -> 0x7F, so the bus port is 0x7F00 (gate array).
        // Value 0x94 selects the mode/ROM-control register with bit 2 set:
        // lower ROM paging disabled. The "before" state is preset on the
        // gate array itself (the CPU path keeps RAM so the instruction
        // bytes stay executable).
        rt.components.gate_array.lower_rom_enabled = true;
        rt.components.registers.set16(R16::BC, 0x8000);
        rt.components.registers.set16(R16::HL, 0x8000);
        rt.components.mem.write(0x8000, 0x94);

        let cycles = step_bytes(&mut rt, &[0xED, 0xAB]);

        assert_eq!(cycles, 16);
        assert!(!rt.components.gate_array.lower_rom_enabled, "the gate array saw the OUTD's byte");
        assert!(!rt.components.mem.lower_rom_enabled, "the runtime mirrors the gate array state");
        assert_eq!(rt.components.registers.get8(R8::B), 0x7F);
        assert_eq!(rt.components.registers.get16(R16::HL), 0x7FFF, "OUTD walks HL backwards");
        let f = rt.components.registers.f.get();
        assert_eq!(f & FlagsRegister::SIGN, 0, "S from B = 0x7F: clear");
        assert_eq!(f & FlagsRegister::HALF_CARRY, FlagsRegister::HALF_CARRY,
            "k = (C-1)+data = 0xFF + 0x94 = 0x193 overflows bit 8");
        assert_eq!(f & FlagsRegister::CARRY, FlagsRegister::CARRY);
        assert_eq!(f & FlagsRegister::ADD_SUBTRACT, FlagsRegister::ADD_SUBTRACT);
        assert_eq!(f & FlagsRegister::PARITY_OVERFLOW, FlagsRegister::PARITY_OVERFLOW,
            "parity quirk: 0 ^ 0 ^ 0 ^ 1 = 1");
    }

    #[test]
    fn test_otir_repeats_until_b_wraps_to_zero() {
        let mut rt = runtime();
        rt.components.registers.set16(R16::BC, 0x0300);
        rt.components.registers.set8(R8::B, 3);
        rt.components.registers.set16(R16::HL, 0x8000);
        rt.components.mem.write(0x8000, 0x31);
        rt.components.mem.write(0x8001, 0x32);
        rt.components.mem.write(0x8002, 0x33);

        let cycles = step_bytes(&mut rt, &[0xED, 0xB3]);

        // Three iterations: 16 + 21 + 21.
        assert_eq!(cycles, 58);
        // The bus ports per iteration are 0x0200 (noop), 0x0100 (CRTC data
        // write) and 0x0000 (CRTC register select) — the final register
        // select carries the last byte.
        assert_eq!(rt.components.crtc.reg_select, 0x33);
        assert_eq!(rt.components.registers.get8(R8::B), 0);
        assert_eq!(rt.components.registers.get16(R16::HL), 0x8003);
        let f = rt.components.registers.f.get();
        assert_eq!(f & FlagsRegister::ZERO, FlagsRegister::ZERO);
    }

    #[test]
    fn test_undocumented_ed70_ed71() {
        // ED 70 = IN F,(C): the port value drives the flags, A is untouched.
        let mut rt = runtime();
        rt.components.registers.set16(R16::BC, 0xE87C);
        rt.components.registers.a.set(0x42);
        rt.components.registers.f.set(FlagsRegister::CARRY);

        let cycles = step_bytes(&mut rt, &[0xED, 0x70]);

        assert_eq!(cycles, 12);
        assert_eq!(rt.components.registers.a.get(), 0x42, "A is untouched");
        let f = rt.components.registers.f.get();
        assert_eq!(f & FlagsRegister::CARRY, FlagsRegister::CARRY, "carry is preserved");
        assert_eq!(f & FlagsRegister::SIGN, FlagsRegister::SIGN, "S from the 0xFF port value");
        assert_eq!(f & FlagsRegister::ZERO, 0);
        assert_eq!(f & FlagsRegister::PARITY_OVERFLOW, FlagsRegister::PARITY_OVERFLOW,
            "0xFF has even parity");
        assert_eq!(f & FlagsRegister::HALF_CARRY, 0, "H clears, like IN r,(C)");
        assert_eq!(f & FlagsRegister::ADD_SUBTRACT, 0, "N clears, like IN r,(C)");

        // ED 71 = OUT (C),0: the port sees a zero byte, B is not touched.
        let mut rt = runtime();
        rt.components.crtc.reg_select = 0x77;
        rt.components.registers.set16(R16::BC, 0xBC42);

        let cycles = step_bytes(&mut rt, &[0xED, 0x71]);

        assert_eq!(cycles, 12);
        assert_eq!(rt.components.crtc.reg_select, 0, "OUT (C),0 sent the zero byte");
        assert_eq!(rt.components.registers.get8(R8::B), 0xBC, "B is not decremented");
    }
}
