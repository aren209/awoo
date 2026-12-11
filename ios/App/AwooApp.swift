import SwiftUI

@main
struct AwooApp: App {
    @StateObject private var coordinator = DictationCoordinator.shared
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            ContentView()
                .environmentObject(coordinator)
                .environmentObject(coordinator.settings)
                .environmentObject(coordinator.downloader)
                .onChange(of: scenePhase) { _, newPhase in
                    if newPhase == .active {
                        coordinator.refreshPermissionsAndModels()
                    }
                }
        }
    }
}
