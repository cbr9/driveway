import Foundation

public func formatBytes(_ bytes: UInt64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB"]
    if bytes < 1024 {
        return "\(bytes) B"
    }
    var value = Double(bytes)
    var unitIndex = 0
    while value >= 1024.0 && unitIndex < units.count - 1 {
        value /= 1024.0
        unitIndex += 1
    }
    return String(format: "%.1f %@", value, units[unitIndex])
}

public func formatRelativeTime(
    _ epochSecs: Int64,
    now: Int64 = Int64(Date().timeIntervalSince1970)
) -> String {
    let delta = max(0, now - epochSecs)
    if delta < 5 {
        return "Just now"
    } else if delta < 60 {
        return "\(delta)s ago"
    } else if delta < 3600 {
        return "\(delta / 60)m ago"
    } else if delta < 86_400 {
        return "\(delta / 3600)h ago"
    } else {
        return "\(delta / 86_400)d ago"
    }
}

public struct Breadcrumb: Identifiable, Hashable, Sendable {
    public let label: String
    public let path: String
    public var id: String { path }
}

public func pathBreadcrumbs(_ path: String) -> [Breadcrumb] {
    var crumbs = [Breadcrumb(label: "My Drive", path: "/")]
    var accum = ""
    for segment in path.split(separator: "/").filter({ !$0.isEmpty }) {
        accum.append("/")
        accum.append(contentsOf: segment)
        crumbs.append(Breadcrumb(label: String(segment), path: accum))
    }
    return crumbs
}
