import UniformTypeIdentifiers
import UserNotifications

/// Attaches the picture a push names to its notification: the payload's
/// `image`, or FCM's `fcm_options.image`, an `https` URL. The system runs it
/// on a push whose `aps` has `mutable-content: 1`, and shows the notification
/// as it was when the picture cannot be had in the time it allows.
final class NotificationService: UNNotificationServiceExtension, @unchecked Sendable {
    private let lock = NSLock()
    private var handler: ((UNNotificationContent) -> Void)?
    private var content: UNMutableNotificationContent?
    private var download: URLSessionDownloadTask?

    override func didReceive(
        _ request: UNNotificationRequest,
        withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void
    ) {
        guard let content = request.content.mutableCopy() as? UNMutableNotificationContent
        else {
            contentHandler(request.content)
            return
        }
        lock.withLock {
            handler = contentHandler
            self.content = content
        }
        guard let url = Self.picture(in: content.userInfo) else {
            finish()
            return
        }
        let download = URLSession.shared.downloadTask(with: url) { file, response, _ in
            if let file, let attachment = Self.attachment(file, from: url, response: response) {
                self.lock.withLock { self.content?.attachments = [attachment] }
            }
            self.finish()
        }
        lock.withLock { self.download = download }
        download.resume()
    }

    override func serviceExtensionTimeWillExpire() {
        lock.withLock { download }?.cancel()
        finish()
    }

    /// Hands the system the notification as it is now, once.
    private func finish() {
        let (handler, content) = lock.withLock {
            defer { self.handler = nil }
            return (self.handler, self.content)
        }
        if let handler, let content {
            handler(content)
        }
    }

    /// The picture's URL the payload `info` names, if it names one.
    private static func picture(in info: [AnyHashable: Any]) -> URL? {
        let named = info["image"] as? String
            ?? (info["fcm_options"] as? [String: Any])?["image"] as? String
        guard let named, let url = URL(string: named), url.scheme?.lowercased() == "https"
        else {
            return nil
        }
        return url
    }

    /// The downloaded `file` as an attachment, moved to where the system
    /// reads it, named with its type's extension: the server's, else the
    /// URL's.
    private static func attachment(
        _ file: URL, from url: URL, response: URLResponse?
    ) -> UNNotificationAttachment? {
        if let http = response as? HTTPURLResponse, !(200..<300).contains(http.statusCode) {
            return nil
        }
        let type = [
            response?.mimeType.flatMap { UTType(mimeType: $0) },
            UTType(filenameExtension: url.pathExtension),
        ].lazy.compactMap { $0 }.first { $0.conforms(to: .image) }
        guard let type, let suffix = type.preferredFilenameExtension else {
            return nil
        }
        let kept = FileManager.default.temporaryDirectory
            .appendingPathComponent(UUID().uuidString)
            .appendingPathExtension(suffix)
        do {
            try FileManager.default.moveItem(at: file, to: kept)
            return try UNNotificationAttachment(
                identifier: "image", url: kept,
                options: [UNNotificationAttachmentOptionsTypeHintKey: type.identifier])
        } catch {
            try? FileManager.default.removeItem(at: kept)
            return nil
        }
    }
}
