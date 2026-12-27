import PhotosUI
import SwiftUI
import UulanAppleCore

struct SettingsView: View {
    @ObservedObject var appState: AppState
    @State private var pickedPrivacyPhoto: PhotosPickerItem?
    @State private var hasPrivacyImage = MobileBridge.hasPrivacyImage()
    @State private var privacyImageMessage: String?

    private var settingsBinding: Binding<UulanConnectionSettings> {
        Binding(
            get: { appState.connectionSettings },
            set: { appState.connectionSettings = $0 }
        )
    }

    var body: some View {
        Form {
            Section {
                Picker("默认帧率", selection: settingsBinding.fps) {
                    ForEach(UulanConnectionSettings.fpsChoices, id: \.self) { f in
                        Text("\(f) fps").tag(f)
                    }
                }

                Picker("默认画质", selection: settingsBinding.quality) {
                    ForEach(UulanQuality.allCases) { q in
                        Text(q == .custom ? "自定义（\(appState.connectionSettings.customMbps) Mbit/s）" : q.label)
                            .tag(q)
                    }
                }

                if appState.connectionSettings.quality == .custom {
                    VStack(alignment: .leading) {
                        HStack {
                            Text("自定义码率")
                            Spacer()
                            Text("\(appState.connectionSettings.customMbps) Mbit/s")
                                .foregroundStyle(.secondary)
                                .monospacedDigit()
                        }
                        Slider(
                            value: Binding(
                                get: { Double(appState.connectionSettings.customMbps) },
                                set: {
                                    var s = appState.connectionSettings
                                    s.customMbps = Int($0.rounded())
                                    appState.connectionSettings = s
                                }
                            ),
                            in: 2...400,
                            step: 2
                        )
                    }
                }

                let hevcAvail = hevcDecodeSupported()
                let codecChoices = UulanCodecPref.allCases.filter { hevcAvail || $0 != .hevc }
                Picker("编码偏好", selection: settingsBinding.codec) {
                    ForEach(codecChoices) { c in
                        Text(c.label).tag(c)
                    }
                }
                if !hevcAvail {
                    HStack {
                        Text("HEVC (H.265)")
                            .foregroundStyle(.secondary)
                        Spacer()
                        Text("本机不支持硬解")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }

                Picker("视频传输", selection: settingsBinding.videoTransport) {
                    ForEach(UulanVideoTransport.allCases) { t in
                        Text(t.label).tag(t)
                    }
                }

                let allow444 = hevc444Supported() && appState.connectionSettings.codec != .h264
                if allow444 {
                    Toggle("4:4:4 清晰文字（办公/代码）", isOn: settingsBinding.chroma444)
                } else {
                    HStack {
                        Text("4:4:4 清晰文字（办公/代码）")
                            .foregroundStyle(.secondary)
                        Spacer()
                        Text(appState.connectionSettings.codec == .h264 ? "仅 H.265 支持" : "本机不支持")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }

                Picker("传输分辨率上限", selection: settingsBinding.maxResolution) {
                    ForEach(UulanResolution.allCases) { r in
                        Text(r.label).tag(r)
                    }
                }
            } header: {
                Text("画面与编码")
            } footer: {
                Text("画质只影响压缩程度（码率），不改变画面大小。传输分辨率默认按手机屏幕的大小，放大时自动更清楚；对方显卡编码太慢、帧率上不去时可以限制。自动编码会在 4K 及以上或启用 4:4:4 时优先使用 HEVC，其余低延迟场景使用 H.264。")
            }

            Section("功能与会话") {
                Toggle("传输系统声音", isOn: settingsBinding.audio)
                Toggle("剪贴板同步（文本与文件通知）", isOn: settingsBinding.clipboard)
                Toggle("光标画进视频", isOn: settingsBinding.cursorInVideo)
                Toggle("控制 Windows 时 ⌘ 与 Control 互换", isOn: settingsBinding.swapCtrlCmd)
                Toggle("默认显示性能统计", isOn: Binding(
                    get: { appState.showStats },
                    set: { appState.showStats = $0 }
                ))

                PhotosPicker(selection: $pickedPrivacyPhoto, matching: .images) {
                    HStack {
                        Text("隐私屏图片")
                            .foregroundStyle(.primary)
                        Spacer()
                        Text(hasPrivacyImage ? "已设置（更换）" : "默认黑屏（选图）")
                            .foregroundStyle(.secondary)
                    }
                }
                .onChange(of: pickedPrivacyPhoto) { item in
                    guard let item else { return }
                    pickedPrivacyPhoto = nil
                    Task {
                        guard let raw = try? await item.loadTransferable(type: Data.self),
                              let jpeg = SessionViewModel.encodePrivacyJPEG(raw)
                        else {
                            await MainActor.run { privacyImageMessage = "读取图片失败，请选择其他图片" }
                            return
                        }
                        let err = MobileBridge.setPrivacyImage(jpeg)
                        await MainActor.run {
                            if let err {
                                privacyImageMessage = err
                            } else {
                                hasPrivacyImage = true
                                privacyImageMessage = nil
                            }
                        }
                    }
                }

                if hasPrivacyImage {
                    Button("恢复隐私屏黑屏", role: .destructive) {
                        if let err = MobileBridge.setPrivacyImage(nil) {
                            privacyImageMessage = err
                        } else {
                            hasPrivacyImage = false
                            privacyImageMessage = nil
                        }
                    }
                }

                if let msg = privacyImageMessage {
                    Text(msg)
                        .font(.caption)
                        .foregroundStyle(.red)
                }
            }
            .onAppear {
                hasPrivacyImage = MobileBridge.hasPrivacyImage()
            }

            Section {
                Picker("默认操控模式", selection: $appState.mobilePrefs.defaultInputMode) {
                    ForEach(TouchInputMode.allCases) { mode in
                        Text(mode.label).tag(mode)
                    }
                }
                Text(appState.mobilePrefs.defaultInputMode.description)
                    .font(.caption)
                    .foregroundStyle(.secondary)

                VStack(alignment: .leading) {
                    HStack {
                        Text("指针速度")
                        Spacer()
                        Text(String(format: "%.2fx", appState.mobilePrefs.pointerSensitivity))
                            .foregroundStyle(.secondary)
                            .monospacedDigit()
                    }
                    Slider(value: $appState.mobilePrefs.pointerSensitivity, in: 0.25...2.5, step: 0.05)
                }

                Toggle("显示鼠标按键", isOn: $appState.mobilePrefs.showMouseButtons)

                Toggle("自然滚动方向", isOn: $appState.mobilePrefs.naturalScroll)
                Toggle("显示本地虚拟光标", isOn: $appState.mobilePrefs.showTouchCursor)
                Toggle("点击触觉反馈", isOn: $appState.mobilePrefs.hapticFeedback)
                Toggle("会话期间保持屏幕常亮", isOn: $appState.mobilePrefs.keepScreenAwake)
                Picker("自动隐藏工具栏", selection: $appState.mobilePrefs.toolbarHiding) {
                    ForEach(ToolbarHiding.allCases) { h in
                        Text(h.label).tag(h)
                    }
                }
            } header: {
                Text("移动端操控")
            }

            Section("外观") {
                Picker("主题外观", selection: Binding(
                    get: { appState.appearance },
                    set: { appState.appearance = $0 }
                )) {
                    ForEach(AppAppearance.allCases) { a in
                        Text(a.label).tag(a)
                    }
                }
            }
        }
        .navigationTitle("设置")
    }
}
