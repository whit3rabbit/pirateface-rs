// Offline: every endpoint points at a closed local port, and caches live in a temp folder.
import Foundation
import XCTest
@testable import Pirateface

final class ClientTests: XCTestCase {
    var dir: URL!

    override func setUpWithError() throws {
        dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        // Nothing listens on port 9: no test can reach the real site or Hugging Face.
        setenv("PF_API", "http://127.0.0.1:9", 1)
        setenv("HF_ENDPOINT", "http://127.0.0.1:9", 1)
        setenv("PF_NO_RESCUE", "1", 1)
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: dir)
    }

    func client() throws -> Client {
        try Client(options: Options(
            hfToken: "",
            hfCache: dir.appendingPathComponent("hub").path,
            cacheDir: dir.appendingPathComponent("pf").path,
            useSwarm: false
        ))
    }

    func testBadRepoIdIsInvalid() async throws {
        let c = try client()
        do {
            _ = try await c.plan(request: DownloadRequest(repo: "../etc"))
            XCTFail("expected an error")
        } catch PirateFaceError.Invalid(let message) {
            XCTAssertTrue(message.contains("owner/name"))
        }
    }

    func testCancelledTokenStopsTheCall() async throws {
        let c = try client()
        let token = CancelToken()
        token.cancel()
        XCTAssertTrue(token.isCancelled())
        do {
            _ = try await c.download(request: DownloadRequest(repo: "org/model"), cancel: token)
            XCTFail("expected an error")
        } catch PirateFaceError.Cancelled {
        }
    }

    func testUnreachableEndpointsSayUnreachable() async throws {
        let c = try client()
        do {
            _ = try await c.get(repo: "org/model", path: "config.json")
            XCTFail("expected an error")
        } catch PirateFaceError.Unreachable {
        }
    }

    func testBadOptionsAreRefused() throws {
        XCTAssertThrowsError(try Client(options: Options(noUpload: true, uploadRate: 10)))
    }

    func testOptionsNeverPrintTheToken() {
        // description/debugDescription come from Rust (exported Display/Debug), which redacts it.
        let secret = "hf_TESTtokenDoNotPrint0123456789"
        let o = Options(hfToken: secret, hfCache: "/tmp/hub")
        for shown in [String(describing: o), String(reflecting: o), "\(o)"] {
            XCTAssertFalse(shown.contains(secret), shown)
            XCTAssertTrue(shown.contains("<redacted>"), shown)
        }
    }
}
