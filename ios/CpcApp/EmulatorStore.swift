import Foundation
import SwiftUI
import CpcEmu

/// Owns the emulator and its audio output, plus the picked images
/// (persisted as security-scoped bookmarks so a relaunch boots the same
/// setup without re-picking).
@MainActor
final class EmulatorStore: ObservableObject {
    enum Phase: Equatable {
        case needsRom
        case running
    }

    @Published private(set) var phase: Phase = .needsRom
    @Published private(set) var userPaused = false
    @Published private(set) var romName: String?
    @Published private(set) var diskName: String?
    @Published var errorMessage: String?

    private(set) var emulator: CpcEmulator?
    private var audio = AudioOut()
    private var suspendedBySystem = false
    private var pendingAmsdos: (data: Data, name: String)?

    // MARK: bundled firmware

    /// AMSDOS carried in the app bundle: auto-fitted into upper ROM slot 7
    /// for disc-machine ROMs, like the desktop CLI reads it from beside the
    /// ROM file.
    private static let bundledAmsdos: Data? = {
        guard let url = Bundle.main.url(forResource: "amsdos", withExtension: "rom") else {
            return nil
        }
        return try? Data(contentsOf: url)
    }()

    private static let bundledOsRom: (data: Data, name: String)? = {
        guard let url = Bundle.main.url(forResource: "cpc6128", withExtension: "rom"),
              let data = try? Data(contentsOf: url) else { return nil }
        return (data, url.lastPathComponent)
    }()

    /// Which AMSDOS image the next boot will fit, for the boot panel.
    var amsdosStatus: String? {
        if let name = pendingAmsdos?.name {
            return "\(name) (picked)"
        }
        if Self.bundledAmsdos != nil {
            return "bundled amsdos.rom · auto-fits 6128-class ROMs"
        }
        return nil
    }

    // MARK: boot

    /// Boots with the given OS ROM (16K or 32K OS+BASIC). The expansion ROM
    /// for upper slot 7 follows the desktop CLI's two paths: a ROM the user
    /// picked explicitly is always fitted, while the bundled AMSDOS is
    /// auto-fitted only for 664/6128-class images (the (c) 1985 OS half).
    func boot(rom: Data, romName: String) {
        do {
            if let old = emulator {
                old.stop()
                audio.stop()
                emulator = nil
            }
            let rate = try audio.prepare()
            let expansion = pendingAmsdos?.data
                ?? (isDiscMachineOsRom(rom: rom) ? Self.bundledAmsdos : nil)
            let emu = try CpcEmulator(
                rom: rom,
                expansionRom: expansion,
                disk: nil
            )
            emu.start(sampleRate: rate)
            try audio.start(emu: emu)
            emulator = emu
            self.romName = romName
            userPaused = false
            phase = .running
        } catch {
            errorMessage = "Boot failed: \(error)"
        }
    }

    // MARK: picked images

    func adoptRom(_ url: URL) {
        guard let data = readSecured(url) else {
            errorMessage = "Could not read \(url.lastPathComponent)"
            return
        }
        EmulatorStore.persist(url, key: Self.romBookmarkKey)
        boot(rom: data, romName: url.lastPathComponent)
    }

    func adoptAmsdos(_ url: URL) {
        guard let data = readSecured(url) else {
            errorMessage = "Could not read \(url.lastPathComponent)"
            return
        }
        EmulatorStore.persist(url, key: Self.amsdosBookmarkKey)
        pendingAmsdos = (data, url.lastPathComponent)
        if emulator == nil, let rom = restoredRom() {
            boot(rom: rom.data, romName: rom.name)
        }
    }

    func adoptDisk(_ url: URL) {
        guard let data = readSecured(url) else {
            errorMessage = "Could not read \(url.lastPathComponent)"
            return
        }
        do {
            if let emu = emulator {
                try emu.insertDisk(disk: data)
            }
            EmulatorStore.persist(url, key: Self.diskBookmarkKey)
            diskName = url.lastPathComponent
        } catch {
            errorMessage = "Bad disc image: \(error)"
        }
    }

    func ejectDisk() {
        emulator?.ejectDisk()
        UserDefaults.standard.removeObject(forKey: Self.diskBookmarkKey)
        diskName = nil
    }

    /// Restores the last boot from persisted bookmarks; with nothing valid
    /// saved, auto-boots the bundled machine when the app carries one.
    func restoreLastBoot() {
        guard emulator == nil else { return }
        if let rom = restoredRom() {
            if pendingAmsdos == nil {
                pendingAmsdos = restoredImage(Self.amsdosBookmarkKey)
            }
            boot(rom: rom.data, romName: rom.name)
            if let disk = restoredImage(Self.diskBookmarkKey) {
                adoptDiskForRestoredBoot(disk)
            }
            return
        }
        if let bundled = Self.bundledOsRom {
            boot(rom: bundled.data, romName: "\(bundled.name) (bundled)")
        }
    }

    private func adoptDiskForRestoredBoot(_ image: (data: Data, name: String)) {
        do {
            try emulator?.insertDisk(disk: image.data)
            diskName = image.name
        } catch {
            errorMessage = "Bad disc image: \(error)"
        }
    }

    // MARK: transport

    func reset() {
        emulator?.reset()
    }

    func togglePause() {
        userPaused.toggle()
        applyPauseState()
    }

    private func applyPauseState() {
        let paused = userPaused || suspendedBySystem
        emulator?.setPaused(paused: paused)
        if paused { audio.pause() } else { audio.resume() }
    }

    // MARK: scene lifecycle

    func suspendForBackground() {
        suspendedBySystem = true
        applyPauseState()
    }

    func resumeFromBackground() {
        suspendedBySystem = false
        applyPauseState()
    }

    func shutdown() {
        emulator?.stop()
        audio.stop()
        emulator = nil
        phase = .needsRom
    }

    // MARK: bookmarks

    private static let romBookmarkKey = "cpc.rom.bookmark"
    private static let amsdosBookmarkKey = "cpc.amsdos.bookmark"
    private static let diskBookmarkKey = "cpc.disk.bookmark"

    private static func persist(_ url: URL, key: String) {
        if let data = try? url.bookmarkData() {
            UserDefaults.standard.set(data, forKey: key)
        }
    }

    private func readSecured(_ url: URL) -> Data? {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        return try? Data(contentsOf: url)
    }

    private func restoredImage(_ key: String) -> (data: Data, name: String)? {
        guard let saved = UserDefaults.standard.data(forKey: key) else { return nil }
        var stale = false
        guard let url = try? URL(
            resolvingBookmarkData: saved,
            options: [],
            relativeTo: nil,
            bookmarkDataIsStale: &stale
        ) else { return nil }
        guard let data = readSecured(url) else { return nil }
        return (data, url.lastPathComponent)
    }

    private func restoredRom() -> (data: Data, name: String)? {
        restoredImage(Self.romBookmarkKey)
    }
}
