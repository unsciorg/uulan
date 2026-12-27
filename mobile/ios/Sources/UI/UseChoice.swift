import SwiftUI

/// What this device is to be for a computer, asked before connecting. Drawn, not told: this device
/// is the blue one; worked by hand here, or beside the computer that keeps the keyboard.
struct UseChoice: View {
    @Binding var asScreen: Bool
    /// Why it can't be a second screen of that computer now, or nil.
    let unavailable: String?

    private let labels = MobileBridge.secondScreenLabels

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 12) {
                tile(labels.control, screen: false) {
                    device(width: 74) { Image(systemName: "hand.tap") }
                }
                tile(labels.screen, screen: true) {
                    HStack(spacing: 3) {
                        Image(systemName: "keyboard")
                            .frame(width: 58, height: 42)
                            .foregroundStyle(.secondary)
                            .background(Color(.tertiarySystemFill), in: RoundedRectangle(cornerRadius: 6))
                            .overlay(RoundedRectangle(cornerRadius: 6).stroke(Color.secondary.opacity(0.6), lineWidth: 1))
                        device(width: 50) { Image(systemName: "cursorarrow") }
                    }
                }
                .disabled(unavailable != nil)
                .opacity(unavailable == nil ? 1 : 0.45)
            }
            if let unavailable {
                Text(unavailable)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    private func device(width: CGFloat, @ViewBuilder _ inside: () -> some View) -> some View {
        inside()
            .font(.system(size: 17))
            .foregroundStyle(Color.accentColor)
            .frame(width: width, height: 42)
            .background(Color.accentColor.opacity(0.16), in: RoundedRectangle(cornerRadius: 6))
            .overlay(RoundedRectangle(cornerRadius: 6).stroke(Color.accentColor, lineWidth: 1.2))
    }

    private func tile(_ label: String, screen: Bool, @ViewBuilder _ picture: () -> some View) -> some View {
        let selected = asScreen == screen
        // (The list cuts the row's own corners off.)
        let shape = RoundedRectangle(cornerRadius: 26, style: .continuous)
        return Button { asScreen = screen } label: {
            VStack(spacing: 10) {
                picture().frame(height: 46)
                Text(label)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(selected ? Color.accentColor : .primary)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 14)
            .background(selected ? Color.accentColor.opacity(0.10) : Color(.secondarySystemGroupedBackground), in: shape)
            .overlay(shape.strokeBorder(selected ? Color.accentColor : .clear, lineWidth: 2))
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}
