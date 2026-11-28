import SwiftUI
import UniformTypeIdentifiers
import CpcEmu

struct ContentView: View {
    @EnvironmentObject private var store: EmulatorStore

    @State private var keyboardVisible = true
    @State private var picking: Pick?

    private enum Pick: String, Identifiable {
        case rom, amsdos, disk
        var id: String { rawValue }
    }

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            switch store.phase {
            case .needsRom:
                bootPanel
            case .running:
                runningLayout
            }
        }
        .preferredColorScheme(.dark)
        .alert(
            "Emulator error",
            isPresented: Binding(
                get: { store.errorMessage != nil },
                set: { if !$0 { store.errorMessage = nil } }
            )
        ) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(store.errorMessage ?? "")
        }
        .fileImporter(
            isPresented: Binding(get: { picking == .rom }, set: { if !$0 { picking = nil } }),
            allowedContentTypes: [.data],
            allowsMultipleSelection: false
        ) { result in
            if case .success(let urls) = result, let url = urls.first {
                store.adoptRom(url)
            }
        }
        .fileImporter(
            isPresented: Binding(get: { picking == .amsdos }, set: { if !$0 { picking = nil } }),
            allowedContentTypes: [.data],
            allowsMultipleSelection: false
        ) { result in
            if case .success(let urls) = result, let url = urls.first {
                store.adoptAmsdos(url)
            }
        }
        .fileImporter(
            isPresented: Binding(get: { picking == .disk }, set: { if !$0 { picking = nil } }),
            allowedContentTypes: [.data],
            allowsMultipleSelection: false
        ) { result in
            if case .success(let urls) = result, let url = urls.first {
                store.adoptDisk(url)
            }
        }
    }

    // MARK: boot panel

    private var bootPanel: some View {
        VStack(spacing: 18) {
            Text("CPC")
                .font(.system(size: 44, weight: .bold, design: .monospaced))
                .foregroundColor(.green)
            Button {
                picking = .rom
            } label: {
                Label("Choose OS ROM", systemImage: "memorychip")
                    .frame(maxWidth: 280, minHeight: 44)
            }
            .buttonStyle(.borderedProminent)

            Button {
                picking = .amsdos
            } label: {
                Label("Choose AMSDOS ROM (optional)", systemImage: "opticaldiscdrive")
                    .frame(maxWidth: 280, minHeight: 40)
            }
            .buttonStyle(.bordered)

            if let amsdos = store.amsdosStatus {
                Text("AMSDOS: \(amsdos)")
                    .font(.caption.monospaced())
                    .foregroundColor(.secondary)
                    .multilineTextAlignment(.center)
            }
        }
    }

    // MARK: running layout

    private var runningLayout: some View {
        VStack(spacing: 0) {
            controlBar
            ScreenView(store: store)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            if keyboardVisible {
                CpcKeyboardView { text, pressed in
                    store.emulator?.key(text: text, pressed: pressed)
                }
            }
        }
    }

    private var controlBar: some View {
        HStack(spacing: 14) {
            Button {
                picking = .disk
            } label: {
                Image(systemName: "opticaldisc")
            }
            if store.diskName != nil {
                Button {
                    store.ejectDisk()
                } label: {
                    Image(systemName: "eject")
                }
            }
            Button {
                store.reset()
            } label: {
                Image(systemName: "arrow.counterclockwise")
            }
            Button {
                store.togglePause()
            } label: {
                Image(systemName: store.userPaused ? "play.fill" : "pause.fill")
            }
            Spacer()
            Text(statusText)
                .font(.caption2.monospaced())
                .foregroundColor(.secondary)
                .lineLimit(1)
            Spacer()
            Button {
                keyboardVisible.toggle()
            } label: {
                Image(systemName: keyboardVisible ? "keyboard.chevron.compact.down" : "keyboard")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
    }

    private var statusText: String {
        [store.romName, store.diskName].compactMap { $0 }.joined(separator: " · ")
    }
}
