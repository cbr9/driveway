import AppKit
import Foundation
import Observation

public enum NavTab: String, CaseIterable, Identifiable, Hashable {
    case files
    case activity
    case conflicts
    case settings

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .files: return "Files"
        case .activity: return "Activity"
        case .conflicts: return "Conflicts"
        case .settings: return "Settings"
        }
    }

    public var symbolName: String {
        switch self {
        case .files: return "folder"
        case .activity: return "arrow.up.arrow.down"
        case .conflicts: return "exclamationmark.triangle"
        case .settings: return "gearshape"
        }
    }
}

public enum FileFilter: String, CaseIterable, Identifiable, Hashable {
    case all
    case pinned
    case cached
    case cloudOnly
    case dirty

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .all: return "All"
        case .pinned: return "Pinned"
        case .cached: return "Cached"
        case .cloudOnly: return "Cloud Only"
        case .dirty: return "Dirty"
        }
    }
}

@MainActor
@Observable
public final class AppStore {
    public let client: IpcClient
    public var selectedTab: NavTab = .files
    public var accounts: [AccountStatus] = []
    public var selectedAccountId: String?
    public var currentPath: String = "/"
    public var entries: [NodeSummary] = []
    public var searchQuery: String = ""
    public var fileFilter: FileFilter = .all
    public var transfers: [TransferStatus] = []
    public var conflicts: [ConflictRecord] = []
    public var cacheStats: [CacheStatsReport] = []
    public var highMiBInput: String = "5120"
    public var lowMiBInput: String = "4096"
    public var statusBanner: String = "Connecting to drivevfsd…"
    public var bannerIsError: Bool = false
    public var connected: Bool = false

    private var pollingTask: Task<Void, Never>?

    public init(socketPath: String = SocketPathResolver.resolve()) {
        self.client = IpcClient(socketPath: socketPath)
    }

    public var activeAccount: AccountStatus? {
        if let sel = selectedAccountId,
           let match = accounts.first(where: { $0.accountId == sel }) {
            return match
        }
        return accounts.first
    }

    public var activeCacheStats: CacheStatsReport? {
        if let sel = selectedAccountId,
           let match = cacheStats.first(where: { $0.accountId == sel }) {
            return match
        }
        return cacheStats.first
    }

    public var filteredEntries: [NodeSummary] {
        let needle = searchQuery.trimmingCharacters(in: .whitespaces).lowercased()
        return entries.filter { node in
            let matchesQuery = needle.isEmpty || node.name.lowercased().contains(needle)
            let matchesFilter: Bool
            switch fileFilter {
            case .all: matchesFilter = true
            case .pinned: matchesFilter = node.pinned
            case .cached: matchesFilter = node.localState == .cached
            case .cloudOnly: matchesFilter = node.localState == .cloudOnly
            case .dirty: matchesFilter = node.dirty || node.localState == .dirty
            }
            return matchesQuery && matchesFilter
        }
    }

    public var menuBarSymbolName: String {
        if !connected {
            return "icloud.slash"
        }
        if !conflicts.isEmpty || accounts.contains(where: { $0.openConflicts > 0 }) {
            return "exclamationmark.icloud.fill"
        }
        if !accounts.isEmpty && accounts.allSatisfy(\.paused) {
            return "pause.circle.fill"
        }
        if accounts.contains(where: { !$0.online }) {
            return "icloud.slash"
        }
        if accounts.contains(where: \.syncing) {
            return "arrow.triangle.2.circlepath.icloud"
        }
        return "icloud.fill"
    }

    public var statusSummary: String {
        if !connected {
            return "Disconnected from drivevfsd"
        }
        if !conflicts.isEmpty || accounts.contains(where: { $0.openConflicts > 0 }) {
            return "Attention: open conflicts"
        }
        if !accounts.isEmpty && accounts.allSatisfy(\.paused) {
            return "Sync paused"
        }
        if accounts.contains(where: { !$0.online }) {
            return "Offline"
        }
        if accounts.contains(where: \.syncing) {
            return "Syncing…"
        }
        return "Idle — up to date"
    }

    public func startPolling() {
        guard pollingTask == nil else { return }
        pollingTask = Task { [weak self] in
            while let self, !Task.isCancelled {
                await self.refreshAll()
                try? await Task.sleep(for: .seconds(2))
            }
        }
    }

    public func stopPolling() {
        pollingTask?.cancel()
        pollingTask = nil
    }

    public func refreshAll() async {
        do {
            let loadedAccounts = try await client.status(accountId: nil)
            connected = true
            accounts = loadedAccounts
            if selectedAccountId == nil {
                selectedAccountId = loadedAccounts.first?.accountId
            }
            if statusBanner.hasPrefix("Connecting") || statusBanner.hasPrefix("Disconnected") {
                statusBanner = "Connected (\(loadedAccounts.count) account(s))"
                bannerIsError = false
            }
        } catch {
            connected = false
            statusBanner = "Disconnected: \(error.localizedDescription)"
            bannerIsError = true
            return
        }

        let acc = selectedAccountId
        let path = currentPath
        do {
            entries = try await client.listDir(accountId: acc, path: path)
        } catch {
            statusBanner = "Directory error: \(error.localizedDescription)"
            bannerIsError = true
        }
        if let tr = try? await client.transfers(accountId: acc) {
            transfers = tr
        }
        if let cf = try? await client.conflicts(accountId: acc) {
            conflicts = cf
        }
        if let cs = try? await client.cacheStats(accountId: nil) {
            if let first = cs.first, highMiBInput == "5120" && lowMiBInput == "4096" {
                highMiBInput = String(first.highWatermarkBytes / (1024 * 1024))
                lowMiBInput = String(first.lowWatermarkBytes / (1024 * 1024))
            }
            cacheStats = cs
        }
    }

