import Darwin
import Foundation

public enum IpcError: LocalizedError, Sendable {
    case invalidSocketPath(String)
    case connectionFailed(String)
    case ioFailed(String)
    case daemonClosed
    case daemonError(String)
    case unexpectedResponse(String)

    public var errorDescription: String? {
        switch self {
        case .invalidSocketPath(let path):
            return "Invalid IPC socket path: \(path)"
        case .connectionFailed(let msg):
            return "Could not connect to drivevfsd: \(msg)"
        case .ioFailed(let msg):
            return "IPC I/O error: \(msg)"
        case .daemonClosed:
            return "drivevfsd closed the IPC connection"
        case .daemonError(let msg):
            return msg
        case .unexpectedResponse(let msg):
            return "Unexpected IPC response: \(msg)"
        }
    }
}

public enum SocketPathResolver {
    public static func resolve(
        arguments: [String] = CommandLine.arguments,
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) -> String {
        if let idx = arguments.firstIndex(of: "--socket"), idx + 1 < arguments.count {
            return arguments[idx + 1]
        }
        if let envSock = environment["DRIVEVFS_SOCKET"], !envSock.isEmpty {
            return envSock
        }
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        let configPath = "\(home)/Library/Application Support/drivevfs/config.toml"
        if let text = try? String(contentsOfFile: configPath, encoding: .utf8),
           let parsed = parseIpcSocketPath(fromToml: text) {
            return parsed
        }
        // Matches Rust `dirs::runtime_dir().or_else(dirs::cache_dir)` on macOS.
        return "\(home)/Library/Caches/drivevfs/drivevfsd.sock"
    }

    public static func parseIpcSocketPath(fromToml content: String) -> String? {
        for rawLine in content.split(separator: "\n", omittingEmptySubsequences: false) {
            let trimmed = rawLine.trimmingCharacters(in: .whitespaces)
            if trimmed.isEmpty || trimmed.hasPrefix("#") {
                continue
            }
            if trimmed.hasPrefix("[") {
                // Only top-level `ipc_socket_path` belongs to `Config`.
                break
            }
            guard let eq = trimmed.firstIndex(of: "=") else {
                continue
            }
            let key = trimmed[..<eq].trimmingCharacters(in: .whitespaces)
            guard key == "ipc_socket_path" else {
                continue
            }
            let value = trimmed[trimmed.index(after: eq)...].trimmingCharacters(in: .whitespaces)
            if (value.hasPrefix("\"") && value.hasSuffix("\""))
                || (value.hasPrefix("'") && value.hasSuffix("'")) {
                let inner = value.dropFirst().dropLast()
                return inner.isEmpty ? nil : String(inner)
            }
        }
        return nil
    }
}

