import Combine
import CoreGraphics
import Foundation
import Testing
@testable import SkyNetClient
@testable import SkyNetCore

/// The overlay redraws only when a frame step changes the picture. No window is shown.
@MainActor @Suite struct OverlayRedrawTests {
    /// Counts how often the views are told to redraw.
    final class Redraws {
        var count = 0
        var watch: AnyCancellable?
        init(_ m: BuddyModel) { watch = m.objectWillChange.sink { [weak self] _ in self?.count += 1 } }
        init(_ s: DrawingStore) { watch = s.objectWillChange.sink { [weak self] _ in self?.count += 1 } }
    }

    /// A model that has caught up with a still pointer, and its clock.
    @MainActor final class Stage {
        let m = BuddyModel()
        let redraws: Redraws
        var t = BuddyModel.now

        init() {
            redraws = Redraws(m)
            run(300)
            redraws.count = 0
        }

        /// Step the model at 60 Hz.
        func run(_ frames: Int, pointer: CGPoint = CGPoint(x: 300, y: 300)) {
            for _ in 0..<frames {
                t += 1.0 / 60
                m.advance(pointer: pointer, now: t)
            }
        }
    }

    @Test func aHiddenCompanionWithNothingToShowNeverRedraws() {
        let s = Stage(), m = s.m
        m.set(state: .thinking)
        m.visible = false
        s.redraws.count = 0
        s.run(60)
        s.run(60, pointer: CGPoint(x: 900, y: 500))  // it follows, unseen
        #expect(s.redraws.count == 0)
        #expect(m.pose.tip.x > 800)  // where it is stays known
        #expect(abs(m.pose.time - s.t) < 0.001)  // and so does the drawing layer's clock
    }

    @Test func anIdleCompanionOnlyBreathesAndFarBelow60Hz() {
        let s = Stage()
        s.run(240)  // 4 s: more than one breath
        #expect(s.redraws.count <= 60)
        if !Theme.Motion.reduce { #expect(s.redraws.count >= 10) }
    }

    @Test func movementIsDrawnAndNoSlowDriftIsLost() {
        let s = Stage(), m = s.m
        s.run(10, pointer: CGPoint(x: 600, y: 300))
        #expect(s.redraws.count >= 9)
        // Many steps that are each too small to see add up to redraws.
        var a = BuddyModel.Pose(), b = BuddyModel.Pose()
        b.tip.x = 0.05
        #expect(!m.changesPicture(from: a, to: b))
        b.tip.x = 0.15
        #expect(m.changesPicture(from: a, to: b))
        a.tip.x = 0.15
        #expect(!m.changesPicture(from: a, to: b))
    }

    @Test func whatMovesByItselfKeepsRedrawing() {
        let s = Stage(), m = s.m
        m.set(state: .thinking)
        s.redraws.count = 0
        s.run(60)
        #expect(s.redraws.count >= 60)  // the shimmer

        m.requestConfirm(id: "c1", summary: "Press Send", countdown: 60)
        s.redraws.count = 0
        s.run(60)
        #expect(m.confirm != nil && s.redraws.count >= 60)  // the countdown ring
        m.answerConfirm(false)
    }

    @Test func fadingInkIsDrawnEvenWhileTheCompanionIsHidden() {
        let s = Stage(), m = s.m
        m.visible = false
        m.draw(.init(shape: "rect", rect: CGRect(x: 0, y: 0, width: 10, height: 10), color: Theme.Palette.canopy, until: s.t + 2))
        s.redraws.count = 0
        s.run(60)
        #expect(s.redraws.count == 0)  // still at full strength: it fades over its last 0.8 s
        s.run(90)
        #expect(m.ink.isEmpty && s.redraws.count >= 40)
        s.redraws.count = 0
        s.run(60)
        #expect(s.redraws.count == 0)
    }

    /// A drawing that only stays on screen costs no redraws; it is drawn while
    /// it appears and while it fades, and then it goes.
    @Test func aDrawingRedrawsOnlyWhileItAppearsOrFades() throws {
        let store = DrawingStore()
        let redraws = Redraws(store)
        var item = DrawItem(spec: DrawSpec(shape: .box), place: DrawPlacement(rect: CGRect(x: 10, y: 10, width: 50, height: 20)), start: 100)
        item.until = 110
        try store.add(item)
        var t = 100.0
        func run(until end: Double) -> Int {
            redraws.count = 0
            while t < end {
                t += 1.0 / 60
                store.tick(t)
            }
            return redraws.count
        }
        #expect(run(until: 102) >= 5)  // it appears
        #expect(run(until: 109) == 0)
        #expect(store.now == t)  // clicks are still judged at the right time
        #expect(run(until: 112) >= 5 && store.items.isEmpty)  // it fades, then it is gone
        #expect(run(until: 113) == 0)
    }

    @Test func aBubbleTypesOnBlinksAndThenRests() {
        let s = Stage(), m = s.m
        var a = BuddyModel.Pose(), b = BuddyModel.Pose()
        m.say("Found it. One result.")
        let start = m.bubble?.start ?? 0
        a.time = start
        b.time = start + 0.1
        #expect(m.changesPicture(from: a, to: b))  // characters appear
        a.time = start + 1.5
        b.time = start + 1.6
        #expect(!m.changesPicture(from: a, to: b))  // all there, not fading yet
        m.transcript("open mail")
        a.time = 10.2
        b.time = 10.4
        #expect(!m.changesPicture(from: a, to: b))
        b.time = 10.6
        #expect(m.changesPicture(from: a, to: b))  // the caret blinked
        s.run(1)
        #expect(m.bubble != nil)
    }
}
