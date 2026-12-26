import XCTest
@testable import DriveVFS

final class ProtocolTests: XCTestCase {
    func testRequestEncodingMatchesDaemonWireFormat() throws {
        let encoder = JSONEncoder()

        let listData = try encoder.encode(IpcRequest.listDir(accountId: "personal", path: "/Docs"))
        let listObj = try JSONSerialization.jsonObject(with: listData) as? [String: Any]
        XCTAssertEqual(listObj?["op"] as? String, "list_dir")
        XCTAssertEqual(listObj?["account_id"] as? String, "personal")
        XCTAssertEqual(listObj?["path"] as? String, "/Docs")

        let pinData = try encoder.encode(IpcRequest.pin(accountId: nil, path: "/Docs", recursive: true))
        let pinObj = try JSONSerialization.jsonObject(with: pinData) as? [String: Any]
        XCTAssertEqual(pinObj?["op"] as? String, "pin")
        XCTAssertEqual(pinObj?["recursive"] as? Bool, true)

        let resolveData = try encoder.encode(
            IpcRequest.resolveConflict(accountId: "personal", conflictId: 7, resolution: .keepBoth)
        )
        let resolveObj = try JSONSerialization.jsonObject(with: resolveData) as? [String: Any]
        XCTAssertEqual(resolveObj?["op"] as? String, "resolve_conflict")
        XCTAssertEqual(resolveObj?["conflict_id"] as? Int, 7)
        XCTAssertEqual(resolveObj?["resolution"] as? String, "keep_both")

        let limitsData = try encoder.encode(
            IpcRequest.setCacheLimits(highWatermarkBytes: 2048, lowWatermarkBytes: 1024)
        )
        let limitsObj = try JSONSerialization.jsonObject(with: limitsData) as? [String: Any]
        XCTAssertEqual(limitsObj?["op"] as? String, "set_cache_limits")
        XCTAssertEqual(limitsObj?["high_watermark_bytes"] as? Int, 2048)
        XCTAssertEqual(limitsObj?["low_watermark_bytes"] as? Int, 1024)
    }

    func testResponseDecodingHandlesGoogleDocStubAndFlattenedPruned() throws {
        let decoder = JSONDecoder()

        let dirJson = """
        {"kind":"dir_listing","entries":[{"inode":101,"name":"Plan.webloc","path":"/Plan.webloc","kind":"google_doc_stub","size":240,"local_state":"cloud_only","pinned":false,"dirty":false,"read_only":true}]}
        """.data(using: .utf8)!
        let dirResp = try decoder.decode(IpcResponse.self, from: dirJson)
        guard case .dirListing(let entries) = dirResp else {
            return XCTFail("Expected dirListing")
        }
        XCTAssertEqual(entries.count, 1)
        XCTAssertEqual(entries[0].kind, .googleDocStub)
        XCTAssertEqual(entries[0].localState, .cloudOnly)

        let prunedJson = """
        {"kind":"pruned","freed_bytes":8192,"removed_chunks":4}
        """.data(using: .utf8)!
        let prunedResp = try decoder.decode(IpcResponse.self, from: prunedJson)
        guard case .pruned(let res) = prunedResp else {
            return XCTFail("Expected pruned")
        }
        XCTAssertEqual(res.freedBytes, 8192)
        XCTAssertEqual(res.removedChunks, 4)

        let conflictJson = """
        {"kind":"conflicts","conflicts":[{"id":3,"inode":102,"remote_id":"rem1","local_path":"/doc.txt","local_md5":"aaa","remote_md5":"bbb","base_revision_id":"rev1","remote_revision_id":"rev2","staging_path":"/tmp/s","status":"open","detected_at":1000}]}
        """.data(using: .utf8)!
        let conflictResp = try decoder.decode(IpcResponse.self, from: conflictJson)
        guard case .conflicts(let conflicts) = conflictResp else {
            return XCTFail("Expected conflicts")
        }
        XCTAssertEqual(conflicts.count, 1)
        XCTAssertEqual(conflicts[0].status, .open)

        let errJson = """
        {"kind":"error","message":"boom"}
        """.data(using: .utf8)!
        let errResp = try decoder.decode(IpcResponse.self, from: errJson)
        guard case .error(let msg) = errResp else {
            return XCTFail("Expected error")
        }
        XCTAssertEqual(msg, "boom")
    }

    func testFormattersAndBreadcrumbs() {
        XCTAssertEqual(formatBytes(0), "0 B")
        XCTAssertEqual(formatBytes(1536), "1.5 KiB")
        XCTAssertEqual(formatBytes(5 * 1024 * 1024), "5.0 MiB")
        XCTAssertEqual(formatRelativeTime(100, now: 102), "Just now")
        XCTAssertEqual(formatRelativeTime(100, now: 280), "3m ago")

        let crumbs = pathBreadcrumbs("/Projects/Swift/")
        XCTAssertEqual(crumbs.map(\.label), ["My Drive", "Projects", "Swift"])
        XCTAssertEqual(crumbs.map(\.path), ["/", "/Projects", "/Projects/Swift"])
    }

    func testConfigTomlSocketPathParsing() {
        let toml = """
        # top-level comment
        cache_dir = "/tmp/cache"
        ipc_socket_path = "/Users/alex/Library/Caches/drivevfs/custom.sock"

        [[accounts]]
        ipc_socket_path = "/should/be/ignored"
        """
        XCTAssertEqual(
            SocketPathResolver.parseIpcSocketPath(fromToml: toml),
            "/Users/alex/Library/Caches/drivevfs/custom.sock"
        )
    }
}
