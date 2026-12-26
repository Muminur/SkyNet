import Foundation
import SkyNetCore

/// One WebSocket to the brain (`/v1/session`). Text frames are JSON
/// envelopes, binary frames are media. Callbacks arrive on the main queue;
/// call it from there too.
public final class BrainConnection: NSObject, URLSessionWebSocketDelegate {
    public let url: URL
    public var onEvent: ((Envelope) -> Void)?
    public var onMedia: ((MediaFrame) -> Void)?
    public var onOpen: (() -> Void)?
    public var onClose: ((String) -> Void)?
    /// Guards `_task` and `_isOpen`: URLSession's queue changes them, main reads them.
    private let lock = NSLock()
    private var _task: URLSessionWebSocketTask?
    private var _isOpen = false
    private var task: URLSessionWebSocketTask? { lock.withLock { _task } }
    public var isOpen: Bool { lock.withLock { _isOpen } }
    /// It keeps its delegate (this object) alive until it is invalidated.
    private var session: URLSession?
    public private(set) var sentFrames = 0
    public private(set) var sentEvents = 0

    public init(url: URL) { self.url = url }

    public func connect() {
        let s = session ?? URLSession(configuration: .ephemeral, delegate: self, delegateQueue: nil)
        session = s
        let t = s.webSocketTask(with: url)
        t.maximumMessageSize = 16 << 20
        lock.withLock { _task = t }
        t.resume()
        receive()
    }

    /// Closes it for good, without `onClose`.
    public func close() {
        let t = lock.withLock { () -> URLSessionWebSocketTask? in
            defer {
                _task = nil
                _isOpen = false
            }
            return _task
        }
        t?.cancel(with: .normalClosure, reason: nil)
        session?.finishTasksAndInvalidate()  // after the goodbye is sent
        session = nil
    }

    /// Tests read outgoing events here (no socket needed).
    var sentTap: ((Envelope) -> Void)?

    public func send(_ env: Envelope) {
        guard let text = try? env.encoded() else { return }
        sentEvents += 1
        sentTap?(env)
        task?.send(.string(text)) { [weak self] err in
            if let err { self?.closed("send failed: \(err.localizedDescription)") }
        }
    }

    public func send(media: MediaFrame) {
        sentFrames += 1
        task?.send(.data(media.encoded())) { [weak self] err in
            if let err { self?.closed("send failed: \(err.localizedDescription)") }
        }
    }

    func receive() {
        task?.receive { [weak self] result in
            guard let self else { return }
            switch result {
            case .failure(let e):
                self.closed(e.localizedDescription)
            case .success(let msg):
                if case .string(let s) = msg, let env = try? Envelope.decode(s) {
                    DispatchQueue.main.async { self.onEvent?(env) }
                } else if case .data(let d) = msg, let m = try? MediaFrame.decode(d) {
                    DispatchQueue.main.async { self.onMedia?(m) }
                }
                self.receive()
            }
        }
    }

    func closed(_ why: String) {
        let lost = lock.withLock { () -> URLSessionWebSocketTask? in
            defer {
                _task = nil
                _isOpen = false
            }
            return _task
        }
        guard let lost else { return }
        lost.cancel()  // else `close` would wait for it before it lets go of this object
        DispatchQueue.main.async { self.onClose?(why) }
    }

    public func urlSession(_ session: URLSession, webSocketTask: URLSessionWebSocketTask, didOpenWithProtocol protocol: String?) {
        let ours = lock.withLock { () -> Bool in
            guard _task === webSocketTask else { return false }  // closed meanwhile
            _isOpen = true
            return true
        }
        guard ours else { return }
        DispatchQueue.main.async { self.onOpen?() }
    }

    public func urlSession(_ session: URLSession, webSocketTask: URLSessionWebSocketTask,
                           didCloseWith closeCode: URLSessionWebSocketTask.CloseCode, reason: Data?)
    {
        let r = reason.map { String(decoding: $0, as: UTF8.self) } ?? ""
        closed("closed (\(closeCode.rawValue))\(r.isEmpty ? "" : ": " + r)")
    }
}
