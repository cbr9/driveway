import Foundation

public enum NodeKind: String, Codable, Sendable, Hashable {
    case folder
    case file
    case googleDocStub = "google_doc_stub"
    case shortcut
    case virtualFolder = "virtual_folder"

    public var isDirectory: Bool {
        self == .folder || self == .virtualFolder
    }
}

public enum LocalState: String, Codable, Sendable, Hashable {
    case cloudOnly = "cloud_only"
    case cached
    case pinned
    case dirty
    case syncing
    case conflict

    public var label: String {
        switch self {
        case .cloudOnly: return "Cloud Only"
        case .cached: return "Cached"
        case .pinned: return "Pinned"
        case .dirty: return "Dirty"
        case .syncing: return "Syncing"
        case .conflict: return "Conflict"
        }
    }
}

public enum TransferDirection: String, Codable, Sendable, Hashable {
    case download
    case upload
}

public enum TransferState: String, Codable, Sendable, Hashable {
    case queued
    case active
    case retrying
    case failed

    public var label: String {
        switch self {
        case .queued: return "Queued"
        case .active: return "Transferring"
        case .retrying: return "Retrying"
        case .failed: return "Failed"
        }
    }
}

public enum ConflictStatus: String, Codable, Sendable, Hashable {
    case open
    case resolvedKeepLocal = "resolved_keep_local"
    case resolvedKeepRemote = "resolved_keep_remote"
    case resolvedKeepBoth = "resolved_keep_both"
}

public enum ConflictResolution: String, Codable, Sendable, Hashable {
    case keepLocal = "keep_local"
    case keepRemote = "keep_remote"
    case keepBoth = "keep_both"
}

public struct AccountStatus: Codable, Sendable, Identifiable, Hashable {
    public let accountId: String
    public let email: String
    public let mountPoint: String
    public let online: Bool
    public let paused: Bool
    public let syncing: Bool
    public let lastSyncAt: Int64?
    public let lastError: String?
    public let quotaLimit: UInt64?
    public let quotaUsage: UInt64
    public let pendingUploads: Int
    public let openConflicts: Int
    public let cachedBytes: UInt64

    public var id: String { accountId }

    enum CodingKeys: String, CodingKey {
        case accountId = "account_id"
        case email
        case mountPoint = "mount_point"
        case online
        case paused
        case syncing
        case lastSyncAt = "last_sync_at"
        case lastError = "last_error"
        case quotaLimit = "quota_limit"
        case quotaUsage = "quota_usage"
        case pendingUploads = "pending_uploads"
        case openConflicts = "open_conflicts"
        case cachedBytes = "cached_bytes"
    }
}

public struct NodeSummary: Codable, Sendable, Identifiable, Hashable {
    public let inode: UInt64
    public let name: String
    public let path: String
    public let kind: NodeKind
    public let size: UInt64
    public let localState: LocalState
    public let pinned: Bool
    public let dirty: Bool
    public let readOnly: Bool

    public var id: String { "\(inode):\(path)" }

    enum CodingKeys: String, CodingKey {
        case inode
        case name
        case path
        case kind
        case size
        case localState = "local_state"
        case pinned
        case dirty
        case readOnly = "read_only"
    }
}

public struct TransferStatus: Codable, Sendable, Identifiable, Hashable {
    public let id: String
    public let accountId: String
    public let inode: UInt64
    public let path: String
    public let direction: TransferDirection
    public let state: TransferState
    public let bytesDone: UInt64
    public let bytesTotal: UInt64
    public let attempts: UInt32
    public let error: String?
    public let updatedAt: Int64

    enum CodingKeys: String, CodingKey {
        case id
        case accountId = "account_id"
        case inode
        case path
        case direction
        case state
        case bytesDone = "bytes_done"
        case bytesTotal = "bytes_total"
        case attempts
        case error
        case updatedAt = "updated_at"
    }
}

public struct ConflictRecord: Codable, Sendable, Identifiable, Hashable {
    public let id: Int64
    public let inode: UInt64
    public let remoteId: String
    public let localPath: String
    public let localMd5: String?
    public let remoteMd5: String?
    public let baseRevisionId: String?
    public let remoteRevisionId: String?
    public let stagingPath: String
    public let status: ConflictStatus
    public let detectedAt: Int64