    public func selectAccount(_ accountId: String) {
        selectedAccountId = accountId
        currentPath = "/"
        searchQuery = ""
        Task { await refreshAll() }
    }

    public func navigate(to path: String) {
        currentPath = path
        searchQuery = ""
        let acc = selectedAccountId
        Task {
            do {
                entries = try await client.listDir(accountId: acc, path: path)
            } catch {
                statusBanner = "Directory error: \(error.localizedDescription)"
                bannerIsError = true
            }
        }
    }

    public func navigateUp() {
        guard currentPath != "/" else { return }
        let trimmed = currentPath.hasSuffix("/") ? String(currentPath.dropLast()) : currentPath
        if let idx = trimmed.lastIndex(of: "/") {
            currentPath = idx == trimmed.startIndex ? "/" : String(trimmed[..<idx])
        } else {
            currentPath = "/"
        }
        navigate(to: currentPath)
    }

    public func togglePin(node: NodeSummary) {
        let acc = selectedAccountId
        let nextPin = !node.pinned
        let recursive = node.kind == .folder
        Task {
            do {
                if nextPin {
                    let n = try await client.pin(accountId: acc, path: node.path, recursive: recursive)
                    setBanner("Pinned \(node.name) (\(n) file(s))", isError: false)
                } else {
                    let n = try await client.unpin(accountId: acc, path: node.path, recursive: recursive)
                    setBanner("Unpinned \(node.name) (\(n) file(s))", isError: false)
                }
                await refreshAll()
            } catch {
                setBanner("Pin failed: \(error.localizedDescription)", isError: true)
            }
        }
    }

    public func syncNow() {
        let acc = selectedAccountId
        Task {
            do {
                try await client.syncNow(accountId: acc)
                setBanner("Sync completed", isError: false)
                await refreshAll()
            } catch {
                setBanner("Sync failed: \(error.localizedDescription)", isError: true)
            }
        }
    }

    public func togglePause() {
        let acc = selectedAccountId
        let nextPaused = !(activeAccount?.paused ?? false)
        Task {
            do {
                try await client.setPaused(accountId: acc, paused: nextPaused)
                setBanner(nextPaused ? "Sync paused" : "Sync resumed", isError: false)
                await refreshAll()
            } catch {
                setBanner("Error: \(error.localizedDescription)", isError: true)
            }
        }
    }

    public func resolveConflict(_ conflict: ConflictRecord, resolution: ConflictResolution) {
        let acc = selectedAccountId
        Task {
            do {
                try await client.resolveConflict(
                    accountId: acc,
                    conflictId: conflict.id,
                    resolution: resolution
                )
                setBanner("Resolved conflict #\(conflict.id)", isError: false)
                await refreshAll()
            } catch {
                setBanner("Error: \(error.localizedDescription)", isError: true)
            }
        }
    }

    public func applyCacheLimits() {
        guard let highMiB = UInt64(highMiBInput.trimmingCharacters(in: .whitespaces)),
              let lowMiB = UInt64(lowMiBInput.trimmingCharacters(in: .whitespaces)) else {
            setBanner("Watermarks must be valid integers (MiB)", isError: true)
            return
        }
        guard lowMiB <= highMiB else {
            setBanner("Low watermark must be <= high watermark", isError: true)
            return
        }
        Task {
            do {
                try await client.setCacheLimits(
                    highBytes: highMiB * 1024 * 1024,
                    lowBytes: lowMiB * 1024 * 1024
                )
                setBanner("Updated cache watermarks", isError: false)
                await refreshAll()
            } catch {
                setBanner("Error: \(error.localizedDescription)", isError: true)
            }
        }
    }

    public func applyPreset(highMiB: UInt64, lowMiB: UInt64) {
        highMiBInput = String(highMiB)
        lowMiBInput = String(lowMiB)
        applyCacheLimits()
    }

    public func pruneCache() {
        let acc = selectedAccountId
        Task {
            do {
                let res = try await client.cachePrune(accountId: acc)
                setBanner(
                    "Pruned \(formatBytes(res.freedBytes)) (\(res.removedChunks) chunks)",
                    isError: false
                )
                await refreshAll()
            } catch {
                setBanner("Prune failed: \(error.localizedDescription)", isError: true)
            }
        }
    }

    public func openMountFolder() {
        guard let mnt = activeAccount?.mountPoint else {
            setBanner("No active account mount point available", isError: true)
            return
        }
        let url = URL(fileURLWithPath: mnt, isDirectory: true)
        if NSWorkspace.shared.open(url) {
            setBanner("Opened \(mnt)", isError: false)
        } else {
            setBanner("Could not open \(mnt)", isError: true)
        }
    }

    private func setBanner(_ message: String, isError: Bool) {
        statusBanner = message
        bannerIsError = isError
    }
}
