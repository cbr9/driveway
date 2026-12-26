import SwiftUI

struct ActivityView: View {
    let store: AppStore

    var body: some View {
        if store.transfers.isEmpty {
            ContentUnavailableView(
                store.connected ? "All Caught Up" : "Disconnected",
                systemImage: store.connected ? "checkmark.circle" : "icloud.slash",
                description: Text(
                    store.connected
                        ? "No active uploads or downloads."
                        : "Reconnect to drivevfsd to monitor live transfers."
                )
            )
        } else {
            Form {
                Section("Summary") {
                    let done = store.transfers.reduce(UInt64(0)) { $0 + $1.bytesDone }
                    let total = store.transfers.reduce(UInt64(0)) { $0 + $1.bytesTotal }
                    LabeledContent("Active Transfers", value: "\(store.transfers.count)")
                    LabeledContent("Progress", value: "\(formatBytes(done)) of \(formatBytes(total))")
                }

                Section("Transfers") {
                    ForEach(store.transfers) { tr in
                        HStack(spacing: 12) {
                            Image(
                                systemName: tr.direction == .upload
                                    ? "arrow.up.circle.fill"
                                    : "arrow.down.circle.fill"
                            )
                            .foregroundStyle(tr.direction == .upload ? Color.accentColor : Color.green)

                            VStack(alignment: .leading, spacing: 3) {
                                Text(tr.path)
                                    .lineLimit(1)
                                HStack(spacing: 6) {
                                    Text(tr.state.label)
                                    Text("·")
                                    Text("\(formatBytes(tr.bytesDone)) / \(formatBytes(tr.bytesTotal))")
                                    if let err = tr.error {
                                        Text("· \(err)")
                                            .foregroundStyle(.red)
                                    }
                                }
                                .font(.caption)
                                .foregroundStyle(.secondary)
                            }

                            Spacer()

                            ProgressView(
                                value: tr.bytesTotal > 0
                                    ? min(1.0, Double(tr.bytesDone) / Double(tr.bytesTotal))
                                    : 0.0
                            )
                            .frame(width: 120)
                        }
                        .padding(.vertical, 2)
                    }
                }
            }
            .formStyle(.grouped)
        }
    }
}
