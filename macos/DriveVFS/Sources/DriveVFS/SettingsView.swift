import SwiftUI

struct SettingsView: View {
    @Bindable var store: AppStore

    private let presets: [(label: String, highMiB: UInt64, lowMiB: UInt64)] = [
        ("2 / 1 GiB", 2048, 1024),
        ("5 / 4 GiB", 5120, 4096),
        ("10 / 8 GiB", 10240, 8192),
        ("25 / 20 GiB", 25600, 20480),
    ]

    var body: some View {
        Form {
            Section("Account & Mount") {
                if let acc = store.activeAccount {
                    LabeledContent("Email", value: acc.email.isEmpty ? acc.accountId : acc.email)
                    LabeledContent("Mount Point") {
                        HStack(spacing: 8) {
                            Text(acc.mountPoint)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                            Button("Open") {
                                store.openMountFolder()
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        }
                    }
                    LabeledContent("Sync Status", value: store.statusSummary)
                    if let limit = acc.quotaLimit {
                        LabeledContent(
                            "Cloud Storage",
                            value: "\(formatBytes(acc.quotaUsage)) / \(formatBytes(limit))"
                        )
                    } else {
                        LabeledContent("Cloud Storage", value: "\(formatBytes(acc.quotaUsage)) used")
                    }
                } else {
                    Text("Not connected to drivevfsd.")
                        .foregroundStyle(.secondary)
                }
            }

            Section {
                if let cs = store.activeCacheStats {
                    LabeledContent(
                        "Total Cached",
                        value: "\(formatBytes(cs.totalBytes)) (\(cs.chunkCount) chunk(s))"
                    )
                    LabeledContent("Pinned Offline", value: formatBytes(cs.pinnedBytes))
                    LabeledContent("Dirty (Pending Upload)", value: formatBytes(cs.dirtyBytes))
                    LabeledContent("Evictable", value: formatBytes(cs.evictableBytes))
                } else {
                    Text("Cache statistics unavailable.")
                        .foregroundStyle(.secondary)
                }
            } header: {
                Text("Local Cache")
            } footer: {
                Text("Sparse 512 KiB HTTP Range blocks protected while pinned, dirty, or open.")
            }

            Section("Cache Limits") {
                LabeledContent("Quick Presets") {
                    HStack(spacing: 6) {
                        ForEach(presets, id: \.label) { preset in
                            Button(preset.label) {
                                store.applyPreset(highMiB: preset.highMiB, lowMiB: preset.lowMiB)
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        }
                    }
                }

                TextField("High Watermark (MiB)", text: $store.highMiBInput)
                TextField("Low Watermark (MiB)", text: $store.lowMiBInput)

                HStack {
                    Button("Prune Evictable Cache", role: .destructive) {
                        store.pruneCache()
                    }
                    .buttonStyle(.bordered)

                    Spacer()

                    Button("Apply Limits") {
                        store.applyCacheLimits()
                    }
                    .buttonStyle(.borderedProminent)
                }
            }
        }
        .formStyle(.grouped)
    }
}
