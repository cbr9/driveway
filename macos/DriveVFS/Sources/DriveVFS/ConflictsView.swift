import SwiftUI

struct ConflictsView: View {
    let store: AppStore

    var body: some View {
        if store.conflicts.isEmpty {
            ContentUnavailableView(
                "No Conflicts",
                systemImage: "checkmark.circle",
                description: Text("Local and remote files are in sync.")
            )
        } else {
            Form {
                ForEach(store.conflicts) { conflict in
                    Section {
                        LabeledContent("Local Version") {
                            Text(
                                "Rev: \(conflict.baseRevisionId ?? "none") · MD5: \(conflict.localMd5 ?? "none")"
                            )
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                        }

                        LabeledContent("Remote Version") {
                            Text(
                                "Rev: \(conflict.remoteRevisionId ?? "none") · MD5: \(conflict.remoteMd5 ?? "none")"
                            )
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                        }

                        HStack {
                            Spacer()
                            Button("Keep Local") {
                                store.resolveConflict(conflict, resolution: .keepLocal)
                            }
                            .buttonStyle(.borderedProminent)

                            Button("Keep Remote", role: .destructive) {
                                store.resolveConflict(conflict, resolution: .keepRemote)
                            }
                            .buttonStyle(.bordered)

                            Button("Keep Both") {
                                store.resolveConflict(conflict, resolution: .keepBoth)
                            }
                            .buttonStyle(.bordered)
                        }
                    } header: {
                        Text(conflict.localPath)
                    } footer: {
                        Text("Detected \(formatRelativeTime(conflict.detectedAt))")
                    }
                }
            }
            .formStyle(.grouped)
        }
    }
}
