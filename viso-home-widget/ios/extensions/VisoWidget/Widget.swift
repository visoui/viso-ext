// viso-home-widget's widget extension: the app's widget, drawing what the
// app wrote for the kind `viso`, and the views of its Live Activities.

import ActivityKit
import SwiftUI
import WidgetKit

@main
struct VisoWidgets: WidgetBundle {
    var body: some Widget {
        VisoWidget()
        VisoActivityWidget()
    }
}

/// The app's Info.plist: the extension sits in its `PlugIns/`.
private let app: [String: Any] = {
    let url = Bundle.main.bundleURL.deletingLastPathComponent().deletingLastPathComponent()
    return Bundle(url: url)?.infoDictionary ?? [:]
}()

private let appName =
    app["CFBundleDisplayName"] as? String ?? app["CFBundleName"] as? String ?? "Widget"

private func color(_ hex: String?) -> Color? {
    visoRGBA(hex).map { Color(.sRGB, red: $0.0, green: $0.1, blue: $0.2, opacity: $0.3) }
}

private func url(_ link: String?) -> URL? {
    link.flatMap(URL.init(string:))
}

// MARK: - The widget

struct VisoEntry: TimelineEntry {
    let date: Date
    let entry: VisoWidgetEntry?
}

struct VisoProvider: TimelineProvider {
    static let kind = "viso"

    func placeholder(in context: Context) -> VisoEntry {
        VisoEntry(date: Date(), entry: nil)
    }

    func getSnapshot(in context: Context, completion: @escaping (VisoEntry) -> Void) {
        completion(entries().first ?? placeholder(in: context))
    }

    func getTimeline(in context: Context, completion: @escaping (Timeline<VisoEntry>) -> Void) {
        completion(Timeline(entries: entries(), policy: .never))
    }

    /// The entry in effect now, dated now, then each one after it.
    private func entries() -> [VisoEntry] {
        let now = Date()
        let all = VisoWidgetStore.entries(Self.kind).map {
            VisoEntry(date: Date(timeIntervalSince1970: $0.at / 1000), entry: $0)
        }
        let current = all.last { $0.date <= now }?.entry
        return [VisoEntry(date: now, entry: current)] + all.filter { $0.date > now }
    }
}

struct VisoWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: VisoProvider.kind, provider: VisoProvider()) { entry in
            VisoWidgetView(entry: entry.entry)
        }
        .configurationDisplayName(appName)
        .description(app["VisoWidgetDescription"] as? String ?? "")
        .supportedFamilies([
            .systemSmall, .systemMedium, .systemLarge,
            .accessoryInline, .accessoryCircular, .accessoryRectangular,
        ])
    }
}

struct VisoWidgetView: View {
    @Environment(\.widgetFamily) private var family
    let entry: VisoWidgetEntry?

    private var title: String? { entry?.title }
    private var value: String? { entry?.value }
    private var subtitle: String? { entry?.subtitle }
    private var empty: Bool { title == nil && value == nil && subtitle == nil }

    var body: some View {
        content
            .widgetURL(url(entry?.link))
            .modifier(Backdrop(entry: entry, padded: !family.isAccessory))
    }

