// The app's half of viso-home-widget on iOS: it writes what the widgets
// show into the app group and has WidgetKit draw them again, and runs the
// Live Activities, which only Swift reaches. Each call from Rust names a
// request, an operation and its JSON; the answer goes back through
// `viso_home_widget_answer` as a kind and JSON (see `src/wire.rs`).

import Foundation
import WidgetKit

#if canImport(ActivityKit)
import ActivityKit
#endif

@_silgen_name("viso_home_widget_answer")
func visoAnswer(_ request: UInt64, _ kind: Int32, _ text: UnsafePointer<CChar>)

private let ok: Int32 = 0
private let unsupported: Int32 = 1
private let denied: Int32 = 2
private let failed: Int32 = 3

private func answer(_ request: UInt64, _ kind: Int32, _ text: String) {
    text.withCString { visoAnswer(request, kind, $0) }
}

private func json(_ value: Any) -> String {
    guard let data = try? JSONSerialization.data(withJSONObject: value, options: [.fragmentsAllowed]),
        let text = String(data: data, encoding: .utf8)
    else { return "null" }
    return text
}

private let noGroup =
    "the app has no app group for its widgets: package it with Viso, which names one for viso-home-widget"

@_cdecl("viso_home_widget_call")
public func visoHomeWidgetCall(
    _ request: UInt64, _ op: UnsafePointer<CChar>, _ text: UnsafePointer<CChar>
) {
    let op = String(cString: op)
    let data = Data(String(cString: text).utf8)
    let args = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
    switch op {
    case "set": set(request, args)
    case "reload":
        if let kind = args["kind"] as? String {
            WidgetCenter.shared.reloadTimelines(ofKind: kind)
        } else {
            WidgetCenter.shared.reloadAllTimelines()
        }
        answer(request, ok, "null")
    case "placed":
        WidgetCenter.shared.getCurrentConfigurations { result in
            switch result {
            case .success(let widgets): answer(request, ok, json(widgets.map(\.kind)))
            case .failure(let error): answer(request, failed, "\(error)")
            }
        }
    case "pin": answer(request, unsupported, "")
    case "start", "update", "end", "running": activity(request, op, args)
    default: answer(request, failed, "no operation `\(op)`")
    }
}

/// Writes the timeline of `args["kind"]`: its pictures into the group's
/// directory (the kind's earlier ones removed), its entries into the
/// group's defaults; then has WidgetKit draw that kind again.
private func set(_ request: UInt64, _ args: [String: Any]) {
    guard let kind = args["kind"] as? String,
        let entries = args["entries"] as? [[String: Any]]
    else { return answer(request, failed, "a timeline without its kind or entries") }
    guard let defaults = VisoWidgetStore.defaults, let pictures = VisoWidgetStore.pictures else {
        return answer(request, failed, noGroup)
    }
    let files = FileManager.default
    do {
        try files.createDirectory(at: pictures, withIntermediateDirectories: true)
        let prefix = "\(kind)-"
        for old in try files.contentsOfDirectory(atPath: pictures.path) where old.hasPrefix(prefix) {
            try? files.removeItem(at: pictures.appendingPathComponent(old))
        }
        let stamp = UUID().uuidString
        var written: [VisoWidgetEntry] = []
        for (index, entry) in entries.enumerated() {
            var image: String?
            if let base64 = entry["image"] as? String {
                guard let png = Data(base64Encoded: base64) else {
                    return answer(request, failed, "a picture that is no base64")
                }
                let name = "\(prefix)\(stamp)-\(index).png"
                try png.write(to: pictures.appendingPathComponent(name), options: .atomic)
                image = name
            }
            written.append(
                VisoWidgetEntry(
                    at: (entry["at"] as? NSNumber)?.doubleValue ?? 0,
                    title: entry["title"] as? String,
                    value: entry["value"] as? String,
                    subtitle: entry["subtitle"] as? String,
                    image: image,
                    background: entry["background"] as? String,
                    foreground: entry["foreground"] as? String,
                    link: entry["link"] as? String))
        }
        defaults.set(try JSONEncoder().encode(written), forKey: VisoWidgetStore.key(kind))
    } catch {
        return answer(request, failed, "\(error)")
    }
    WidgetCenter.shared.reloadTimelines(ofKind: kind)
    answer(request, ok, "null")
}

private func activity(_ request: UInt64, _ op: String, _ args: [String: Any]) {
    #if canImport(ActivityKit)
    if #available(iOS 16.2, *) {
        Live.run(request, op, args)
        return
    }
    #endif
    answer(request, unsupported, "")
}

#if canImport(ActivityKit)
@available(iOS 16.2, *)
private enum Live {
    typealias State = VisoActivityAttributes.ContentState

    static func run(_ request: UInt64, _ op: String, _ args: [String: Any]) {
        switch op {
        case "start":
            guard ActivityAuthorizationInfo().areActivitiesEnabled else {
                return answer(request, denied, "")
            }
            guard let name = args["name"] as? String, let state = state(args["state"]) else {
                return answer(request, failed, "an activity without its name or state")
            }
            do {
                let started = try Activity.request(
                    attributes: VisoActivityAttributes(name: name),
                    content: ActivityContent(state: state, staleDate: nil))
                answer(request, ok, json(started.id))
            } catch {
                answer(request, failed, "\(error)")
            }
        case "update":
            guard let found = running(args["id"]), let state = state(args["state"]) else {
                return answer(request, failed, "no running activity `\(args["id"] ?? "")`")
            }
            Task {
                await found.update(ActivityContent(state: state, staleDate: nil))
                answer(request, ok, "null")
            }
        case "end":
            guard let found = running(args["id"]) else {
                return answer(request, failed, "no running activity `\(args["id"] ?? "")`")
            }
            let last = state(args["state"]).map { ActivityContent(state: $0, staleDate: nil) }
            let policy: ActivityUIDismissalPolicy
            switch args["dismissal"] as? String {
            case "immediately": policy = .immediate
            case "at":
                let at = (args["at"] as? NSNumber)?.doubleValue ?? 0
                policy = .after(Date(timeIntervalSince1970: at / 1000))
            default: policy = .default
            }
            Task {
                await found.end(last, dismissalPolicy: policy)
                answer(request, ok, "null")
            }
        case "running":
            let ids = Activity<VisoActivityAttributes>.activities
                .filter { $0.activityState == .active || $0.activityState == .stale }
                .map(\.id)
            answer(request, ok, json(ids))
        default:
            answer(request, failed, "no operation `\(op)`")
        }
    }

    static func running(_ id: Any?) -> Activity<VisoActivityAttributes>? {
        guard let id = id as? String else { return nil }
        return Activity<VisoActivityAttributes>.activities.first {
            $0.id == id && ($0.activityState == .active || $0.activityState == .stale)
        }
    }

    static func state(_ value: Any?) -> State? {
        guard let value = value as? [String: Any], let title = value["title"] as? String else {
            return nil
        }
        return State(
            title: title,
            value: value["value"] as? String,
            subtitle: value["subtitle"] as? String,
            progress: (value["progress"] as? NSNumber)?.doubleValue,
            ends: (value["ends"] as? NSNumber)?.doubleValue,
            tint: value["tint"] as? String,
            link: value["link"] as? String)
    }
}
#endif
