import AVFoundation
import CpcEmu

/// Live audio output for the emulator: an AVAudioSourceNode whose render
/// callback drains the emulator's sample ring. The machine renders at the
/// hardware output rate (passed to `CpcEmulator.start(sampleRate:)`), so
/// the only work here is the mono→N-channel fan-out and the underrun hold.
final class AudioOut {
    private let engine = AVAudioEngine()
    private var source: AVAudioSourceNode?

    /// The last sample produced, held over ring underruns so a pause or a
    /// scheduling hiccup never clicks. Only ever touched from the render
    /// callback (serial by construction), hence @unchecked Sendable.
    private final class Hold: @unchecked Sendable {
        var value: Float = 0
    }

    /// Activates the audio session and reports the hardware output rate
    /// the emulator must be started with. Call before `CpcEmulator.start`.
    func prepare() throws -> UInt32 {
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.playback, mode: .default)
        try session.setActive(true)
        var rate = engine.outputNode.inputFormat(forBus: 0).sampleRate
        if rate == 0 { rate = 44100 }
        return UInt32(rate)
    }

    /// Attaches the drain node and starts the engine.
    func start(emu: CpcEmulator) throws {
        guard source == nil else { return }
        let format = engine.outputNode.inputFormat(forBus: 0)
        let hold = Hold()
        // New-SDK render block: (isSilence, timestamp, frameCount, outputData).
        let node = AVAudioSourceNode(format: format) { [weak emu] _, _, frames, bufferList in
            guard let emu else { return noErr }
            // One small array allocation per render cycle; the emulator's
            // ring is the real-time-safe side of the handoff.
            let samples = emu.readAudio(maxSamples: UInt32(frames))
            for buffer in UnsafeMutableAudioBufferListPointer(bufferList) {
                let channels = Int(buffer.mNumberChannels)
                let out = buffer.mData!.assumingMemoryBound(to: Float.self)
                for frame in 0..<Int(frames) {
                    let value = frame < samples.count ? samples[frame] : hold.value
                    hold.value = value
                    for channel in 0..<channels {
                        out[frame * channels + channel] = value
                    }
                }
            }
            return noErr
        }
        engine.attach(node)
        engine.connect(node, to: engine.mainMixerNode, format: format)
        try engine.start()
        source = node
    }

    func pause() {
        if source != nil { engine.pause() }
    }

    func resume() {
        if source != nil, !engine.isRunning {
            try? engine.start()
        }
    }

    func stop() {
        if let source {
            engine.disconnectNodeOutput(source)
            engine.detach(source)
        }
        source = nil
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }
}
