import AppKit

/// Tells when the person leaves this Mac: it sleeps, its screens turn off,
/// another user takes over, or it is locked. Every such notification is
/// passed on, in any order and as often as it comes. There is no "already
/// away" here on purpose: one lost "unlocked" would silence all that follow.
/// Nobody is told about coming back, as nothing may turn on by itself then.
public final class AwayWatch: NSObject {
    static let workspaceNames: [Notification.Name] = [
        NSWorkspace.willSleepNotification,
        NSWorkspace.screensDidSleepNotification,
        NSWorkspace.sessionDidResignActiveNotification,
    ]
    /// Not documented by Apple, so never the only signal: on a Mac that does
    /// not send it, a lock counts once the screens turn off or it sleeps.
    static let locked = Notification.Name("com.apple.screenIsLocked")

    private let workspace: NotificationCenter
    private let distributed: NotificationCenter
    private let told: () -> Void

    /// `told` runs on the main thread, before the Mac goes on to sleep.
    public init(workspace: NotificationCenter, distributed: NotificationCenter, told: @escaping () -> Void) {
        self.workspace = workspace
        self.distributed = distributed
        self.told = told
        super.init()
        for name in Self.workspaceNames {
            workspace.addObserver(self, selector: #selector(away(_:)), name: name, object: nil)
        }
        if let d = distributed as? DistributedNotificationCenter {
            // AppKit holds these back while the app is not the active one,
            // which a menu-bar app hardly ever is.
            d.addObserver(self, selector: #selector(away(_:)), name: Self.locked, object: nil, suspensionBehavior: .deliverImmediately)
        } else {
            distributed.addObserver(self, selector: #selector(away(_:)), name: Self.locked, object: nil)
        }
    }

    deinit {
        workspace.removeObserver(self)
        distributed.removeObserver(self)
    }

    @objc private func away(_ n: Notification) {
        if Thread.isMainThread { told() } else { DispatchQueue.main.async(execute: told) }
    }
}