    enum CodingKeys: String, CodingKey {
        case id
        case inode
        case remoteId = "remote_id"
        case localPath = "local_path"
        case localMd5 = "local_md5"
        case remoteMd5 = "remote_md5"
        case baseRevisionId = "base_revision_id"
        case remoteRevisionId = "remote_revision_id"
        case stagingPath = "staging_path"
        case status
        case detectedAt = "detected_at"
    }
}

public struct CacheStatsReport: Codable, Sendable, Identifiable, Hashable {
    public let accountId: String
    public let totalBytes: UInt64
    public let chunkCount: UInt64
    public let pinnedBytes: UInt64
    public let dirtyBytes: UInt64
    public let evictableBytes: UInt64
    public let highWatermarkBytes: UInt64
    public let lowWatermarkBytes: UInt64

    public var id: String { accountId }

    enum CodingKeys: String, CodingKey {
        case accountId = "account_id"
        case totalBytes = "total_bytes"
        case chunkCount = "chunk_count"
        case pinnedBytes = "pinned_bytes"
        case dirtyBytes = "dirty_bytes"
        case evictableBytes = "evictable_bytes"
        case highWatermarkBytes = "high_watermark_bytes"
        case lowWatermarkBytes = "low_watermark_bytes"
    }
}

public struct PruneResult: Codable, Sendable, Hashable {
    public let freedBytes: UInt64
    public let removedChunks: Int

    enum CodingKeys: String, CodingKey {
        case freedBytes = "freed_bytes"
        case removedChunks = "removed_chunks"
    }
}

public enum IpcRequest: Encodable, Sendable {
    case ping
    case status(accountId: String?)
    case listDir(accountId: String?, path: String)
    case pin(accountId: String?, path: String, recursive: Bool)
    case unpin(accountId: String?, path: String, recursive: Bool)
    case transfers(accountId: String?)
    case conflicts(accountId: String?)
    case resolveConflict(accountId: String?, conflictId: Int64, resolution: ConflictResolution)
    case cacheStats(accountId: String?)
    case cachePrune(accountId: String?, targetBytes: UInt64?)
    case setCacheLimits(highWatermarkBytes: UInt64, lowWatermarkBytes: UInt64)
    case syncNow(accountId: String?)
    case setPaused(accountId: String?, paused: Bool)
    case subscribeEvents

    enum CodingKeys: String, CodingKey {
        case op
        case accountId = "account_id"
        case path
        case recursive
        case conflictId = "conflict_id"
        case resolution
        case targetBytes = "target_bytes"
        case highWatermarkBytes = "high_watermark_bytes"
        case lowWatermarkBytes = "low_watermark_bytes"
        case paused
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .ping:
            try c.encode("ping", forKey: .op)
        case .status(let accountId):
            try c.encode("status", forKey: .op)
            try c.encode(accountId, forKey: .accountId)
        case .listDir(let accountId, let path):
            try c.encode("list_dir", forKey: .op)
            try c.encode(accountId, forKey: .accountId)
            try c.encode(path, forKey: .path)
        case .pin(let accountId, let path, let recursive):
            try c.encode("pin", forKey: .op)
            try c.encode(accountId, forKey: .accountId)
            try c.encode(path, forKey: .path)
            try c.encode(recursive, forKey: .recursive)
        case .unpin(let accountId, let path, let recursive):
            try c.encode("unpin", forKey: .op)
            try c.encode(accountId, forKey: .accountId)
            try c.encode(path, forKey: .path)
            try c.encode(recursive, forKey: .recursive)
        case .transfers(let accountId):
            try c.encode("transfers", forKey: .op)
            try c.encode(accountId, forKey: .accountId)
        case .conflicts(let accountId):
            try c.encode("conflicts", forKey: .op)
            try c.encode(accountId, forKey: .accountId)
        case .resolveConflict(let accountId, let conflictId, let resolution):
            try c.encode("resolve_conflict", forKey: .op)
            try c.encode(accountId, forKey: .accountId)
            try c.encode(conflictId, forKey: .conflictId)
            try c.encode(resolution, forKey: .resolution)
        case .cacheStats(let accountId):
            try c.encode("cache_stats", forKey: .op)
            try c.encode(accountId, forKey: .accountId)
        case .cachePrune(let accountId, let targetBytes):
            try c.encode("cache_prune", forKey: .op)
            try c.encode(accountId, forKey: .accountId)
            try c.encode(targetBytes, forKey: .targetBytes)
        case .setCacheLimits(let high, let low):
            try c.encode("set_cache_limits", forKey: .op)
            try c.encode(high, forKey: .highWatermarkBytes)
            try c.encode(low, forKey: .lowWatermarkBytes)
        case .syncNow(let accountId):
            try c.encode("sync_now", forKey: .op)
            try c.encode(accountId, forKey: .accountId)
        case .setPaused(let accountId, let paused):
            try c.encode("set_paused", forKey: .op)
            try c.encode(accountId, forKey: .accountId)
            try c.encode(paused, forKey: .paused)
        case .subscribeEvents:
            try c.encode("subscribe_events", forKey: .op)
        }
    }
}

