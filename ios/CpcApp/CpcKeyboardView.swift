import SwiftUI

/// The guest CPC keyboard as touch controls. Keys are momentary (down on
/// touch-down, up on touch-up), Shift is a host-side latch that switches
/// each cap to its shifted character — the emulator's `press_text`
/// synthesizes the guest Shift bit and the matrix entry for shifted
/// characters, following the real CPC layout (Shift+1 is `_`, Shift+2 is
/// `!`, and so on).
struct CpcKeyboardView: View {
    let send: (String, Bool) -> Void

    @State private var shift = false

    private struct Cap {
        let label: String
        let normal: String
        let shifted: String?

        init(_ label: String, _ normal: String? = nil, _ shifted: String? = nil) {
            self.label = label
            self.normal = normal ?? label.lowercased()
            let autoShift: String? =
                label.count == 1 && label.first?.isLetter == true ? label.uppercased() : nil
            self.shifted = shifted ?? autoShift
        }
    }

    private var effectiveText: (Cap) -> String {
        { shift ? ($0.shifted ?? $0.normal) : $0.normal }
    }

    var body: some View {
        let text = effectiveText
        VStack(spacing: 5) {
            keyRow([
                Cap("1", "1", "_"), Cap("2", "2", "!"), Cap("3", "3", "\""),
                Cap("4", "4", "#"), Cap("5", "5", "$"), Cap("6", "6", "%"),
                Cap("7", "7", "&"), Cap("8", "8", "'"), Cap("9", "9", "("),
                Cap("0", "0", ")"),
            ], text: text)
            keyRow([
                Cap("Q"), Cap("W"), Cap("E"), Cap("R"), Cap("T"),
                Cap("Y"), Cap("U"), Cap("I"), Cap("O"), Cap("P"),
            ], text: text)
            keyRow([
                Cap("A"), Cap("S"), Cap("D"), Cap("F"), Cap("G"),
                Cap("H"), Cap("J"), Cap("K"), Cap("L"), Cap(";", ";", "+"),
            ], text: text)
            keyRow([
                Cap("Z"), Cap("X"), Cap("C"), Cap("V"), Cap("B"),
                Cap("N"), Cap("M"), Cap(",", ",", "<"),
                Cap(".", ".", ">"), Cap("/", "/", "?"),
            ], text: text)
            specialRow
            joystickRow
        }
        .padding(.horizontal, 8)
        .padding(.bottom, 4)
    }

    // MARK: rows

    private func keyRow(_ caps: [Cap], text: @escaping (Cap) -> String) -> some View {
        HStack(spacing: 5) {
            ForEach(Array(caps.enumerated()), id: \.offset) { _, cap in
                KeyCap(label: cap.label, text: text(cap), send: send)
            }
        }
    }

    private var specialRow: some View {
        HStack(spacing: 5) {
            KeyCap(label: "Esc", text: "Escape", send: send)
            KeyCap(label: "Tab", text: "Tab", send: send)
            KeyCap(label: "Caps", text: "CapsLock", send: send)
            KeyCap(label: "Del", text: "Backspace", send: send)
            KeyCap(label: "Clr", text: "Delete", send: send)
            KeyCap(label: "Enter", text: "Enter", send: send)
        }
    }

    /// One compact strip: the player's joystick directions, the Shift
    /// latch and fire. Keeping this horizontal (instead of a stacked
    /// D-pad) leaves the machine's display the height it needs.
    private var joystickRow: some View {
        HStack(spacing: 5) {
            KeyCap(label: "↑", text: "Up", send: send)
                .frame(width: 46)
            KeyCap(label: "←", text: "Left", send: send)
                .frame(width: 46)
            KeyCap(label: "↓", text: "Down", send: send)
                .frame(width: 46)
            KeyCap(label: "→", text: "Right", send: send)
                .frame(width: 46)
            shiftCap
            KeyCap(label: "FIRE", text: "Space", send: send)
        }
    }

    // MARK: shift latch

    private var shiftCap: some View {
        Text("Shift")
            .font(.system(size: 13, weight: .semibold, design: .monospaced))
            .foregroundColor(shift ? .black : .primary)
            .frame(maxWidth: .infinity, minHeight: 28)
            .background(
                RoundedRectangle(cornerRadius: 6)
                    .fill(shift ? Color.orange : Color.primary.opacity(0.08))
            )
            .overlay(RoundedRectangle(cornerRadius: 6).stroke(Color.primary.opacity(0.2)))
            .contentShape(RoundedRectangle(cornerRadius: 6))
            .onTapGesture { shift.toggle() }
    }
}

/// One momentary key: touch-down presses it into the guest keyboard
/// matrix, touch-up releases. The press is sent once per touch (the
/// drag gesture re-fires onChanged continuously).
private struct KeyCap: View {
    let label: String
    let text: String
    let send: (String, Bool) -> Void

    @State private var pressed = false

    var body: some View {
        Text(label)
            .font(.system(size: 13, weight: .semibold, design: .monospaced))
            .foregroundColor(pressed ? .black : .primary)
            .frame(maxWidth: .infinity, minHeight: 28)
            .background(
                RoundedRectangle(cornerRadius: 6)
                    .fill(pressed ? Color.white : Color.primary.opacity(0.08))
            )
            .overlay(RoundedRectangle(cornerRadius: 6).stroke(Color.primary.opacity(0.2)))
            .contentShape(RoundedRectangle(cornerRadius: 6))
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { _ in
                        guard !pressed else { return }
                        pressed = true
                        send(text, true)
                    }
                    .onEnded { _ in
                        guard pressed else { return }
                        pressed = false
                        send(text, false)
                    }
            )
    }
}
