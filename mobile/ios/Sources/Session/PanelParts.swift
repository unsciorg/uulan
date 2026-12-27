import SwiftUI

// MARK: - The panel's look

enum PanelStyle {
    static let accent = Color(red: 0.20, green: 0.45, blue: 1.0)
    /// Blue on a dark, see-through ground: lighter, to be read.
    static let accentText = Color(red: 0.42, green: 0.65, blue: 1.0)
    static let danger = Color(red: 1.0, green: 0.42, blue: 0.40)
    static let secondary = Color.white.opacity(0.58)
    /// No blur behind: it would be drawn again for every frame of the stream.
    static let ground = Color(red: 0.07, green: 0.08, blue: 0.10).opacity(0.9)
    static let card = Color.white.opacity(0.11)
    static let rail = Color.black.opacity(0.55)
    static let rowHeight: CGFloat = 46
}

/// A page's title, with the way back to the page before (nil: there is none).
struct PanelHeader: View {
    let title: String
    let onBack: (() -> Void)?

    var body: some View {
        ZStack {
            Text(title)
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(.white)
                .accessibilityAddTraits(.isHeader)
            if let onBack {
                HStack {
                    Button(action: onBack) {
                        Image(systemName: "chevron.left")
                            .font(.system(size: 16, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(width: 48, height: 44)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("返回")
                    Spacer()
                }
            }
        }
        .frame(height: 44)
        .padding(.bottom, 4)
    }
}

/// Rows on one rounded card.
struct PanelCard<Content: View>: View {
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(spacing: 0) { content() }
            .frame(maxWidth: .infinity)
            .background(PanelStyle.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
    }
}

struct PanelHeading: View {
    let text: String

    var body: some View {
        Text(text)
            .font(.system(size: 13, weight: .medium))
            .foregroundStyle(PanelStyle.secondary)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.leading, 4)
            .padding(.top, 2)
            .accessibilityAddTraits(.isHeader)
    }
}

struct PanelNote: View {
    let text: String

    var body: some View {
        Text(text)
            .font(.system(size: 11.5))
            .foregroundStyle(PanelStyle.secondary)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct PanelToggle: View {
    let title: String
    var note: String?
    var enabled = true
    let isOn: Bool
    let onChange: () -> Void

    var body: some View {
        Toggle(isOn: Binding(get: { isOn }, set: { _ in onChange() })) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.system(size: 14))
                    .foregroundStyle(.white)
                if let note { PanelNote(text: note) }
            }
        }
        .toggleStyle(.switch)
        .tint(PanelStyle.accent)
        .disabled(!enabled)
        .opacity(enabled ? 1 : 0.45)
        .padding(.horizontal, 14)
        .padding(.vertical, 7)
        .frame(minHeight: PanelStyle.rowHeight)
    }
}

/// Goes on to a page (›) or, without `goesOn`, just does something.
struct PanelRow: View {
    let title: String
    var value: String?
    var goesOn = true
    var enabled = true
    var tint: Color = .white
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Text(title)
                    .font(.system(size: 14))
                    .foregroundStyle(tint)
                Spacer(minLength: 8)
                if let value {
                    Text(value)
                        .font(.system(size: 13).monospacedDigit())
                        .foregroundStyle(PanelStyle.secondary)
                        .lineLimit(1)
                }
                if goesOn {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Color.white.opacity(0.4))
                }
            }
            .padding(.horizontal, 14)
            .frame(minHeight: PanelStyle.rowHeight)
            .contentShape(Rectangle())
        }
        .buttonStyle(PanelPressStyle())
        .disabled(!enabled)
        .opacity(enabled ? 1 : 0.45)
    }
}

