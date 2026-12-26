import AppKit
import SwiftUI

@main
struct DriveVFSApp: App {
    @State private var store = AppStore()
    @Environment(\.openWindow) private var openWindow

    var body: some Scene {
        Window("drivevfs", id: "main") {
            ContentView(store: store)
                .task {
                    store.startPolling()
                }
        }
        .defaultSize(width: 1020, height: 660)
        .commands {
            CommandGroup(after: .newItem) {
                Button("Sync Now") {
                    store.syncNow()
                }
                .keyboardShortcut("r", modifiers: .command)

                Button("Open Drive Folder") {
                    store.openMountFolder()
                }
                .keyboardShortcut("o", modifiers: [.command, .shift])
            }
        }

        MenuBarExtra("drivevfs", systemImage: store.menuBarSymbolName) {
            Text("drivevfs: \(store.statusSummary)")
            if !store.transfers.isEmpty {
                Text("\(store.transfers.count) active transfer(s)")
            }
            Divider()

            Button("Open Drive Folder") {
                store.openMountFolder()
            }
            .disabled(store.activeAccount == nil)

            Button("Sync Now") {
                store.syncNow()
            }

            Button(store.activeAccount?.paused == true ? "Resume Sync" : "Pause Sync") {
                store.togglePause()
            }

            Divider()

            Button("Open drivevfs…") {
                openWindow(id: "main")
                NSApp.activate(ignoringOtherApps: true)
            }

            Button("Quit") {
                NSApp.terminate(nil)
            }
            .keyboardShortcut("q", modifiers: .command)
        }
    }
}
