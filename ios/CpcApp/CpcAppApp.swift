import SwiftUI

@main
struct CpcAppApp: App {
    @Environment(\.scenePhase) private var scenePhase
    @StateObject private var store = EmulatorStore()

    var body: some Scene {
        WindowGroup {
            ContentView()
                .environmentObject(store)
                .task { store.restoreLastBoot() }
        }
        .onChange(of: scenePhase) { phase in
            switch phase {
            case .background:
                store.suspendForBackground()
            case .active:
                store.resumeFromBackground()
            default:
                break
            }
        }
    }
}