public enum IpcResponse: Decodable, Sendable {
    case pong
    case ok
    case error(message: String)
    case status(accounts: [AccountStatus])
    case dirListing(entries: [NodeSummary])
    case pinnedCount(affectedFiles: Int)
    case transfers(transfers: [TransferStatus])
    case conflicts(conflicts: [ConflictRecord])
    case cacheStats(stats: [CacheStatsReport])
    case pruned(PruneResult)
    case subscribed

    enum CodingKeys: String, CodingKey {
        case kind
        case message
        case accounts
        case entries
        case affectedFiles = "affected_files"
        case transfers
        case conflicts
        case stats
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try c.decode(String.self, forKey: .kind)
        switch kind {
        case "pong":
            self = .pong
        case "ok":
            self = .ok
        case "error":
            self = .error(message: try c.decode(String.self, forKey: .message))
        case "status":
            self = .status(accounts: try c.decode([AccountStatus].self, forKey: .accounts))
        case "dir_listing":
            self = .dirListing(entries: try c.decode([NodeSummary].self, forKey: .entries))
        case "pinned_count":
            self = .pinnedCount(affectedFiles: try c.decode(Int.self, forKey: .affectedFiles))
        case "transfers":
            self = .transfers(transfers: try c.decode([TransferStatus].self, forKey: .transfers))
        case "conflicts":
            self = .conflicts(conflicts: try c.decode([ConflictRecord].self, forKey: .conflicts))
        case "cache_stats":
            self = .cacheStats(stats: try c.decode([CacheStatsReport].self, forKey: .stats))
        case "pruned":
            // Rust serde flattens PruneResult fields directly alongside "kind": "pruned".
            self = .pruned(try PruneResult(from: decoder))
        case "subscribed":
            self = .subscribed
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .kind,
                in: c,
                debugDescription: "Unknown IPC response kind: \(kind)"
            )
        }
    }
}

public enum IpcEvent: Decodable, Sendable {
    case statusChanged(accountId: String, online: Bool, paused: Bool, syncing: Bool)
    case transferUpdated(TransferStatus)
    case transferRemoved(id: String)
    case conflictDetected(ConflictRecord)
    case conflictResolved(conflictId: Int64, status: ConflictStatus)

    enum CodingKeys: String, CodingKey {
        case event
        case accountId = "account_id"
        case online
        case paused
        case syncing
        case id
        case conflictId = "conflict_id"
        case status
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let event = try c.decode(String.self, forKey: .event)
        switch event {
        case "status_changed":
            self = .statusChanged(
                accountId: try c.decode(String.self, forKey: .accountId),
                online: try c.decode(Bool.self, forKey: .online),
                paused: try c.decode(Bool.self, forKey: .paused),
                syncing: try c.decode(Bool.self, forKey: .syncing)
            )
        case "transfer_updated":
            self = .transferUpdated(try TransferStatus(from: decoder))
        case "transfer_removed":
            self = .transferRemoved(id: try c.decode(String.self, forKey: .id))
        case "conflict_detected":
            self = .conflictDetected(try ConflictRecord(from: decoder))
        case "conflict_resolved":
            self = .conflictResolved(
                conflictId: try c.decode(Int64.self, forKey: .conflictId),
                status: try c.decode(ConflictStatus.self, forKey: .status)
            )
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .event,
                in: c,
                debugDescription: "Unknown IPC event type: \(event)"
            )
        }
    }
}