/// One of several, the chosen one with a filled mark.
struct PanelChoice: View {
    let title: String
    var detail: String?
    let chosen: Bool
    var enabled = true
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 10) {
                Image(systemName: chosen ? "largecircle.fill.circle" : "circle")
                    .font(.system(size: 17))
                    .foregroundStyle(chosen ? PanelStyle.accentText : Color.white.opacity(0.45))
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(.system(size: 14))
                        .foregroundStyle(.white)
                        .multilineTextAlignment(.leading)
                    if let detail {
                        Text(detail)
                            .font(.system(size: 11.5).monospacedDigit())
                            .foregroundStyle(PanelStyle.secondary)
                    }
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 6)
            .frame(minHeight: PanelStyle.rowHeight)
            .contentShape(Rectangle())
        }
        .buttonStyle(PanelPressStyle())
        .disabled(!enabled)
        .opacity(enabled ? 1 : 0.45)
        .accessibilityAddTraits(chosen ? .isSelected : [])
    }
}

/// A row of choices with the chosen one in blue.
struct PanelSegments<T: Hashable>: View {
    struct Option {
        let value: T
        let title: String
        var detail: String?
    }

    let options: [Option]
    let selection: T
    var enabled = true
    let onSelect: (T) -> Void

    var body: some View {
        HStack(spacing: 3) {
            ForEach(options, id: \.value) { o in
                let on = o.value == selection
                Button {
                    if !on { onSelect(o.value) }
                } label: {
                    VStack(spacing: 1) {
                        Text(o.title)
                            .font(.system(size: 13, weight: on ? .semibold : .regular).monospacedDigit())
                        if let detail = o.detail {
                            Text(detail)
                                .font(.system(size: 10).monospacedDigit())
                                .opacity(0.8)
                        }
                    }
                    .lineLimit(1)
                    .minimumScaleFactor(0.75)
                    .foregroundStyle(on ? .white : Color.white.opacity(0.75))
                    .frame(maxWidth: .infinity, minHeight: o.detail == nil ? 34 : 42)
                    .background(on ? PanelStyle.accent : .clear, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(on ? .isSelected : [])
            }
        }
        .padding(3)
        .background(Color.black.opacity(0.28), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .disabled(!enabled)
        .opacity(enabled ? 1 : 0.45)
    }
}

/// A slider that says its value; `onEnd` when the finger has left it.
struct PanelSlider: View {
    let title: String
    let value: Double
    let range: ClosedRange<Double>
    let step: Double
    let label: (Double) -> String
    let onEnd: (Double) -> Void

    @State private var live: Double?

    var body: some View {
        VStack(spacing: 4) {
            HStack {
                Text(title)
                    .font(.system(size: 14))
                    .foregroundStyle(.white)
                Spacer()
                Text(label(live ?? value))
                    .font(.system(size: 13).monospacedDigit())
                    .foregroundStyle(PanelStyle.accentText)
            }
            Slider(
                value: Binding(get: { live ?? value }, set: { live = $0 }),
                in: range,
                step: step
            ) { editing in
                guard !editing, let v = live else { return }
                live = nil
                if v != value { onEnd(v) }
            }
            .tint(PanelStyle.accent)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 9)
    }
}

/// A square at the top of the panel: one tap, done.
struct PanelTile: View {
    let symbol: String
    let title: String
    var active = false
    var tint: Color = .white
    var enabled = true
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            VStack(spacing: 6) {
                Image(systemName: symbol)
                    .font(.system(size: 19))
                    .frame(height: 22)
                Text(title)
                    .font(.system(size: 11))
                    .lineLimit(1)
            }
            .foregroundStyle(active ? .white : tint)
            .frame(width: 66, height: 64)
            .background(
                active ? PanelStyle.accent : PanelStyle.card,
                in: RoundedRectangle(cornerRadius: 14, style: .continuous)
            )
        }
        .buttonStyle(.plain)
        .disabled(!enabled)
        .opacity(enabled ? 1 : 0.45)
        .accessibilityAddTraits(active ? .isSelected : [])
    }
}

private struct PanelPressStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(Color.white.opacity(configuration.isPressed ? 0.1 : 0))
    }
}
