import SwiftUI

@main
struct UulanApp: App {
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @StateObject private var appState = AppState()

    var body: some Scene {
        WindowGroup {
            MainView(appState: appState)
                .preferredColorScheme(appState.appearance.colorScheme)
                .fullScreenCover(item: Binding(
                    get: { appState.activeSession.map { ActiveSessionBox(model: $0) } },
                    set: { box in
                        if box == nil {
                            appState.activeSession?.disconnect()
                        }
                    }
                )) { box in
                    SessionView(viewModel: box.model)
                }
        }
    }
}

private struct ActiveSessionBox: Identifiable {
    let model: SessionViewModel
    var id: UInt64 { model.viewerId }
}