public actor IpcClient {
    public let socketPath: String
    private let encoder = JSONEncoder()
    private let decoder = JSONDecoder()

    public init(socketPath: String = SocketPathResolver.resolve()) {
        self.socketPath = socketPath
    }

    public func send(_ request: IpcRequest) throws -> IpcResponse {
        var payload = try encoder.encode(request)
        payload.append(0x0A) // newline delimiter

        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else {
            throw IpcError.connectionFailed(Self.lastErrnoMessage())
        }
        defer { _ = Darwin.close(fd) }

        var noSigPipe: Int32 = 1
        _ = setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &noSigPipe, socklen_t(MemoryLayout<Int32>.size))

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let pathBytes = Array(socketPath.utf8)
        let maxPathLen = MemoryLayout.size(ofValue: addr.sun_path)
        guard !pathBytes.isEmpty && pathBytes.count < maxPathLen else {
            throw IpcError.invalidSocketPath(socketPath)
        }
        withUnsafeMutableBytes(of: &addr.sun_path) { buf in
            buf.initializeMemory(as: UInt8.self, repeating: 0)
            pathBytes.withUnsafeBytes { src in
                buf.copyMemory(from: src)
            }
        }
        let addrLen = socklen_t(MemoryLayout.offset(of: \sockaddr_un.sun_path)! + pathBytes.count + 1)
        let connectResult = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.connect(fd, sa, addrLen)
            }
        }
        guard connectResult == 0 else {
            throw IpcError.connectionFailed(Self.lastErrnoMessage())
        }

        // Write full request line.
        try payload.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return }
            var sent = 0
            while sent < raw.count {
                let n = Darwin.write(fd, base.advanced(by: sent), raw.count - sent)
                if n < 0 {
                    if errno == EINTR { continue }
                    throw IpcError.ioFailed(Self.lastErrnoMessage())
                }
                sent += n
            }
        }

        // Read single newline-terminated JSON response.
        var lineData = Data()
        var chunk = [UInt8](repeating: 0, count: 4096)
        while true {
            let n = Darwin.read(fd, &chunk, chunk.count)
            if n < 0 {
                if errno == EINTR { continue }
                throw IpcError.ioFailed(Self.lastErrnoMessage())
            }
            if n == 0 {
                if lineData.isEmpty {
                    throw IpcError.daemonClosed
                }
                break
            }
            if let nl = chunk[0..<n].firstIndex(of: 0x0A) {
                lineData.append(contentsOf: chunk[0..<nl])
                break
            }
            lineData.append(contentsOf: chunk[0..<n])
        }

        return try decoder.decode(IpcResponse.self, from: lineData)
    }

    public func status(accountId: String? = nil) throws -> [AccountStatus] {
        switch try send(.status(accountId: accountId)) {
        case .status(let accounts): return accounts
        case .error(let msg): throw IpcError.daemonError(msg)
        case let other: throw IpcError.unexpectedResponse("\(other)")
        }
    }

    public func listDir(accountId: String?, path: String) throws -> [NodeSummary] {
        switch try send(.listDir(accountId: accountId, path: path)) {
        case .dirListing(let entries): return entries
        case .error(let msg): throw IpcError.daemonError(msg)
        case let other: throw IpcError.unexpectedResponse("\(other)")
        }
    }

    public func pin(accountId: String?, path: String, recursive: Bool) throws -> Int {
        switch try send(.pin(accountId: accountId, path: path, recursive: recursive)) {
        case .pinnedCount(let count): return count
        case .error(let msg): throw IpcError.daemonError(msg)
        case let other: throw IpcError.unexpectedResponse("\(other)")
        }
    }

    public func unpin(accountId: String?, path: String, recursive: Bool) throws -> Int {
        switch try send(.unpin(accountId: accountId, path: path, recursive: recursive)) {
        case .pinnedCount(let count): return count
        case .error(let msg): throw IpcError.daemonError(msg)
        case let other: throw IpcError.unexpectedResponse("\(other)")
        }
    }

    public func transfers(accountId: String? = nil) throws -> [TransferStatus] {
        switch try send(.transfers(accountId: accountId)) {
        case .transfers(let list): return list
        case .error(let msg): throw IpcError.daemonError(msg)
        case let other: throw IpcError.unexpectedResponse("\(other)")
        }
    }

    public func conflicts(accountId: String? = nil) throws -> [ConflictRecord] {
        switch try send(.conflicts(accountId: accountId)) {
        case .conflicts(let list): return list
        case .error(let msg): throw IpcError.daemonError(msg)
        case let other: throw IpcError.unexpectedResponse("\(other)")
        }
    }

    public func resolveConflict(
        accountId: String?,
        conflictId: Int64,
        resolution: ConflictResolution
    ) throws {
        switch try send(.resolveConflict(accountId: accountId, conflictId: conflictId, resolution: resolution)) {
        case .ok: return
        case .error(let msg): throw IpcError.daemonError(msg)
        case let other: throw IpcError.unexpectedResponse("\(other)")
        }
    }

    public func cacheStats(accountId: String? = nil) throws -> [CacheStatsReport] {
        switch try send(.cacheStats(accountId: accountId)) {
        case .cacheStats(let stats): return stats
        case .error(let msg): throw IpcError.daemonError(msg)
        case let other: throw IpcError.unexpectedResponse("\(other)")
        }
    }

    public func cachePrune(accountId: String?, targetBytes: UInt64? = nil) throws -> PruneResult {
        switch try send(.cachePrune(accountId: accountId, targetBytes: targetBytes)) {
        case .pruned(let res): return res
        case .error(let msg): throw IpcError.daemonError(msg)
        case let other: throw IpcError.unexpectedResponse("\(other)")
        }
    }

    public func setCacheLimits(highBytes: UInt64, lowBytes: UInt64) throws {
        switch try send(.setCacheLimits(highWatermarkBytes: highBytes, lowWatermarkBytes: lowBytes)) {
        case .ok: return
        case .error(let msg): throw IpcError.daemonError(msg)
        case let other: throw IpcError.unexpectedResponse("\(other)")
        }
    }

    public func syncNow(accountId: String? = nil) throws {
        switch try send(.syncNow(accountId: accountId)) {
        case .ok: return
        case .error(let msg): throw IpcError.daemonError(msg)
        case let other: throw IpcError.unexpectedResponse("\(other)")
        }
    }

    public func setPaused(accountId: String?, paused: Bool) throws {
        switch try send(.setPaused(accountId: accountId, paused: paused)) {
        case .ok: return
        case .error(let msg): throw IpcError.daemonError(msg)
        case let other: throw IpcError.unexpectedResponse("\(other)")
        }
    }

    private static func lastErrnoMessage() -> String {
        String(cString: strerror(errno))
    }
}
