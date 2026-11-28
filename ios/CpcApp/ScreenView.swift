import SwiftUI
import UIKit
import CpcEmu

/// Presents the emulator's display frames: a CADisplayLink paced near the
/// machine's 50Hz drains the latest frame from the mailbox and publishes it
/// as a CGImage on the layer. CoreAnimation scales it to the view with
/// nearest-neighbour filtering — the crisp-pixel look of a real CPC on a
/// big display. The 640×400 blit per tick is the entire cost; no GPU code.
final class ScreenPresenter: UIView {
    private(set) weak var emu: CpcEmulator?
    private var displayLink: CADisplayLink?

    func attach(_ emulator: CpcEmulator) {
        if emu !== emulator {
            emu = emulator
            startLink()
        }
    }

    func detach() {
        emu = nil
        displayLink?.invalidate()
        displayLink = nil
        layer.contents = nil
    }

    deinit {
        displayLink?.invalidate()
    }

    private func startLink() {
        guard displayLink == nil else { return }
        let link = CADisplayLink(target: self, selector: #selector(tick))
        // The machine is 50Hz; on a 60Hz panel every sixth tick redraws the
        // same frame, on a 120Hz iPad every other one. Cheap either way.
        link.preferredFrameRateRange = CAFrameRateRange(minimum: 50, maximum: 60, preferred: 50)
        link.add(to: .main, forMode: .common)
        displayLink = link
    }

    @objc private func tick() {
        guard let emu, let frame = emu.readFrame() else { return }
        layer.contents = image(from: frame)
    }

    private func image(from frame: FfiFrame) -> CGImage? {
        // frame.rgba is RGBA, one byte per channel, alpha ignored.
        guard
            let provider = CGDataProvider(data: frame.rgba as CFData),
            let space = CGColorSpace(name: CGColorSpace.sRGB)
        else { return nil }
        return CGImage(
            width: Int(frame.width),
            height: Int(frame.height),
            bitsPerComponent: 8,
            bitsPerPixel: 32,
            bytesPerRow: Int(frame.width) * 4,
            space: space,
            bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue),
            provider: provider,
            decode: nil,
            shouldInterpolate: false,
            intent: .defaultIntent
        )
    }
}

struct ScreenView: UIViewRepresentable {
    @ObservedObject var store: EmulatorStore

    func makeUIView(context: Context) -> ScreenPresenter {
        let view = ScreenPresenter()
        view.backgroundColor = .black
        // Letterbox the 640×400 frame inside whatever space the layout
        // gives the view; never stretch it.
        view.layer.contentsGravity = .resizeAspect
        view.layer.magnificationFilter = .nearest
        view.layer.minificationFilter = .nearest
        if let emu = store.emulator {
            view.attach(emu)
        }
        return view
    }

    func updateUIView(_ view: ScreenPresenter, context: Context) {
        switch (view.emu, store.emulator) {
        case (nil, .some(let emu)):
            view.attach(emu)
        case (.some(let current), .some(let emu)):
            if current !== emu {
                view.attach(emu)
            }
        case (.some, nil):
            view.detach()
        default:
            break
        }
    }
}
