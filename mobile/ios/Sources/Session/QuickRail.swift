import SwiftUI
import UulanAppleCore

// MARK: - Quick Rail

/// The four things done most, always at hand: a see-through strip along the right edge, or along the
/// bottom of a phone held upright. 操作 opens the panel beside it (SessionPanel).
struct QuickRail: View {
    @ObservedObject var viewModel: SessionViewModel
    /// Along the bottom instead of the right.
    let horizontal: Bool
    /// Any of it was used (a rail that hides itself stays a while longer).
    let onUse: () -> Void

    @State private var swiped = false

    static let sideWidth: CGFloat = 76
    static let bottomHeight: CGFloat = 60

    private var displays: [RemoteDisplay] { viewModel.info.displays }

    var body: some View {
        let layout = horizontal ? AnyLayout(HStackLayout(spacing: 0)) : AnyLayout(VStackLayout(spacing: 0))
        layout {
            button("slider.horizontal.3", "操作", active: viewModel.showControlPanel) {
                viewModel.triggerLightHaptic()
                viewModel.showControlPanel.toggle()
            }
            button("keyboard", "键盘", enabled: !viewModel.viewOnly) {
                viewModel.triggerLightHaptic()
                viewModel.showControlPanel = false
                viewModel.keyboardTab = .ime
                viewModel.showKeyboard = true
            }
            button("menubar.dock.rectangle", "显示桌面", enabled: !viewModel.viewOnly) {
                viewModel.sendShowDesktop()
            }
            button("rectangle.3.group", "展示所有窗口", enabled: !viewModel.viewOnly) {
                viewModel.sendShowAllWindows()
            }
        }
        .overlay(alignment: horizontal ? .top : .leading) { displayDots }
        .contentShape(Rectangle())
        .simultaneousGesture(displaySwipe)
        .environment(\.colorScheme, .dark)
    }

    private func button(
        _ symbol: String,
        _ label: String,
        active: Bool = false,
        enabled: Bool = true,
        action: @escaping () -> Void
    ) -> some View {
        RailButton(symbol: symbol, label: label, horizontal: horizontal, active: active, enabled: enabled) {
            guard !swiped else { return }
            onUse()
            action()
        }
    }

    /// Which of the host's displays is on, when it has several; a swipe along the rail goes to the next.
    @ViewBuilder private var displayDots: some View {
        if displays.count > 1 {
            let layout = horizontal ? AnyLayout(HStackLayout(spacing: 5)) : AnyLayout(VStackLayout(spacing: 5))
            layout {
                ForEach(displays) { d in
                    let on = d.id == viewModel.info.displayId
                    Circle()
                        .fill(Color.white.opacity(on ? 0.95 : 0.35))
                        .frame(width: 5, height: 5)
                }
            }
            .padding(5)
            .allowsHitTesting(false)
            .accessibilityHidden(true)
        }
    }

    private var displaySwipe: some Gesture {
        DragGesture(minimumDistance: 14)
            .onChanged { v in
                guard displays.count > 1, !swiped else { return }
                let along = horizontal ? v.translation.width : v.translation.height
                if abs(along) >= 48 {
                    swiped = true
                    onUse()
                    viewModel.switchDisplayBySwipe(deltaY: along)
                }
            }
            .onEnded { _ in
                DispatchQueue.main.async { swiped = false }
            }
    }
}

struct RailButton: View {
    let symbol: String
    let label: String
    let horizontal: Bool
    var active = false
    var enabled = true
    var tint: Color = .white
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            VStack(spacing: 6) {
                Image(systemName: symbol)
                    .font(.system(size: horizontal ? 18 : 21))
                    .frame(height: 24)
                Text(label)
                    .font(.system(size: 11))
                    .lineLimit(1)
                    .minimumScaleFactor(0.8)
            }
            .foregroundStyle(active ? PanelStyle.accentText : tint.opacity(enabled ? 0.92 : 0.35))
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .contentShape(Rectangle())
        }
        .buttonStyle(RailButtonStyle())
        .disabled(!enabled)
        .accessibilityAddTraits(active ? .isSelected : [])
    }
}

private struct RailButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(Color.white.opacity(configuration.isPressed ? 0.16 : 0))
    }
}

/// The rail put away: a small see-through tab on its edge.
struct QuickRailHandle: View {
    let horizontal: Bool
    let onExpand: () -> Void

    var body: some View {
        Button(action: onExpand) {
            Image(systemName: horizontal ? "chevron.up" : "chevron.left")
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(Color.white.opacity(0.9))
                .frame(width: horizontal ? 76 : 22, height: horizontal ? 22 : 76)
                .background(Color(white: 0.35).opacity(0.6), in: RoundedRectangle(cornerRadius: 10))
                .padding(horizontal ? .top : .leading, 18)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("展开工具栏")
    }
}