    @ViewBuilder private var content: some View {
        switch family {
        case .accessoryInline:
            Text([title, value].compactMap { $0 }.joined(separator: " ").nonEmpty ?? appName)
        case .accessoryCircular:
            VStack(spacing: 0) {
                if let title { Text(title).font(.caption2).lineLimit(1) }
                Text(value ?? subtitle ?? "–").font(.headline).minimumScaleFactor(0.5).lineLimit(1)
            }
        case .accessoryRectangular:
            VStack(alignment: .leading, spacing: 0) {
                Text(title ?? appName).font(.headline).lineLimit(1)
                if let value { Text(value).font(.body.bold()).lineLimit(1) }
                if let subtitle { Text(subtitle).font(.caption).lineLimit(1) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        default:
            system
        }
    }

    private var system: some View {
        VStack(alignment: .leading, spacing: 2) {
            Spacer(minLength: 0)
            if empty && entry?.image == nil {
                Text(appName).font(.headline).foregroundStyle(.secondary)
            }
            if let title {
                Text(title).font(.caption.weight(.semibold)).opacity(0.85).lineLimit(1)
            }
            if let value {
                Text(value)
                    .font(.system(size: family == .systemSmall ? 34 : 44, weight: .bold, design: .rounded))
                    .minimumScaleFactor(0.4)
                    .lineLimit(1)
            }
            if let subtitle {
                Text(subtitle).font(.caption).opacity(0.85).lineLimit(2)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomLeading)
        .foregroundStyle(color(entry?.foreground) ?? .primary)
    }
}

/// The widget's color and picture, as the system's container background
/// (iOS 17, which pads the content itself and can leave the background
/// out) or behind padded content before it.
private struct Backdrop: ViewModifier {
    let entry: VisoWidgetEntry?
    let padded: Bool

    private var picture: UIImage? {
        guard let name = entry?.image,
            let file = VisoWidgetStore.pictures?.appendingPathComponent(name)
        else { return nil }
        return UIImage(contentsOfFile: file.path)
    }

    private var backdrop: some View {
        ZStack {
            if let background = color(entry?.background) {
                background
            } else {
                Color(.systemBackground)
            }
            if let picture {
                Image(uiImage: picture).resizable().scaledToFill()
            }
        }
    }

    func body(content: Content) -> some View {
        if #available(iOS 17, *) {
            content.containerBackground(for: .widget) { backdrop }
        } else if padded {
            content.padding().background(backdrop)
        } else {
            content
        }
    }
}

private extension WidgetFamily {
    var isAccessory: Bool {
        self == .accessoryInline || self == .accessoryCircular || self == .accessoryRectangular
    }
}

private extension String {
    var nonEmpty: String? { isEmpty ? nil : self }
}

// MARK: - Live Activities

struct VisoActivityWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: VisoActivityAttributes.self) { context in
            VisoActivityView(name: context.attributes.name, state: context.state)
                .padding()
                .widgetURL(url(context.state.link))
        } dynamicIsland: { context in
            let state = context.state
            return DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    Text(state.title).font(.headline).lineLimit(1)
                }
                DynamicIslandExpandedRegion(.trailing) {
                    VisoActivityValue(state: state).font(.title3.bold())
                }
                DynamicIslandExpandedRegion(.bottom) {
                    VStack(alignment: .leading, spacing: 6) {
                        if let subtitle = state.subtitle {
                            Text(subtitle).font(.subheadline).lineLimit(2)
                        }
                        if let progress = state.progress {
                            ProgressView(value: progress)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            } compactLeading: {
                if let progress = state.progress {
                    Gauge(value: progress) { EmptyView() }
                        .gaugeStyle(.accessoryCircularCapacity)
                        .scaleEffect(0.6)
                } else {
                    Text(state.title).font(.caption.bold()).lineLimit(1).frame(maxWidth: 64)
                }
            } compactTrailing: {
                VisoActivityValue(state: state)
                    .font(.caption.bold())
                    .frame(maxWidth: 56)
            } minimal: {
                if let progress = state.progress {
                    Gauge(value: progress) { EmptyView() }
                        .gaugeStyle(.accessoryCircularCapacity)
                        .scaleEffect(0.6)
                } else {
                    VisoActivityValue(state: state).font(.caption2.bold())
                }
            }
            .widgetURL(url(state.link))
            .keylineTint(color(state.tint))
        }
    }
}

/// What an activity shows large: a clock counting down to its end, else
/// its value.
struct VisoActivityValue: View {
    let state: VisoActivityAttributes.ContentState

    var body: some View {
        Group {
            if let ends = state.ends {
                let end = Date(timeIntervalSince1970: ends / 1000)
                Text(timerInterval: min(Date(), end)...end, countsDown: true)
                    .monospacedDigit()
                    .multilineTextAlignment(.trailing)
            } else if let value = state.value {
                Text(value).lineLimit(1).minimumScaleFactor(0.5)
            }
        }
        .foregroundStyle(color(state.tint) ?? .primary)
    }
}

/// An activity on the Lock Screen: its name, title and line, its value,
/// and its bar.
struct VisoActivityView: View {
    let name: String
    let state: VisoActivityAttributes.ContentState

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(name).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                    Text(state.title).font(.headline).lineLimit(1)
                    if let subtitle = state.subtitle {
                        Text(subtitle).font(.subheadline).foregroundStyle(.secondary).lineLimit(2)
                    }
                }
                Spacer(minLength: 8)
                VisoActivityValue(state: state).font(.title2.bold())
            }
            if let progress = state.progress {
                ProgressView(value: progress).tint(color(state.tint))
            }
        }
    }
}
