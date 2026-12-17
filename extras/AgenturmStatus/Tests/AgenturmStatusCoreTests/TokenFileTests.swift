import Foundation
import XCTest
@testable import AgenturmStatusCore

final class TokenFileTests: XCTestCase {
    func testOwnerOnlyRegularFileTokenPolicy() throws {
        let directory = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let path = try writeTokenFile(in: directory)
        let token = try ReadToken.load(from: path).get()
        XCTAssertEqual(token.value, testToken)
        XCTAssertEqual(token.bearerHeader, "Bearer \(testToken)")

        let newlinePath = try writeTokenFile(in: directory, contents: testToken + "\n")
        XCTAssertEqual((try? ReadToken.load(from: newlinePath).get())?.value, testToken)

        for contents in [
            testToken + "\n\n",
            testToken.uppercased(),
            String(testToken.dropLast()),
            testToken + "0",
            String(repeating: "g", count: 64),
            "",
        ] {
            _ = try writeTokenFile(in: directory, contents: contents)
            if case .success = ReadToken.load(from: path) {
                XCTFail("accepted invalid token contents")
            }
        }

        _ = try writeTokenFile(in: directory, contents: testToken, mode: 0o644)
        if case .success = ReadToken.load(from: path) {
            XCTFail("accepted group/world readable token")
        }
        _ = try writeTokenFile(in: directory, contents: testToken, mode: 0o600)
        let link = directory.appendingPathComponent("read-token-link").path
        try FileManager.default.createSymbolicLink(atPath: link, withDestinationPath: path)
        if case .success = ReadToken.load(from: link) {
            XCTFail("accepted symlink token")
        }
        if case .success = ReadToken.load(from: directory.path) {
            XCTFail("accepted directory as token")
        }
        if case .success = ReadToken.load(from: directory.appendingPathComponent("missing").path) {
            XCTFail("accepted missing token")
        }
    }
}
