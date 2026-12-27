import SwiftUI
import UulanAppleCore

enum KeyboardTab {
    /// The phone's own keyboard.
    case ime
    /// Shortcuts and the keys a phone keyboard doesn't have.
    case shortcuts
}

// MARK: - Keyboard Dock

/// The keyboard: a bar over the full width with two tabs, 输入法 and 快捷键, on top of whichever one is
/// open. The modifier keys stay down until the next key.
struct KeyboardDock: View {
    @ObservedObject var viewModel: SessionViewModel
    /// A phone held upright: the keys get a row of their own under the tabs.
    let upright: Bool
    /// Height of the 快捷键 page below the bar.
    let shortcutsHeight: CGFloat
    /// Side insets of the screen (rounded corners, camera).
    let leading: CGFloat
    let trailing: CGFloat

    @State private var combos: [UulanRemoteCombo] = []

    private struct Key: Hashable {
        let label: String
        let code: UInt16
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                tabs
                if upright {
                    Spacer(minLength: 0)
                } else {
                    keyStrip
                }
                closeButton
            }
            .frame(height: 44)
            .padding(.leading, max(leading, 12))
            .padding(.trailing, max(trailing, 8))
            if upright {
                keyStrip
                    .frame(height: 42)
                    .padding(.horizontal, 12)
            }
            if viewModel.keyboardTab == .shortcuts {
                shortcuts
                    .frame(height: shortcutsHeight)
                    .padding(.leading, max(leading, 12))
                    .padding(.trailing, max(trailing, 12))
            }
        }
        .background(PanelStyle.ground)
        .environment(\.colorScheme, .dark)
        .onAppear { combos = MobileBridge.combos(hostOS: viewModel.info.hostOS) }
    }

    private var tabs: some View {
        HStack(spacing: 18) {
            tab("输入法", .ime)
            tab("快捷键", .shortcuts)
        }
    }

    private func tab(_ title: String, _ t: KeyboardTab) -> some View {
        let on = viewModel.keyboardTab == t
        return Button {
            viewModel.keyboardTab = t
        } label: {
            Text(title)
                .font(.system(size: 14, weight: on ? .semibold : .regular))
                .foregroundStyle(on ? .white : PanelStyle.secondary)
                .frame(height: 44)
                .overlay(alignment: .bottom) {
                    Capsule()
                        .fill(on ? PanelStyle.accent : .clear)
                        .frame(width: 24, height: 3)
                        .padding(.bottom, 4)
                }
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(on ? .isSelected : [])
    }

    private var closeButton: some View {
        Button {
            viewModel.releaseStickyModifiers()
            viewModel.showKeyboard = false
        } label: {
            Image(systemName: "keyboard.chevron.compact.down")
                .font(.system(size: 16))
                .foregroundStyle(.white)
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("收起键盘")
    }

    // MARK: Keys

    private var modifiers: [Key] {
        viewModel.info.hostOS == P.osWindows
            ? [
                Key(label: "Ctrl", code: UulanScancode.lCtrl), Key(label: "Alt", code: UulanScancode.lAlt),
                Key(label: "Shift", code: UulanScancode.lShift), Key(label: "Win", code: UulanScancode.lWin),
            ]
            : [
                Key(label: "⌘", code: UulanScancode.lWin), Key(label: "⌥", code: UulanScancode.lAlt),
                Key(label: "⌃", code: UulanScancode.lCtrl), Key(label: "⇧", code: UulanScancode.lShift),
            ]
    }

    private static let stripKeys = [
        Key(label: "Esc", code: UulanScancode.esc), Key(label: "Tab", code: UulanScancode.tab),
        Key(label: "↑", code: UulanScancode.up), Key(label: "↓", code: UulanScancode.down),
        Key(label: "←", code: UulanScancode.left), Key(label: "→", code: UulanScancode.right),
        Key(label: "Del", code: UulanScancode.delete),
    ]

    private static let moreKeys = [
        Key(label: "Enter", code: UulanScancode.enter), Key(label: "⌫", code: UulanScancode.backspace),
        Key(label: "Home", code: UulanScancode.home), Key(label: "End", code: UulanScancode.end),
        Key(label: "PgUp", code: UulanScancode.pageUp), Key(label: "PgDn", code: UulanScancode.pageDown),
        Key(label: "F1", code: UulanScancode.f1), Key(label: "F2", code: UulanScancode.f2),
        Key(label: "F3", code: UulanScancode.f3), Key(label: "F4", code: UulanScancode.f4),
        Key(label: "F5", code: UulanScancode.f5), Key(label: "F6", code: UulanScancode.f6),
        Key(label: "F7", code: UulanScancode.f7), Key(label: "F8", code: UulanScancode.f8),
        Key(label: "F9", code: UulanScancode.f9), Key(label: "F10", code: UulanScancode.f10),
        Key(label: "F11", code: UulanScancode.f11), Key(label: "F12", code: UulanScancode.f12),
    ]

    private var keyStrip: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(modifiers, id: \.self) { k in
                    keyCap(k.label, down: viewModel.stickyModifiers.contains(k.code)) {
                        viewModel.toggleStickyModifier(k.code)
                    }
                }
                Rectangle()
                    .fill(Color.white.opacity(0.2))
                    .frame(width: 1, height: 18)
                ForEach(Self.stripKeys, id: \.self) { k in
                    keyCap(k.label) { viewModel.sendSpecialKey(k.code) }
                }
            }
        }
    }

    private func keyCap(_ label: String, down: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(label)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(.white)
                .padding(.horizontal, 8)
                .frame(minWidth: 40, minHeight: 34)
                .background(down ? PanelStyle.accent : PanelStyle.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .contentShape(Rectangle())
        }
        .buttonStyle(KeyPressStyle())
        .accessibilityAddTraits(down ? .isSelected : [])
    }

    private var shortcuts: some View {
        ScrollView(showsIndicators: false) {
            VStack(alignment: .leading, spacing: 10) {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 132), spacing: 8)], spacing: 8) {
                    ForEach(combos) { c in
                        Button { viewModel.sendCombo(c) } label: {
                            VStack(spacing: 2) {
                                Text(c.label)
                                    .font(.system(size: 13))
                                    .foregroundStyle(.white)
                                Text(c.keys)
                                    .font(.system(size: 11))
                                    .foregroundStyle(PanelStyle.secondary)
                            }
                            .lineLimit(1)
                            .minimumScaleFactor(0.8)
                            .frame(maxWidth: .infinity, minHeight: 46)
                            .padding(.horizontal, 6)
                            .background(PanelStyle.card, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        }
                        .buttonStyle(KeyPressStyle())
                    }
                }
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 52), spacing: 6)], spacing: 6) {
                    ForEach(Self.moreKeys, id: \.self) { k in
                        Button { viewModel.sendSpecialKey(k.code) } label: {
                            Text(k.label)
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(.white)
                                .lineLimit(1)
                                .minimumScaleFactor(0.8)
                                .frame(maxWidth: .infinity, minHeight: 36)
                                .background(PanelStyle.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                        .buttonStyle(KeyPressStyle())
                    }
                }
            }
            .padding(.vertical, 8)
        }
    }
}

private struct KeyPressStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .opacity(configuration.isPressed ? 0.55 : 1)
    }
}
