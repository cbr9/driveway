import SwiftUI

struct ContentView: View {
    @Bindable var store: AppStore

    var body: some View {
        NavigationSplitView {
            sidebar
                .navigationSplitViewColumnWidth(min: 220, ideal: 245, max: 300)
        } detail: {
            detailView
                .toolbar {
                    ToolbarItemGroup(placement: .primaryAction) {
                        Button {
                            store.openMountFolder()
                        } label: {
                            Label("Open Folder", systemImage: "folder")
                        }
                        .disabled(store.activeAccount == nil)
                        .help("Open Drive Folder")

                        Button {
                            store.togglePause()
                        } label: {
                            let paused = store.activeAccount?.paused == true
                            Label(
                                paused ? "Resume Sync" : "Pause Sync",
                                systemImage: paused ? "play.fill" : "pause.fill"
                            )
                        }
                        .help(store.activeAccount?.paused == true ? "Resume Sync" : "Pause Sync")

                        Button {
                            store.syncNow()
                        } label: {
                            Label("Sync Now", systemImage: "arrow.clockwise")
                        }
                        .help("Sync Now")
                    }
                }
                .safeAreaInset(edge: .bottom) {
                    statusFooter
                }
        }
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 0) {
            if !store.accounts.isEmpty {
                Picker("Account", selection: Binding(
                    get: { store.selectedAccountId ?? store.accounts.first?.accountId ?? "" },
                    set: { store.selectAccount($0) }
                )) {
                    ForEach(store.accounts) { account in
                        Text(account.email.isEmpty ? account.accountId : account.email)
                            .tag(account.accountId)
                    }
                }
                .labelsHidden()
                .padding(.horizontal, 12)
                .padding(.top, 10)
            }

            HStack(spacing: 6) {
                Circle()
                    .fill(statusColor)
                    .frame(width: 8, height: 8)
                Text(store.statusSummary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 8)

            List(NavTab.allCases, selection: $store.selectedTab) { tab in
                Label(tab.title, systemImage: tab.symbolName)
                    .tag(tab)
                    .badge(badgeCount(for: tab))
            }
            .listStyle(.sidebar)

            Divider()

            quotaFooter
                .padding(12)
        }
    }

    private var quotaFooter: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let acc = store.activeAccount {
                if let limit = acc.quotaLimit, limit > 0 {
                    let fraction = min(1.0, Double(acc.quotaUsage) / Double(limit))
                    ProgressView(value: fraction)
                    Text("\(formatBytes(acc.quotaUsage)) of \(formatBytes(limit)) used")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                } else {
                    Text("\(formatBytes(acc.quotaUsage)) used")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            } else {
                Text("Storage unavailable")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder
    private var detailView: some View {
        switch store.selectedTab {
        case .files:
            FilesView(store: store)
                .navigationTitle("Files")
                .navigationSubtitle(store.currentPath)
                .searchable(text: $store.searchQuery, prompt: "Filter files in current folder")
        case .activity:
            ActivityView(store: store)
                .navigationTitle("Activity")
                .navigationSubtitle("Active uploads & downloads")
        case .conflicts:
            ConflictsView(store: store)
                .navigationTitle("Conflicts")
                .navigationSubtitle("Resolve divergent edits")
        case .settings:
            SettingsView(store: store)
                .navigationTitle("Settings")
                .navigationSubtitle("Account & local cache")
        }
    }

    private var statusFooter: some View {
        HStack(spacing: 8) {
            Circle()
                .fill(store.bannerIsError ? Color.red : (store.connected ? Color.green : Color.secondary))
                .frame(width: 7, height: 7)
            Text(store.statusBanner)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
            Spacer()
            Text(store.connected ? "drivevfsd connected" : "offline")
                .font(.caption2)
                .foregroundStyle(.tertiary)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 6)
        .background(.bar)
    }

    private var statusColor: Color {
        if !store.connected { return .secondary }
        if !store.conflicts.isEmpty { return .red }
        if let acc = store.activeAccount {
            if acc.paused { return .orange }
            if !acc.online { return .secondary }
            if acc.syncing { return .accentColor }
        }
        return .green
    }

    private func badgeCount(for tab: NavTab) -> Int {
        switch tab {
        case .activity: return store.transfers.count
        case .conflicts: return store.conflicts.count
        default: return 0
        }
    }
}
