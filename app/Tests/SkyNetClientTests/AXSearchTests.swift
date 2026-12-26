import AppKit
import Foundation
import Testing
@testable import SkyNetClient
@testable import SkyNetCore

@Suite struct AXSearchTests {
    @Test func targetSetButNotFoundReadsNoApp() {
        // Whatever app is frontmost, a missing target never falls back to it.
        let missing = "skynet-no-such-app-\(UUID().uuidString)"
        #expect(AXSearch.app(target: missing) == nil)
        let m = Mapping(shotW: 1280, shotH: 831, display: DisplayGeometry(id: 1, x: 0, y: 0, widthPt: 1512, heightPt: 982, scale: 2))
        let (name, els) = AXSearch.elements(of: AXSearch.app(target: missing), mapping: m)
        #expect(name == nil && els.isEmpty)
        #expect(AXSearch.windowRects(of: AXSearch.app(target: missing), mapping: m).isEmpty)
    }

    @Test func boundTargetThatExitedReadsNoApp() throws {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/bin/sleep")
        p.arguments = ["60"]
        try p.run()
        let id = try #require(ProcessIdentity.of(p.processIdentifier))
        // A command-line process is no NSRunningApplication, so nil is fine
        // here; it must never be some other process.
        let alive = AXSearch.app(target: "sleep", bound: id)
        #expect(alive == nil || alive?.processIdentifier == p.processIdentifier)
        p.terminate()
        p.waitUntilExit()
        #expect(AXSearch.app(target: "sleep", bound: id) == nil)  // never another process, never the frontmost app
    }

    @Test func boundTargetWinsOverName() throws {
        let me = ProcessInfo.processInfo.processIdentifier
        let id = try #require(ProcessIdentity.of(me))
        // The name points at Finder; only the bound instance (or nothing, as
        // the test runner is no GUI app) may be read, never Finder.
        let a = AXSearch.app(target: "Finder", bound: id)
        #expect(a == nil || a?.processIdentifier == me)
        #expect(a?.bundleIdentifier != "com.apple.finder")
    }

    @Test func stateReportsNoOtherFrontmostAppWhileATargetIsSet() {
        #expect(ClientSession.reportedFrontmost(name: "Mail", pid: 10, hasTarget: true, targetPID: 20) == nil)
        #expect(ClientSession.reportedFrontmost(name: "Mail", pid: 10, hasTarget: true, targetPID: nil) == nil)
        #expect(ClientSession.reportedFrontmost(name: "FixtureApp", pid: 20, hasTarget: true, targetPID: 20) == "FixtureApp")
        #expect(ClientSession.reportedFrontmost(name: "Mail", pid: 10, hasTarget: false, targetPID: nil) == "Mail")
    }

    final class Clock { var t = 0.0 }

    @Test func anAppThatHangsEndsTheWalkAtItsDeadline() {
        struct Node { var name: String, frame: CGRect, children: [Node] = [] }
        let button = Node(name: "button", frame: CGRect(x: 10, y: 10, width: 20, height: 20))
        let front = Node(name: "front", frame: CGRect(x: 0, y: 0, width: 100, height: 100), children: [button])
        let back = Node(name: "back", frame: CGRect(x: 0, y: 0, width: 100, height: 100))
        let clock = Clock()
        func deepest(_ p: CGPoint, slow: Double) -> (String?, Int) {
            let deadline = AXDeadline(seconds: 2, now: { clock.t })
            var reads = 0
            let n = AXWalk.deepest(at: p, from: [front, back], frame: { reads += 1; clock.t += slow; return $0.frame },
                                   children: { $0.children }, expired: { deadline.passed })
            return (n?.name, reads)
        }
        #expect(deepest(CGPoint(x: 15, y: 15), slow: 0).0 == "button")
        #expect(deepest(CGPoint(x: 90, y: 90), slow: 0).0 == "front")  // same size: the front window
        let hung = deepest(CGPoint(x: 15, y: 15), slow: 1)
        #expect(hung.0 == nil && hung.1 == 2)
    }

    @Test func aStopWhileTheHitIsReadGivesNothingToClick() {
        var stopped = false, walks = 0
        func settle(leaf: Bool, stops: Bool) -> String? {
            stopped = false
            return AXWalk.settled("hit", isLeaf: { _ in stopped = stops; return leaf }, stop: { stopped }) {
                walks += 1
                return "deeper"
            }
        }
        #expect(settle(leaf: true, stops: false) == "hit" && walks == 0)
        #expect(settle(leaf: false, stops: false) == "deeper" && walks == 1)
        #expect(settle(leaf: true, stops: true) == nil)
        #expect(settle(leaf: false, stops: true) == nil && walks == 1)
    }

    @Test func noReadStartsPastTheDeadline() {
        let m = Mapping(shotW: 100, shotH: 100, display: DisplayGeometry(id: 1, x: 0, y: 0, widthPt: 100, heightPt: 100, scale: 1))
        let r = AXSearch.collect(of: .current, mapping: m, limit: 10, maxNodes: 10, deadline: AXDeadline(seconds: 0))
        #expect(r.found.isEmpty && r.late)  // told apart from an app without elements
        #expect(!AXSearch.collect(of: nil, mapping: m, limit: 10, maxNodes: 10).late)
    }

    @Test func secureFieldsAreNeverListed() {
        #expect(AXSearch.isSecure(role: "AXTextField", subrole: "AXSecureTextField"))
        #expect(AXSearch.isSecure(role: "AXSecureTextField", subrole: ""))
        #expect(!AXSearch.isSecure(role: "AXTextField", subrole: ""))
    }
}
