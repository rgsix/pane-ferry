import CoreGraphics
import DisplayHardware
import Foundation
import Testing
@testable import PaneFerryNode

@Test @MainActor func offersAreLocalScopedAndGenerationBound() throws {
    let extensionSession = ScreenExtension()
    let receiver = UUID(), other = UUID()
    try extensionSession.offer(to: receiver, authorize: {})
    let id = try #require(extensionSession.status(for: receiver)["offer"] as? String)
    #expect(extensionSession.status(for: receiver)["state"] as? String == "pending")
    #expect(extensionSession.status(for: other)["offer"] is NSNull)
    try extensionSession.offer(to: receiver, authorize: { throw NodeError.invalid_request })
    #expect(extensionSession.status(for: receiver)["offer"] as? String == id)
    #expect(throws: NodeError.session_controlled) { try extensionSession.offer(to: other, authorize: {}) }
    #expect(throws: NodeError.session_expired) { try extensionSession.stop(peer: other, id: id) }
    try extensionSession.stop(peer: receiver, id: id)
    try extensionSession.offer(to: receiver, authorize: {})
    #expect(throws: NodeError.session_expired) { try extensionSession.stop(peer: receiver, id: id) }
    #expect(extensionSession.status(for: receiver)["offer"] as? String != id)
}

@Test(.enabled(if: ProcessInfo.processInfo.environment["PANEFERRY_TEST_VIRTUAL_DISPLAY"] == "1"))
@MainActor func windowServerAddsAndRemovesOnlyTheOwnedDisplay() async throws {
    func active() throws -> Set<CGDirectDisplayID> {
        var list = [CGDirectDisplayID](repeating: 0, count: 64)
        var count: UInt32 = 0
        try #require(CGGetActiveDisplayList(64, &list, &count) == .success)
        return Set(list.prefix(Int(count)))
    }
    let before = try active()
    try #require(!before.isEmpty && PFExtensionDisplay.available)
    var device = PFExtensionDisplay(width: 1920, height: 1080)
    let id = try #require(device?.displayID)
    for _ in 0..<50 where !((try active()).contains(id)) { try await Task.sleep(nanoseconds:50_000_000) }
    #expect(try active() == before.union([id]))
    #expect(CGDisplayIsInMirrorSet(id) == 0)
    #expect(CGDisplayPixelsWide(id) == 1920 && CGDisplayPixelsHigh(id) == 1080)
    device = nil
    for _ in 0..<50 where (try active()).contains(id) { try await Task.sleep(nanoseconds:50_000_000) }
    #expect(try active() == before)
}
