//! The main window: a title bar, a navigation panel, five pages (设备 / 副屏 / 本机 / 设置 / 关于) and a
//! status bar. Styled after Zed (One Light / One Dark, see theme.rs): quiet surfaces, thin
//! borders, settings as rows in bordered groups.

mod screen;

use crate::state::*;
use crate::theme;
use std::sync::Arc;
use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Icon, IndexPath, Sizable as _, Theme, TitleBar};
use gpui_kit::prelude::*;
use gpui_kit::*;
use uulan_core::config::{Appearance, CodecPref, Quality, Resolution, SavedHost, VideoTransport, FPS_CHOICES};
use uulan_core::discovery::Found;
use uulan_core::keymap::{KeyMap, ModKey};
use uulan_core::proto::{DisplayInfo, OS_MAC, OS_WINDOWS};

type Choices = Vec<SharedString>;

const WINDOW_SIZE: (f32, f32) = (980., 700.);
const SIDEBAR_W: f32 = 184.;
const LABEL_W: f32 = 76.;

/// Kept for the preview tool: the themes now come from theme.rs.
pub fn apply_theme(cx: &mut App) {
    theme::init(cx);
    theme::apply(Appearance::System, cx);
}

pub fn open_main_window(state: &Entity<AppState>, cx: &mut App) {
    // Already open: bring it to the front.
    #[cfg(target_os = "macos")]
    {
        // An app in the menu bar only (Accessory) gets its Dock icon back with the window.
        cx.set_activation_policy(ActivationPolicy::Regular);
        cx.activate(true);
    }
    for w in cx.windows() {
        if let Some(h) = w.downcast::<gpui_kit::base::Root>() {
            let _ = h.update(cx, |_, window, _| window.activate_window());
            return;
        }
    }
    let bounds = Bounds::centered(None, size(px(WINDOW_SIZE.0), px(WINDOW_SIZE.1)), cx);
    let mut titlebar = TitleBar::title_bar_options();
    titlebar.title = Some("uulan 远程桌面".into());
    let base = TitleBar::window_options();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(titlebar),
        window_min_size: Some(size(px(820.), px(560.))),
        ..base
    };
    let state = state.clone();
    let opened = gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| MainView::new(state, window, cx)));
    if let Err(e) = opened {
        eprintln!("main window: {e:#}");
    }
}

pub struct MainView {
    state: Entity<AppState>,
    addr: Entity<InputState>,
    password: Entity<InputState>,
    custom_mbps: Entity<InputState>,
    resolution: Entity<SelectState<Choices>>,
    codec: Entity<SelectState<Choices>>,
    display: Entity<SelectState<Choices>>,
    /// Display ids behind the `display` choices.
    display_ids: Vec<u32>,
    show_host_password: bool,
    /// 自定义密码: the input, whether it is open, and why the last try was refused.
    host_pw: Entity<InputState>,
    editing_host_pw: bool,
    host_pw_error: Option<&'static str>,
    /// The privacy screen's picture as the 设置 page shows it: None until read, then Some(None)
    /// for black. And why the last pick was refused.
    privacy_img: Option<Option<Arc<Image>>>,
    privacy_img_error: Option<String>,
    privacy_img_note: Option<String>,
    /// Why the folder just picked for received files can't be used.
    save_dir_error: Option<String>,
    /// Last synced values for SelectState controls so async probe / in-session changes stay in sync.
    seen_hevc: Option<bool>,
    seen_resolution: Resolution,
    seen_codec: CodecPref,
    seen_display_id: u32,
    /// We minimized this window for a session and should bring it back when it ends.
    minimized_for_session: bool,
    /// Sessions connected when the window last stepped aside or came back.
    seen_connected: usize,
    seen_epoch: u64,
    /// The saved device the connect form was filled from, while the address field still says
    /// what it was filled with.
    picked: Option<Picked>,
    /// 副屏: the computer whose password is being asked for, and the field.
    screen_pw_for: Option<(String, u16)>,
    /// 副屏: 让这台电脑当副屏 is picked, not 给这台电脑加一块屏.
    be_screen: bool,
    screen_pw: Entity<InputState>,
    _subs: Vec<Subscription>,
}

/// A saved device in the connect form.
struct Picked {
    /// The address field as it was filled.
    text: String,
    /// The saved entry: its address and port then, and its device id.
    from: (String, u16),
    id: String,
}

fn res_choices() -> Choices {
    Resolution::ALL.iter().map(|r| SharedString::from(r.label())).collect()
}

fn codec_label(c: CodecPref, hevc: Option<bool>) -> String {
    match (c, hevc) {
        (CodecPref::Hevc, Some(false)) => "HEVC (H.265)（这台电脑不能解码）".into(),
        (CodecPref::Auto, _) => "自动（优先 HEVC）".into(),
        _ => c.label().into(),
    }
}

fn display_label(d: &DisplayInfo) -> String {
    format!("{}  {}×{}{}", d.name, d.width, d.height, if d.main { "（主显示器）" } else { "" })
}

fn os_name(os: Option<u8>) -> &'static str {
    match os {
        Some(OS_MAC) => "Mac",
        Some(OS_WINDOWS) => "Windows",
        _ => "",
    }
}

impl MainView {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = state.read(cx);
        let settings = s.cfg.settings.clone();
        let hevc = s.hevc;
        let seen_display_id = s.display_id;
        let seen_connected = s.running.iter().filter(|r| r.connected()).count();
        let seen_epoch = s.session_epoch;
        let res_ix = Resolution::ALL.iter().position(|r| *r == settings.max_resolution).unwrap_or(0);
        let codec_ix = CodecPref::ALL.iter().position(|c| *c == settings.codec).unwrap_or(0);
        let custom = settings.custom_mbps.to_string();

        let addr = cx.new(|cx| InputState::new(window, cx).placeholder("被控端 IP，例如 192.168.1.20"));
        let password = cx.new(|cx| InputState::new(window, cx).placeholder("被控端显示的密码").masked(true));
        let custom_mbps = cx.new(|cx| InputState::new(window, cx).default_value(custom));
        let host_pw = cx.new(|cx| InputState::new(window, cx).placeholder("4 到 32 个字符"));
        let screen_pw = cx.new(|cx| InputState::new(window, cx).placeholder("主电脑上显示的密码").masked(true));
        let resolution = cx.new(|cx| SelectState::new(res_choices(), Some(IndexPath::new(res_ix)), window, cx));
        let codec_items: Choices = CodecPref::ALL.iter().map(|c| codec_label(*c, hevc).into()).collect();
        let codec = cx.new(|cx| SelectState::new(codec_items, Some(IndexPath::new(codec_ix)), window, cx));
        let display = cx.new(|cx| SelectState::new(Choices::new(), None, window, cx));

        {
            // Without "留在托盘", closing the main window quits (stopping the host too).
            let state = state.clone();
            window.on_window_should_close(cx, move |_, cx| {
                if !state.read(cx).cfg.ui.close_to_tray {
                    state.update(cx, |s, cx| s.quit(cx));
                }
                true
            });
        }
        let mut subs = Vec::new();
        subs.push(cx.observe_in(&state, window, |this, _, window, cx| this.on_state(window, cx)));
        // The system switched light / dark.
        subs.push(cx.observe_window_appearance(window, |this, _, cx| {
            let a = this.state.read(cx).cfg.ui.appearance;
            if a == Appearance::System {
                theme::apply(a, cx);
            }
        }));
        subs.push(cx.subscribe_in(&addr, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => this.target_changed(window, cx),
            InputEvent::PressEnter { .. } => this.connect(cx),
            _ => {}
        }));
        subs.push(cx.subscribe_in(&password, window, |this, _, ev: &InputEvent, _, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.connect(cx);
            }
        }));
        subs.push(cx.subscribe_in(&screen_pw, window, |this, _, ev: &InputEvent, _, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.start_with_password(cx);
            }
        }));
        subs.push(cx.subscribe_in(&host_pw, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::PressEnter { .. } => this.save_host_password(cx),
            InputEvent::Change if this.host_pw_error.is_some() => {
                this.host_pw_error = None;
                cx.notify();
            }
            _ => {}
        }));
        subs.push(cx.subscribe_in(&custom_mbps, window, |this, input, ev: &InputEvent, _, cx| {
            if let InputEvent::Change = ev {
                if let Ok(v) = input.read(cx).value().trim().parse::<u32>() {
                    this.state.update(cx, |s, cx| {
                        s.cfg.settings.custom_mbps = v.clamp(2, 400);
                        s.save();
                        cx.notify();
                    });
                }
            }
        }));
        subs.push(cx.subscribe_in(&resolution, window, |this, select, ev: &SelectEvent<Choices>, _, cx| {
            let SelectEvent::Confirm(Some(_)) = ev else { return };
            let ix = select.read(cx).selected_index(cx).map(|i| i.row);
            if let Some(&r) = ix.and_then(|i| Resolution::ALL.get(i)) {
                this.seen_resolution = r;
                this.state.update(cx, |s, cx| {
                    s.cfg.settings.max_resolution = r;
                    s.save();
                    cx.notify();
                });
            }
        }));
        subs.push(cx.subscribe_in(&codec, window, |this, select, ev: &SelectEvent<Choices>, _, cx| {
            let SelectEvent::Confirm(Some(_)) = ev else { return };
            let ix = select.read(cx).selected_index(cx).map(|i| i.row);
            if let Some(&c) = ix.and_then(|i| CodecPref::ALL.get(i)) {
                this.seen_codec = c;
                this.state.update(cx, |s, cx| {
                    s.cfg.settings.codec = c;
                    s.save();
                    cx.notify();
                });
            }
        }));
        subs.push(cx.subscribe_in(&display, window, |this, select, ev: &SelectEvent<Choices>, _, cx| {
            let SelectEvent::Confirm(Some(_)) = ev else { return };
            let ix = select.read(cx).selected_index(cx).map(|i| i.row);
            if let Some(id) = ix.and_then(|i| this.display_ids.get(i).copied()) {
                this.seen_display_id = id;
                this.state.update(cx, |s, cx| {
                    s.display_id = id;
                    cx.notify();
                });
            }
        }));

        let mut v = MainView {
            state,
            addr,
            password,
            custom_mbps,
            resolution,
            codec,
            display,
            display_ids: Vec::new(),
            show_host_password: false,
            host_pw,
            editing_host_pw: false,
            privacy_img: None,
            privacy_img_error: None,
            privacy_img_note: None,
            save_dir_error: None,
            seen_hevc: hevc,
            seen_resolution: settings.max_resolution,
            seen_codec: settings.codec,
            seen_display_id,
            host_pw_error: None,
            minimized_for_session: false,
            seen_connected,
            seen_epoch,
            picked: None,
            screen_pw_for: None,
            be_screen: false,
            screen_pw,
            _subs: subs,
        };
        // Preselect the most recent device.
        if let Some(h) = v.state.read(cx).cfg.hosts.first().cloned() {
            let (addr, port) = (h.addr.clone(), h.port);
            v.pick(&addr, port, Some(h), window, cx);
        }
        v
    }

    /// 自定义密码: the input opens with the current password in it.
    pub fn edit_host_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pw = self.state.read(cx).cfg.host.password.clone();
        self.host_pw.update(cx, |i, cx| i.set_value(pw, window, cx));
        let focus = self.host_pw.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.editing_host_pw = true;
        self.host_pw_error = None;
        cx.notify();
    }

    fn save_host_password(&mut self, cx: &mut Context<Self>) {
        let typed = self.host_pw.read(cx).value().to_string();
        match uulan_core::config::check_password(&typed) {
            Ok(pw) => {
                let pw = pw.to_string();
                self.editing_host_pw = false;
                self.host_pw_error = None;
                self.show_host_password = true;
                self.state.update(cx, |s, cx| s.host_set_password(&pw, cx));
            }
            Err(why) => {
                self.host_pw_error = Some(why);
                cx.notify();
            }
        }
    }

    fn target(&self, cx: &App) -> Option<(String, u16)> {
        parse_target(&self.addr.read(cx).value())
    }

    /// Fills the connect form for a device at `addr`, with what is saved for it (`saved`, which
    /// may be at an older address).
    fn pick(&mut self, addr: &str, port: u16, saved: Option<SavedHost>, window: &mut Window, cx: &mut Context<Self>) {
        let text = target_string(addr, port);
        self.picked = saved.as_ref().map(|h| Picked { text: text.clone(), from: (h.addr.clone(), h.port), id: h.id.clone() });
        self.addr.update(cx, |i, cx| i.set_value(text, window, cx));
        let pw = saved.as_ref().map(|h| h.password.clone()).unwrap_or_default();
        self.password.update(cx, |i, cx| i.set_value(pw, window, cx));
        self.state.update(cx, |s, cx| {
            s.display_id = saved.as_ref().map_or(0, |h| h.display_id);
            s.remember = saved.as_ref().map_or(true, |h| !h.password.is_empty());
            s.message = None;
            cx.notify();
        });
        self.target_changed(window, cx);
    }

    /// Rebuilds the display choices for the device in the address field.
    fn target_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.target(cx);
        let s = self.state.read(cx);
        let displays: Vec<DisplayInfo> =
            target.as_ref().and_then(|(a, p)| s.found_for(a, *p)).map(|f| f.displays.clone()).unwrap_or_default();
        let ids: Vec<u32> = displays.iter().map(|d| d.id).collect();
        let mut current = s.display_id;
        if !displays.is_empty() && !ids.contains(&current) {
            current = displays.iter().find(|d| d.main).map_or(0, |d| d.id);
        }
        let ids_changed = ids != self.display_ids;
        if ids_changed {
            let items: Choices = displays.iter().map(|d| display_label(d).into()).collect();
            let ix = ids.iter().position(|i| *i == current).map(IndexPath::new);
            self.display.update(cx, |sel, cx| {
                sel.set_items(items, window, cx);
                sel.set_selected_index(ix, window, cx);
            });
            self.display_ids = ids;
            self.seen_display_id = current;
        } else if current != self.seen_display_id {
            let ix = self.display_ids.iter().position(|i| *i == current).map(IndexPath::new);
            self.display.update(cx, |sel, cx| {
                sel.set_selected_index(ix, window, cx);
            });
            self.seen_display_id = current;
        }
        if current != self.state.read(cx).display_id {
            self.state.update(cx, |s, _| s.display_id = current);
        }
        cx.notify();
    }

    fn on_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.state.read(cx);
        let typed = self.addr.read(cx).value().trim().to_string();
        // One host on the LAN (possibly over several networks) and nothing typed yet: pick it.
        let auto = if s.running.is_empty() && typed.is_empty() && !s.found.is_empty() {
            let f0 = &s.found[0];
            s.found
                .iter()
                .all(|f| f.name == f0.name && f.port == f0.port)
                .then(|| (f0.addr.to_string(), f0.port, s.saved_for(f0).cloned()))
        } else {
            None
        }
        .or_else(|| self.moved_pick(s, &typed));
        let epoch = s.session_epoch;
        let connected_n = s.running.iter().filter(|r| r.connected()).count();
        let connected = connected_n > 0;
        let hide = s.cfg.ui.hide_during_session;
        let hevc = s.hevc;
        let res = s.cfg.settings.max_resolution;
        let codec_pref = s.cfg.settings.codec;
        if let Some((a, p, saved)) = auto {
            self.pick(&a, p, saved, window, cx);
        } else {
            self.target_changed(window, cx);
        }
        if hevc != self.seen_hevc {
            self.seen_hevc = hevc;
            self.seen_codec = codec_pref;
            let items: Choices = CodecPref::ALL.iter().map(|c| codec_label(*c, hevc).into()).collect();
            let ix = CodecPref::ALL.iter().position(|c| *c == codec_pref).map(IndexPath::new);
            self.codec.update(cx, |sel, cx| {
                sel.set_items(items, window, cx);
                sel.set_selected_index(ix, window, cx);
            });
        } else if codec_pref != self.seen_codec {
            self.seen_codec = codec_pref;
            let ix = CodecPref::ALL.iter().position(|c| *c == codec_pref).map(IndexPath::new);
            self.codec.update(cx, |sel, cx| sel.set_selected_index(ix, window, cx));
        }
        if res != self.seen_resolution {
            self.seen_resolution = res;
            let ix = Resolution::ALL.iter().position(|r| *r == res).map(IndexPath::new);
            self.resolution.update(cx, |sel, cx| sel.set_selected_index(ix, window, cx));
        }
        if epoch != self.seen_epoch {
            self.seen_epoch = epoch;
            // Reload the preview in case the user changed the privacy picture from the session menu.
            self.privacy_img = None;
            if !connected {
                self.privacy_img_note = None;
            }
            // Steps aside for each device that connects (it may have been brought back to connect
            // another), and comes back when the last session ends.
            if hide && connected_n > self.seen_connected {
                self.minimized_for_session = true;
                window.minimize_window();
            } else if !connected && self.minimized_for_session {
                self.minimized_for_session = false;
                window.activate_window();
            }
            self.seen_connected = connected_n;
        }
        cx.notify();
    }

    /// The saved device in the form now answers on another address (the router gave it a new
    /// one): the form follows it, unless something else was typed since or a session runs there.
    fn moved_pick(&self, s: &AppState, typed: &str) -> Option<(String, u16, Option<SavedHost>)> {
        let p = self.picked.as_ref().filter(|p| p.text == typed)?;
        let (addr, port) = parse_target(typed)?;
        if s.found_for(&addr, port).is_some() || s.session_for(&addr, port).is_some() {
            return None;
        }
        let is_picked = |h: &SavedHost| if p.id.is_empty() { (h.addr.as_str(), h.port) == (p.from.0.as_str(), p.from.1) } else { h.id == p.id };
        let f = s.found.iter().find(|f| s.saved_for(f).is_some_and(is_picked))?;
        Some((f.addr.to_string(), f.port, s.saved_for(f).cloned()))
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let target = self.addr.read(cx).value().to_string();
        let pw = self.password.read(cx).value().to_string();
        let replaces = self.picked.as_ref().filter(|p| p.text == target.trim()).map(|p| p.from.clone());
        self.state.update(cx, |s, cx| {
            s.connect(&target, &pw, replaces, cx);
            cx.notify();
        });
    }

    // ---------------------------------------------------------------- layout

    fn set_appearance(&mut self, a: Appearance, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.cfg.ui.appearance = a;
            s.save();
            cx.notify();
        });
        theme::apply(a, cx);
    }

    fn title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = self.state.read(cx);
        let a = s.cfg.ui.appearance;
        let (icon, next) = match a {
            Appearance::System => (IconName::SunMoon, Appearance::Light),
            Appearance::Light => (IconName::Sun, Appearance::Dark),
            Appearance::Dark => (IconName::Moon, Appearance::System),
        };
        TitleBar::new().child(
            h_flex()
                .w_full()
                .h_full()
                .justify_between()
                .pr_2()
                .child(
                    h_flex()
                        .gap_1p5()
                        .text_sm()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("uulan"))
                        .child(div().text_color(theme.muted_foreground).child("/"))
                        .child(div().text_color(theme.muted_foreground).child(page_name(s.page))),
                )
                .child(
                    // The title bar's middle is the window's drag area; on Windows GPUI reports it
                    // as the caption, so a press there enters the system's move loop, which eats
                    // the release and the button never gets its click. Occluding the drag area
                    // here makes the button ordinary client area.
                    div().occlude().child(
                        Button::new("appearance")
                            .icon(icon)
                            .ghost()
                            .xsmall()
                            .tooltip(format!("外观：{}（点击换成{}）", a.label(), next.label()))
                            .on_click(cx.listener(move |this, _, _, cx| this.set_appearance(next, cx))),
                    ),
                ),
        )
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.state.read(cx).page;
        let host_warning = self.state.read(cx).host_warning().is_some();
        let update = self.state.read(cx).update_offer().is_some();
        let theme = cx.theme().clone();
        let nav = |id: &'static str, icon: IconName, p: Page, cx: &mut Context<Self>| {
            let selected = page == p;
            h_flex()
                .id(id)
                .h(px(30.))
                .px_2()
                .gap_2()
                .rounded(px(5.))
                .cursor_pointer()
                .text_color(if selected { theme.foreground } else { theme.muted_foreground })
                .when(selected, |d| d.bg(theme.sidebar_accent))
                .when(!selected, |d| d.hover(|d| d.bg(theme.accent).text_color(theme.foreground)))
                .child(Icon::new(icon).small())
                .child(page_name(p))
                .when(p == Page::Host && host_warning, |d| {
                    d.child(div().flex_1()).child(Icon::new(IconName::TriangleAlert).small().text_color(theme.warning))
                })
                .when(p == Page::About && update, |d| d.child(div().flex_1()).child(dot(theme.primary)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.update(cx, |s, cx| {
                        s.page = p;
                        if p == Page::Settings {
                            s.refresh_autostart();
                        }
                        cx.notify();
                    });
                }))
        };
        v_flex()
            .w(px(SIDEBAR_W))
            .h_full()
            .flex_none()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .p_2()
            .gap_0p5()
            .child(nav("nav-devices", IconName::Monitor, Page::Devices, cx))
            .child(nav("nav-screen", IconName::MonitorSmartphone, Page::Screen, cx))
            .child(nav("nav-host", IconName::ScreenShare, Page::Host, cx))
            .child(nav("nav-settings", IconName::Settings, Page::Settings, cx))
            .child(nav("nav-about", IconName::Info, Page::About, cx))
    }

    fn status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = self.state.read(cx);
        let host = if !s.host_supported() {
            None
        } else if let Some(p) = &s.host_peer {
            Some((
                theme.success,
                match &p.second_screen {
                    Some(d) => uulan_core::second_screen::shown_text(d),
                    None => format!("被控中 · {}", p.text.split(" · ").next().unwrap_or(&p.text)),
                },
            ))
        } else if s.host_on {
            Some((theme.success, "允许被控 · 等待连接".to_string()))
        } else {
            Some((theme.muted_foreground.opacity(0.6), "未开启被控".to_string()))
        };
        // Clickable: it leads to 本机, where the warning says what to do.
        let warning = s.host_warning().map(|w| {
            h_flex()
                .id("status-warning")
                .gap_1p5()
                .cursor_pointer()
                .text_color(theme.warning)
                .child(Icon::new(IconName::TriangleAlert).xsmall())
                .child(w.short)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |s, cx| {
                        s.page = Page::Host;
                        cx.notify();
                    })
                }))
        });
        let connected: Vec<&Running> = s.running.iter().filter(|r| r.connected()).collect();
        let connecting = s.running.len() - connected.len();
        let session = match (connected.as_slice(), connecting) {
            ([], 0) => None,
            ([r], 0) => Some((theme.success, r.doing())),
            (c, 0) => Some((theme.success, format!("正在连着 {} 台设备", c.len()))),
            ([], 1) => Some((theme.ring, format!("正在连接 {}…", s.running[0].name))),
            ([], n) => Some((theme.ring, format!("正在连接 {n} 台设备…"))),
            (c, n) => Some((theme.success, format!("正在连着 {} 台设备，{n} 台连接中", c.len()))),
        };
        h_flex()
            .h(px(26.))
            .flex_none()
            .px_3()
            .gap_4()
            .bg(theme.status_bar)
            .border_t_1()
            .border_color(theme.status_bar_border)
            .text_size(px(12.))
            .text_color(theme.muted_foreground)
            .children(host.map(|(c, t)| status_item(c, t)))
            .children(warning)
            .children(session.map(|(c, t)| status_item(c, t)))
            .child(div().flex_1())
            .child(format!("v{}", app_version()))
    }

    fn devices_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let target = self.target(cx);
        let s = self.state.read(cx);
        let scanning = s.scanning;
        // (address, port) → connected (and as its second screen), of each running session.
        let sessions: Vec<(String, u16, bool, bool)> =
            s.running.iter().map(|r| (r.addr.clone(), r.port, r.connected(), r.second_screen)).collect();
        let session_at = |a: &str, p: u16| sessions.iter().find(|(x, y, ..)| x == a && *y == p).map(|(_, _, c, _)| *c);
        let is_screen_of = |a: &str, p: u16| sessions.iter().any(|(x, y, _, screen)| x == a && *y == p && *screen);
        let found = s.found.clone();
        // Sessions to addresses in neither list, then the saved devices that aren't in the list above
        // under any address, and those with a session on an address that isn't in it.
        let online: Vec<usize> = s.found.iter().filter_map(|f| s.cfg.saved_for(f, &s.found)).collect();
        let mut recent = unlisted_sessions(&s.running, |a, p| s.found_for(a, p).is_some() || s.cfg.host(a, p).is_some());
        recent.extend(
            s.cfg
                .hosts
                .iter()
                .enumerate()
                .filter(|(i, h)| (!online.contains(i) || session_at(&h.addr, h.port).is_some()) && s.found_for(&h.addr, h.port).is_none())
                .map(|(_, h)| h.clone()),
        );

        let mut list = list_group(&theme);
        if found.is_empty() {
            list = list.child(
                div()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("正在搜索局域网里的设备…  请确认对方已打开 uulan 并允许被控，两台电脑在同一局域网。也可以在下面直接输入 IP。"),
            );
        }
        for (i, f) in found.iter().enumerate() {
            let addr = f.addr.to_string();
            let selected = target.as_ref().is_some_and(|(a, p)| *a == addr && *p == f.port);
            list = list.child(self.device_row(("found", i), f, selected, cx));
        }
        let recent_list = (!recent.is_empty()).then(|| {
            let mut g = list_group(&theme);
            for (i, h) in recent.iter().enumerate() {
                let selected = target.as_ref().is_some_and(|(a, p)| *a == h.addr && *p == h.port);
                let title = if h.name.is_empty() { h.addr.clone() } else { h.name.clone() };
                // Reached by its address though discovery doesn't answer (another network).
                let session = session_at(&h.addr, h.port);
                let sub = match session {
                    Some(true) if is_screen_of(&h.addr, h.port) => format!("{}  ·  正在当它的副屏", target_string(&h.addr, h.port)),
                    Some(true) => format!("{}  ·  正在控制", target_string(&h.addr, h.port)),
                    Some(false) => format!("{}  ·  正在连接…", target_string(&h.addr, h.port)),
                    None => format!("{}  ·  离线或未响应", target_string(&h.addr, h.port)),
                };
                let (a, p, saved) = (h.addr.clone(), h.port, h.clone());
                let (a2, p2) = (h.addr.clone(), h.port);
                let row = list_row(("recent", i), selected, &theme)
                    .child(dot(match session {
                        Some(true) => theme.success,
                        Some(false) => theme.ring,
                        None => theme.muted_foreground.opacity(0.5),
                    }))
                    .child(card_text(title, sub, os_name(h.os), session.is_some(), &theme));
                let row = match session {
                    Some(c) => row.child(self.disconnect_button(("recent-stop", i), &h.addr, h.port, c, cx)),
                    None => row.child(
                            Button::new(("forget", i))
                                .icon(IconName::Close)
                                .ghost()
                                .xsmall()
                                .tooltip("从列表中删除")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let (a, p) = (a2.clone(), p2);
                                    this.state.update(cx, |s, cx| {
                                        s.forget(&a, p);
                                        cx.notify();
                                    });
                                })),
                        ),
                };
                g = g.child(row.on_click(cx.listener(move |this, _, window, cx| this.pick(&a, p, Some(saved.clone()), window, cx))));
            }
            g
        });
        let header = page_header(
            "局域网设备",
            "同一局域网里打开了 uulan、允许被控的电脑会出现在这里",
            Some(
                Button::new("refresh")
                    .icon(IconName::RefreshCw)
                    .label(if scanning { "正在搜索" } else { "刷新" })
                    .ghost()
                    .small()
                    .loading(scanning)
                    .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, _| s.refresh())))
                    .into_any_element(),
            ),
            &theme,
        );
        v_flex()
            .gap_5()
            .child(v_flex().gap_3().child(header).child(list))
            .when_some(recent_list, |d, g| d.child(v_flex().gap_2().child(section("最近连接", &theme)).child(g)))
            .child(v_flex().gap_2().child(section("连接", &theme)).child(self.connect_form(cx)))
            .into_any_element()
    }

    fn device_row(&self, id: (&'static str, usize), f: &Found, selected: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let addr = f.addr.to_string();
        let shown = match (f.via, f.mac_via) {
            ("", "") => addr.clone(),
            (l, "") => format!("{addr}  ·  本机{l}"),
            ("", m) => format!("{addr}  ·  对方{m}"),
            (l, m) => format!("{addr}  ·  本机{l} → 对方{m}"),
        };
        let main = f.displays.iter().find(|d| d.main).or(f.displays.first());
        let sub = match main {
            Some(d) if f.displays.len() > 1 => format!("{shown}  ·  {}×{}  ·  {} 个显示器", d.width, d.height, f.displays.len()),
            Some(d) => format!("{shown}  ·  {}×{}", d.width, d.height),
            None => shown,
        };
        let port = f.port;
        let running = self.state.read(cx).session_for(&addr, port);
        let (session, as_screen) = (running.map(|r| r.connected()), running.is_some_and(|r| r.second_screen));
        let sub = match session {
            Some(true) if as_screen => format!("{sub}  ·  正在当它的副屏"),
            Some(true) => format!("{sub}  ·  正在控制"),
            Some(false) => format!("{sub}  ·  正在连接…"),
            None => sub,
        };
        let saved = self.state.read(cx).saved_for(f).cloned();
        list_row(id, selected, &theme)
            .child(dot(if session == Some(false) { theme.ring } else { theme.success }))
            .child(card_text(f.name.clone(), sub, os_name(Some(f.os)), true, &theme))
            .children(session.map(|c| self.disconnect_button(("found-stop", id.1), &addr, port, c, cx)))
            .on_click(cx.listener(move |this, _, window, cx| this.pick(&addr, port, saved.clone(), window, cx)))
    }

    /// 断开 (or 取消 while connecting) on a device's row.
    fn disconnect_button(&self, id: (&'static str, usize), addr: &str, port: u16, connected: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let addr = addr.to_string();
        Button::new(id)
            .label(if connected { "断开" } else { "取消" })
            .ghost()
            .xsmall()
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.state.update(cx, |s, cx| {
                    s.stop_session(&addr, port);
                    cx.notify();
                });
            }))
    }

    fn connect_form(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.state.read(cx);
        let theme = cx.theme().clone();
        let target = self.target(cx);
        // A session to this device runs: its password and display are what it connected with.
        // The rest are settings, for the next connection (another device can be connected meanwhile).
        let session = target.as_ref().and_then(|(a, p)| s.session_for(a, *p));
        let busy = session.is_some();
        let os = target.as_ref().and_then(|(a, p)| s.found_for(a, *p)).map(|f| f.os);
        let settings = s.cfg.settings.for_host(os);
        let hevc_ok = s.hevc;
        let native = s.native_size(target.as_ref());
        let remember = s.remember;

        let size = settings.max_resolution.estimate(native);
        let limited = native.is_some_and(|n| n != size);
        let hevc = settings.use_hevc(size, hevc_ok.unwrap_or(true));
        let chroma_444 = settings.chroma_444_with(hevc);
        let kbps = settings.bitrate_kbps(size);
        let mut hints: Vec<&'static str> = Vec::new();
        if size.0 as u64 * size.1 as u64 > 2560 * 1600 && !hevc {
            hints.push("提示：4K 建议用 HEVC。Mac 的 H.264 编码 4K 一帧约 23 ms，HEVC 约 10 ms。");
        }
        if hevc && hevc_ok == Some(false) {
            hints.push("这台电脑不能解码 HEVC（显卡不支持 HEVC 硬件解码）：请改用 H.264。");
        }
        // (Region updates bring 4:4:4 in either codec.)
        if settings.chroma_444 && !chroma_444 && settings.codec == CodecPref::H264 {
            hints.push("提示：4:4:4 清晰文字仅支持 H.265 (HEVC)，当前选择了 H.264，连接时会自动回退 4:2:0。");
        } else if settings.chroma_444 && !chroma_444 {
            hints.push("这台电脑不支持 HEVC 硬件解码，4:4:4 清晰文字无法生效，连接时会自动回退 4:2:0。");
        }
        if kbps > 150_000 {
            hints.push("码率很高：需要千兆有线网络。Wi-Fi 下建议「超清」或更低。");
        }

        let fps_ix = FPS_CHOICES.iter().position(|f| *f == settings.fps);
        let fps_group = segmented(
            "fps",
            FPS_CHOICES.iter().map(|f| f.to_string()).collect(),
            fps_ix,
            false,
            &theme,
            cx.listener(|this, ix: &usize, _, cx| {
                if let Some(f) = FPS_CHOICES.get(*ix) {
                    let f = *f;
                    this.state.update(cx, |s, cx| {
                        s.cfg.settings.fps = f;
                        s.save();
                        cx.notify();
                    });
                }
            }),
        );
        let q_ix = Quality::ALL.iter().position(|q| *q == settings.quality);
        let quality_group = segmented(
            "quality",
            Quality::ALL.iter().map(|q| q.label().to_string()).collect(),
            q_ix,
            false,
            &theme,
            cx.listener(|this, ix: &usize, _, cx| {
                if let Some(q) = Quality::ALL.get(*ix) {
                    let q = *q;
                    this.state.update(cx, |s, cx| {
                        s.cfg.settings.quality = q;
                        s.save();
                        cx.notify();
                    });
                }
            }),
        );

        // The segments are too narrow for it: what the chosen one takes.
        let quality_hint = format!("{}：只影响压缩程度，不改变画面大小", settings.quality_label(settings.quality, native));

        let action: AnyElement = match session {
            None => Button::new("connect")
                .primary()
                .w(px(112.))
                .label("连接")
                .on_click(cx.listener(|this, _, _, cx| this.connect(cx)))
                .into_any_element(),
            Some(r) => {
                let (addr, port) = (r.addr.clone(), r.port);
                Button::new("disconnect")
                    .danger()
                    .w(px(112.))
                    .label(if r.connected() { "断开" } else { "取消" })
                    .on_click(cx.listener(move |this, _, _, cx| this.state.update(cx, |s, _| s.stop_session(&addr, port))))
                    .into_any_element()
            }
        };
        let summary: AnyElement = match session {
            Some(r) if r.connected() => {
                status_item(theme.success, format!("{}（这里的设置从下次连接起生效）", r.doing())).into_any_element()
            }
            Some(r) => status_item(theme.ring, format!("正在连接 {}…", r.name)).into_any_element(),
            None => div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(match native {
                    Some(_) => format!(
                        "预计 {}×{}{} @ {} fps  ·  {}  ·  约 {:.0} Mbit/s",
                        size.0,
                        size.1,
                        if limited { "（「设置」里限制了传输分辨率）" } else { "" },
                        settings.fps,
                        match (hevc, chroma_444) {
                            (true, true) => "HEVC 4:4:4",
                            (true, false) => "HEVC",
                            (false, _) => "H.264",
                        },
                        kbps as f64 / 1000.0
                    ),
                    None if settings.max_resolution == Resolution::Native => format!("按对方屏幕的原尺寸 @ {} fps", settings.fps),
                    None => format!("{} @ {} fps", settings.max_resolution.label(), settings.fps),
                })
                .into_any_element(),
        };
        let status = session.and_then(|r| {
            let st = r.ctl.status.lock().unwrap().clone();
            if !st.is_empty() {
                Some(st)
            } else if r.connected() {
                Some(if cfg!(target_os = "macos") {
                    "远程窗口已打开。⌃⌥⇧Q 断开，⌃⌥⇧O 打开控制中心。".to_string()
                } else {
                    "远程窗口已打开。Ctrl+Alt+Shift+Q 断开，Ctrl+Alt+Shift+O 打开控制中心。".to_string()
                })
            } else {
                None
            }
        });
        let message = s.message.as_ref().map(|m| (m.error, m.text.clone()));
        let show_display = !self.display_ids.is_empty();
        let field_w = px(330.);

        group(&theme)
            .child(
                v_flex()
                    .gap_3()
                    .p_4()
                    .child(form_row("地址", Input::new(&self.addr).w(field_w), &theme))
                    .child(form_row(
                        "密码",
                        h_flex()
                            .gap_4()
                            .child(Input::new(&self.password).mask_toggle().disabled(busy).w(px(210.)))
                            .child(
                                Checkbox::new("remember")
                                    .label("记住密码")
                                    .checked(remember)
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, c: &bool, _, cx| {
                                        let c = *c;
                                        this.state.update(cx, |s, cx| {
                                            s.remember = c;
                                            cx.notify();
                                        });
                                    })),
                            ),
                        &theme,
                    ))
                    .when(show_display, |d| d.child(form_row("显示器", Select::new(&self.display).disabled(busy).w(field_w), &theme)))
                    .child(form_row("帧率", fps_group, &theme))
                    .child(form_row("画质", quality_group, &theme))
                    .child(form_row("", div().flex_1().min_w(px(0.)).text_sm().text_color(theme.muted_foreground).child(quality_hint), &theme))
                    .when(settings.quality == Quality::Custom, |d| {
                        d.child(form_row(
                            "码率",
                            h_flex()
                                .gap_2()
                                .child(Input::new(&self.custom_mbps).w(px(90.)))
                                .child(div().text_sm().text_color(theme.muted_foreground).child("Mbit/s（2–400）")),
                            &theme,
                        ))
                    })
                    .child(form_row("编码", Select::new(&self.codec).w(field_w), &theme))
                    .children(hints.into_iter().map(|h| div().text_sm().text_color(theme.warning).child(h))),
            )
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_4()
                    .justify_between()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(0.))
                            .gap_1()
                            .child(summary)
                            .children(status.map(|t| div().text_sm().text_color(theme.muted_foreground).child(t)))
                            .children(message.map(|(err, t)| {
                                div().text_sm().text_color(if err { theme.danger } else { theme.muted_foreground }).child(t)
                            })),
                    )
                    .child(div().flex_none().child(action)),
            )
    }

    /// 选择图片…: the picture sent to the host when this viewer turns on the privacy screen.
    fn pick_privacy_image(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("用作隐私屏".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            // Shrinking a large picture takes a moment: off the UI thread.
            let r = cx.background_executor().spawn(async move { crate::picture::set_privacy_image_file(&p) }).await;
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(()) => {
                        this.privacy_img_error = None;
                        let s = this.state.read(cx);
                        s.notify_privacy_image_changed();
                        this.privacy_img_note =
                            (!s.running.is_empty()).then(|| "图片已保存；正在进行的会话里会马上换上。".into());
                    }
                    Err(e) => {
                        this.privacy_img_error = Some(e);
                        this.privacy_img_note = None;
                    }
                }
                this.privacy_img = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_privacy_image(&mut self, cx: &mut Context<Self>) {
        match uulan_core::config::set_privacy_image(None) {
            Ok(()) => {
                self.privacy_img_error = None;
                let s = self.state.read(cx);
                s.notify_privacy_image_changed();
                self.privacy_img_note =
                    (!s.running.is_empty()).then(|| "已恢复默认黑屏；正在进行的会话里会马上换上。".into());
            }
            Err(e) => {
                self.privacy_img_error = Some(e);
                self.privacy_img_note = None;
            }
        }
        self.privacy_img = None;
        cx.notify();
    }

    /// 隐私屏图片 on the 设置 page: what this viewer sends to the host when turning on the privacy screen.
    fn privacy_image_row(&mut self, first: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let pic = self.privacy_img.get_or_insert_with(privacy_preview).clone();
        let preview = div()
            .w(px(128.))
            .h(px(72.))
            .rounded(px(4.))
            .overflow_hidden()
            .border_1()
            .border_color(theme.border)
            .bg(black())
            .flex()
            .items_center()
            .justify_center()
            .map(|d| match pic.clone() {
                Some(img) => d.child(img_el(img).size_full().object_fit(ObjectFit::Cover)),
                None => d.child(div().text_size(px(11.)).text_color(white().opacity(0.6)).child("黑屏")),
            });
        let buttons = h_flex()
            .gap_1()
            .child(
                Button::new("privacy-pick")
                    .outline()
                    .small()
                    .label(if pic.is_some() { "更换图片…" } else { "选择图片…" })
                    .on_click(cx.listener(|this, _, _, cx| this.pick_privacy_image(cx))),
            )
            .when(pic.is_some(), |d| {
                d.child(
                    Button::new("privacy-clear")
                        .ghost()
                        .small()
                        .label("恢复黑屏")
                        .on_click(cx.listener(|this, _, _, cx| this.clear_privacy_image(cx))),
                )
            });
        setting_row(
            "隐私屏图片",
            Some(
                match (&self.privacy_img_error, &self.privacy_img_note) {
                    (Some(e), _) => e.clone(),
                    (None, Some(n)) => n.clone(),
                    (None, None) => {
                        "开启隐私屏时在对方电脑屏幕上显示的画面；不设置就是黑屏。会话中也可以在「安全 › 隐私屏图片」里随时更换。".into()
                    }
                }
                .into(),
            ),
            h_flex().gap_3().child(preview).child(buttons),
            first,
            theme,
        )
        .into_any_element()
    }

    fn pick_save_dir(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("放在这里".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            // May wait for a sleeping drive or for the person (macOS asks about some folders).
            let (d, r) = cx
                .background_executor()
                .spawn(async move {
                    let r = uulan_core::files::check_save_dir(&dir);
                    (dir, r)
                })
                .await;
            let _ = this.update(cx, |this, cx| match (r, d.to_str()) {
                (Ok(()), Some(path)) => this.set_save_dir(path.to_string(), cx),
                (Ok(()), None) => {
                    this.save_dir_error = Some("这个文件夹的名字里有不能识别的字符，请换一个".into());
                    cx.notify();
                }
                (Err(e), _) => {
                    this.save_dir_error = Some(format!("不能往 {} 里放文件：{e}", d.display()));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Empty: Downloads.
    fn set_save_dir(&mut self, dir: String, cx: &mut Context<Self>) {
        self.save_dir_error = None;
        self.state.update(cx, |s, cx| {
            s.cfg.save_dir = dir;
            s.save();
            cx.notify();
        });
        cx.notify();
    }

    fn save_dir_row(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let dir = self.state.read(cx).cfg.save_dir.clone();
        let chosen = !dir.is_empty();
        let desc = match &self.save_dir_error {
            Some(e) => e.clone(),
            None if chosen => format!("{dir}（这个文件夹用不了时，比如移动硬盘没插，改放「下载」）"),
            None => "「下载」文件夹".into(),
        };
        let buttons = h_flex()
            .gap_1()
            .child(
                Button::new("save-dir-pick")
                    .outline()
                    .small()
                    .label("更改…")
                    .on_click(cx.listener(|this, _, _, cx| this.pick_save_dir(cx))),
            )
            .when(chosen, |d| {
                d.child(
                    Button::new("save-dir-clear")
                        .ghost()
                        .small()
                        .label("恢复默认")
                        .on_click(cx.listener(|this, _, _, cx| this.set_save_dir(String::new(), cx))),
                )
            });
        setting_row("保存位置", Some(desc.into()), buttons, true, theme).into_any_element()
    }

    /// 隐私屏 on the 本机 page: the key that takes it away at this computer.
    fn privacy_block(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let hotkey = if cfg!(target_os = "macos") { "⌃⌥P（Control+Option+P）" } else { "Ctrl+Alt+P" };
        v_flex()
            .gap_2()
            .child(section_with_hint("隐私屏", "对方在控制时可以让这台电脑的屏幕变黑或显示图片", &theme))
            .child(group(&theme).child(setting_row(
                "在这台电脑上关掉",
                Some(
                    format!(
                        "隐私屏或熄屏开着时，在这台电脑的键盘上按 {hotkey} 就能关掉，屏幕马上恢复，对方会收到提示。"
                    )
                    .into(),
                ),
                div().font_family(theme.mono_font_family.clone()).text_sm().child(hotkey),
                true,
                &theme,
            )))
            .into_any_element()
    }

    fn host_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let s = self.state.read(cx);
        let theme = cx.theme().clone();
        if !s.host_supported() {
            return v_flex()
                .gap_3()
                .child(page_header("本机", "让其他设备控制这台电脑", None, &theme))
                .child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child("这个系统上的 uulan 还不能被控。"),
                )
                .into_any_element();
        }
        let on = s.host_on;
        let pw = s.cfg.host.password.clone();
        let port = s.cfg.host.port;
        let addrs = s.local_addresses();
        let peer = s.host_peer.clone();
        let error = s.host_error.clone();
        let name = s.platform.device_name.clone();
        let perms = s.platform.host.as_ref().map(|h| h.permissions()).unwrap_or_default();
        let shown_pw = if self.show_host_password || pw.is_empty() { pw.clone() } else { "••••••".into() };

        let status: AnyElement = match (&peer, on) {
            (Some(p), _) => h_flex()
                .gap_3()
                .child(status_item(
                    theme.success,
                    match &p.second_screen {
                        Some(d) => format!("{}（{}）", uulan_core::second_screen::shown_text(d), p.text.split(" · ").next().unwrap_or("")),
                        None => format!("正在被控制：{}", p.text),
                    },
                ))
                .child(
                    Button::new("host-disconnect")
                        .danger()
                        .xsmall()
                        .label(if p.second_screen.is_some() { "结束副屏" } else { "断开" })
                        .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, _| s.host_disconnect()))),
                )
                .into_any_element(),
            (None, true) => status_item(theme.success, "正在等待连接".into()).into_any_element(),
            (None, false) => {
                status_item(theme.muted_foreground.opacity(0.6), "未开启：其他设备无法控制这台电脑".into()).into_any_element()
            }
        };
        let addr_rows = if addrs.is_empty() {
            vec![div().child("（没有可用的网络）").into_any_element()]
        } else {
            addrs
                .into_iter()
                .map(|(a, kind)| {
                    let text = if port == uulan_core::proto::DEFAULT_PORT { a } else { format!("{a}:{port}") };
                    h_flex()
                        .gap_2()
                        .child(div().font_family(theme.mono_font_family.clone()).text_sm().child(text))
                        .when(!kind.is_empty(), |d| d.child(tag(kind, &theme)))
                        .into_any_element()
                })
                .collect()
        };
        let pw_edit = v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(Input::new(&self.host_pw).w(px(210.)))
                    .child(
                        Button::new("pw-save")
                            .primary()
                            .small()
                            .label("保存")
                            .on_click(cx.listener(|this, _, _, cx| this.save_host_password(cx))),
                    )
                    .child(Button::new("pw-cancel").ghost().small().label("取消").on_click(cx.listener(|this, _, _, cx| {
                        this.editing_host_pw = false;
                        this.host_pw_error = None;
                        cx.notify();
                    }))),
            )
            .child(match self.host_pw_error {
                Some(why) => div().text_sm().text_color(theme.danger).child(why),
                None => div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("对方连接时输入这个密码。保存后，正在进行的连接不受影响。"),
            });
        let pw_row = h_flex()
            .gap_1()
            .child(div().font_family(theme.mono_font_family.clone()).text_lg().min_w(px(90.)).child(shown_pw))
            .child(
                Button::new("pw-show")
                    .icon(if self.show_host_password { IconName::EyeOff } else { IconName::Eye })
                    .ghost()
                    .small()
                    .tooltip(if self.show_host_password { "隐藏" } else { "显示" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_host_password = !this.show_host_password;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("pw-copy")
                    .icon(IconName::Copy)
                    .ghost()
                    .small()
                    .tooltip("复制地址和密码")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let text = this.state.read(cx).host_info_text();
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    })),
            )
            .child(
                Button::new("pw-new")
                    .icon(IconName::RefreshCw)
                    .label("更换密码")
                    .ghost()
                    .small()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_host_password = true;
                        this.state.update(cx, |s, cx| s.host_new_password(cx));
                    })),
            )
            .child(
                Button::new("pw-custom")
                    .label("自定义")
                    .ghost()
                    .small()
                    .on_click(cx.listener(|this, _, window, cx| this.edit_host_password(window, cx))),
            );
        let pw_row = if self.editing_host_pw { pw_edit.into_any_element() } else { pw_row.into_any_element() };
        // 允许被控 is on but the system hasn't given uulan what hosting needs (macOS: Screen
        // Recording, Accessibility): the permissions come first on the page, as the thing to do.
        let needs_perm = on && perms.iter().any(|p| p.required && !p.granted);
        // Or one whose absence breaks everyday use (Windows: no system service and not run as
        // administrator): also first, in warning colours, so it can't be missed.
        let warning = (on && !needs_perm).then(|| perms.iter().filter(|p| !p.granted).find_map(|p| p.warning)).flatten();
        let perm_block = (!perms.is_empty()).then(|| {
            let mut g = group(&theme);
            if let Some(w) = warning {
                g = g.border_color(theme.warning).child(warning_banner(w.short, w.detail, &theme));
            }
            if needs_perm {
                g = g.border_color(theme.warning).child(
                    v_flex()
                        .px_4()
                        .py_3()
                        .gap_1()
                        .child(status_item(theme.warning, "还差系统权限：其他设备现在还控制不了这台电脑".into()))
                        .child(div().text_sm().text_color(theme.muted_foreground).child(if cfg!(target_os = "macos") {
                            "点「打开系统设置」，在列表里找到 uulan，把开关打开。打开「屏幕录制」后，要重新打开 uulan 才生效。"
                        } else {
                            "点下面的按钮允许。"
                        })),
                );
            }
            for (i, p) in perms.iter().enumerate() {
                let state: AnyElement = if p.granted {
                    div().text_sm().text_color(theme.success).child(format!("✓ {}", p.done)).into_any_element()
                } else {
                    Button::new(("perm-open", i))
                        .when(warning.is_some() && p.warning.is_some(), |b| b.primary())
                        .when(warning.is_none() || p.warning.is_none(), |b| b.outline())
                        .small()
                        .label(p.action)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(h) = this.state.read(cx).platform.host.clone() {
                                h.open_permission_settings(i);
                            }
                        }))
                        .into_any_element()
                };
                let desc = (!p.granted).then(|| SharedString::from(p.hint.to_string()));
                g = g.child(setting_row(p.name, desc, state, i == 0 && !needs_perm && warning.is_none(), &theme));
            }
            #[cfg(target_os = "macos")]
            if needs_perm {
                g = g.child(
                    h_flex()
                        .px_4()
                        .py_3()
                        .gap_6()
                        .justify_between()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(div().text_sm().text_color(theme.muted_foreground).child("都打开以后："))
                        .child(
                            Button::new("perm-relaunch")
                                .primary()
                                .small()
                                .label("重新打开 uulan")
                                .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, cx| s.relaunch(cx)))),
                        ),
                );
            }
            v_flex()
                .gap_2()
                .child(section("系统权限", &theme))
                .child(g)
                .when(cfg!(target_os = "macos"), |c| {
                    c.child(div().text_sm().text_color(theme.muted_foreground).child(
                        "权限给的是启动 uulan 的程序：从终端启动时是「终端」。改了屏幕录制权限要重新打开 uulan 才生效。",
                    ))
                })
                .when(cfg!(windows), |c| {
                    c.child(div().text_sm().text_color(theme.muted_foreground).child(
                        "系统服务以 SYSTEM 身份在这台电脑上运行被控端，安装时 Windows 会请求管理员授权；装好后 uulan 会自动重启一次。",
                    ))
                })
                .into_any_element()
        });
        let (perm_top, perm_bottom) =
            if needs_perm || warning.is_some() { (perm_block, None) } else { (None, perm_block) };
        let privacy = self.privacy_block(cx);
        let web = self.web_block(cx);
        v_flex()
            .gap_5()
            .child(page_header("本机", "让其他设备控制这台电脑", None, &theme))
            .children(perm_top)
            .child(
                group(&theme)
                    .child(setting_row(
                        "允许其他设备控制这台电脑",
                        Some("对方在 uulan 的设备列表里会看到这台电脑，输入下面的密码即可连接。".into()),
                        Switch::new("host-enabled").checked(on).on_click(cx.listener(|this, c: &bool, _, cx| {
                            let c = *c;
                            this.state.update(cx, |s, cx| s.set_host_enabled(c, cx));
                        })),
                        true,
                        &theme,
                    ))
                    .child(
                        v_flex()
                            .px_4()
                            .py_3()
                            .gap_1()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_sm()
                            .child(status)
                            .children(error.map(|e| div().text_color(theme.danger).child(e))),
                    ),
            )
            .child(
                v_flex().gap_2().child(section("连接信息", &theme)).child(
                    group(&theme)
                        .child(info_row("设备名", div().child(name), true, &theme))
                        .child(info_row("地址", v_flex().gap_1().children(addr_rows), false, &theme))
                        .child(info_row(
                            "端口",
                            div().text_sm().child(format!("TCP {port} / UDP {}（发现 {}）", port + 1, port + 2)),
                            false,
                            &theme,
                        ))
                        .child(info_row("密码", pw_row, false, &theme)),
                ),
            )
            .children(web)
            .child(privacy)
            .children(perm_bottom)
            .child(div().text_sm().text_color(theme.muted_foreground).child(if cfg!(windows) {
                "第一次开启时 Windows 防火墙可能会询问是否允许 uulan 访问网络，请勾选「专用网络」并允许。"
            } else {
                "对方连不上时，检查 系统设置 › 网络 › 防火墙 是否阻止了传入连接。"
            }))
            .into_any_element()
    }

    /// 网页控制: the switch, and where to go with a browser while it is on.
    fn web_block(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let s = self.state.read(cx);
        if !s.platform.host.as_ref().is_some_and(|h| h.has_web()) {
            return None;
        }
        let (wanted, port, error, host_on) = (s.cfg.host.web, s.host_web, s.host_web_error.clone(), s.host_on);
        let mut g = group(&theme).child(setting_row(
            "允许用浏览器控制这台电脑",
            Some("手机、平板或别的电脑不用装 uulan，在浏览器里打开网址、输入上面的密码就能控制。打开网页的设备还能经过这台电脑，连接同一局域网里其他开着 uulan 的电脑（同样要输入那台的密码）。".into()),
            Switch::new("host-web").checked(wanted).on_click(cx.listener(|this, c: &bool, _, cx| {
                let c = *c;
                this.state.update(cx, |s, cx| s.set_host_web(c, cx));
            })),
            true,
            &theme,
        ));
        if let Some(port) = port {
            let urls = s.local_addresses().into_iter().map(|(a, kind)| (format!("https://{a}:{port}"), kind)).collect::<Vec<_>>();
            let rows = urls.into_iter().enumerate().map(|(i, (url, kind))| {
                let copied = url.clone();
                h_flex()
                    .gap_2()
                    .child(div().font_family(theme.mono_font_family.clone()).text_sm().child(url))
                    .when(!kind.is_empty(), |d| d.child(tag(kind, &theme)))
                    .child(
                        Button::new(("web-copy", i))
                            .icon(IconName::Copy)
                            .ghost()
                            .xsmall()
                            .tooltip("复制网址")
                            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))),
                    )
            });
            g = g.child(info_row("网址", v_flex().gap_1().children(rows), false, &theme)).child(
                div().px_4().py_3().border_t_1().border_color(theme.border).text_sm().text_color(theme.muted_foreground).child(
                    "第一次打开时，浏览器会说连接不安全：证书是这台电脑自己生成的，没有机构担保。点「高级」，再选继续访问即可；画面和操作都是加密传输的。",
                ),
            );
        } else if let Some(why) = error {
            g = g.child(div().px_4().py_3().border_t_1().border_color(theme.border).text_sm().text_color(theme.danger).child(why));
        } else if wanted && !host_on {
            g = g.child(
                div()
                    .px_4()
                    .py_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("先打开上面的「允许其他设备控制这台电脑」。"),
            );
        }
        Some(v_flex().gap_2().child(section("网页控制", &theme)).child(g).into_any_element())
    }

    fn settings_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let s = self.state.read(cx);
        let theme = cx.theme().clone();
        let st = s.cfg.settings.clone();
        let ui = s.cfg.ui.clone();
        // Changed while sessions run: for the next connection (each session keeps its own).
        let in_session = !s.running.is_empty();
        let (autostart_on, autostart_busy, autostart_error) = (s.autostart, s.autostart_busy, s.autostart_error.clone());
        type Set = fn(&mut uulan_core::config::Config, bool);
        let toggle = |id: &'static str, label: &'static str, tip: &'static str, value: bool, set: Set, first: bool, cx: &mut Context<Self>| {
            setting_row(
                label,
                Some(tip.into()),
                Switch::new(id).checked(value).small().on_click(cx.listener(move |this, c: &bool, _, cx| {
                    let c = *c;
                    this.state.update(cx, |s, cx| {
                        set(&mut s.cfg, c);
                        s.save();
                        cx.notify();
                    });
                })),
                first,
                &theme,
            )
        };
        let appearance_ix = Appearance::ALL.iter().position(|a| *a == ui.appearance);
        let appearance = segmented(
            "appearance-choice",
            Appearance::ALL.iter().map(|a| a.label().to_string()).collect(),
            appearance_ix,
            false,
            &theme,
            cx.listener(|this, ix: &usize, _, cx| {
                if let Some(a) = Appearance::ALL.get(*ix) {
                    this.set_appearance(*a, cx);
                }
            }),
        );
        let chroma_no_hevc = s.hevc == Some(false);
        let chroma_h264 = st.codec == CodecPref::H264;
        let chroma_regions_only = st.composes_regions() && (chroma_no_hevc || chroma_h264);
        let chroma_disabled = !chroma_regions_only && (chroma_no_hevc || chroma_h264);
        let chroma_tip = if chroma_regions_only {
            "控制 Mac 时由局部更新传 4:4:4，不挑编码；控制 Windows 需要 H.265 (HEVC)，否则自动回退 4:2:0"
        } else if chroma_no_hevc {
            "这台电脑不支持 HEVC 硬件解码，无法开启 4:4:4"
        } else if chroma_h264 {
            "当前在「设备」页选择了 H.264，仅 H.265 (HEVC) 支持 4:4:4"
        } else {
            "开启后局域网小字与代码边缘更锐利，需双方硬件支持；不支持时自动回退 4:2:0"
        };
        let key_map = self.key_map_rows(st.keys(), &theme, cx);
        let fullscreen_tip = if cfg!(target_os = "macos") {
            "连接后直接无边框全屏（⌃⌥⇧F 切换）"
        } else {
            "连接后直接无边框全屏（Ctrl+Alt+Shift+F 切换）"
        };
        let toolbar_tip = if cfg!(target_os = "macos") {
            "屏幕边上的小按钮，点一下打开控制中心；不用时只露出一小片边，可以拖到任意一边（⌃⌥⇧T）"
        } else {
            "屏幕边上的小按钮，点一下打开控制中心；不用时只露出一小片边，可以拖到任意一边（Ctrl+Alt+Shift+T）"
        };
        let privacy_img = self.privacy_image_row(false, &theme, cx);
        let transport_ix = VideoTransport::ALL.iter().position(|t| *t == st.video_transport);
        let transport = segmented(
            "video-transport-choice",
            VideoTransport::ALL.iter().map(|t| t.label().to_string()).collect(),
            transport_ix,
            false,
            &theme,
            cx.listener(|this, ix: &usize, _, cx| {
                if let Some(t) = VideoTransport::ALL.get(*ix) {
                    let t = *t;
                    this.state.update(cx, |s, cx| {
                        s.cfg.settings.video_transport = t;
                        s.save();
                        cx.notify();
                    });
                }
            }),
        );
        let save_dir = self.save_dir_row(&theme, cx);
        let autostart = autostart_on.map(|on| {
            let tip = match &autostart_error {
                Some(e) => e.clone(),
                None if cfg!(target_os = "macos") => "登录 Mac 后在菜单栏里启动 uulan，不打开主窗口".to_string(),
                None => "登录 Windows 后在托盘里启动 uulan，不打开主窗口；改动时 Windows 可能请求管理员授权".to_string(),
            };
            setting_row(
                "开机启动",
                Some(tip.into()),
                Switch::new("autostart").checked(on).small().disabled(autostart_busy).on_click(cx.listener(
                    |this, c: &bool, _, cx| {
                        let c = *c;
                        this.state.update(cx, |s, cx| s.set_autostart(c, cx));
                    },
                )),
                false,
                &theme,
            )
        });
        v_flex()
            .gap_5()
            .child(page_header(
                "设置",
                if in_session { "保存在本机，从下次连接起生效：正在进行的会话在它的控制中心里改" } else { "保存在本机，下次启动沿用" },
                None,
                &theme,
            ))
            .child(
                v_flex().gap_2().child(section("外观", &theme)).child(group(&theme).child(setting_row(
                    "主题",
                    Some("浅色或深色；跟随系统时随系统设置自动切换".into()),
                    appearance,
                    true,
                    &theme,
                ))),
            )
            .child(
                v_flex().gap_2().child(section_with_hint("远程会话", "下次连接生效；会话中在标题栏或控制中心里改，改完一样会保存", &theme)).child(
                    group(&theme)
                        .child(toggle("audio", "声音", "播放对方电脑的声音（48 kHz 立体声）", st.audio, |c, v| c.settings.audio = v, true, cx))
                        .child(setting_row(
                            "视频传输",
                            Some("自动：默认 UDP，遇跨网 UDP 限速自动热切 TCP（音频/鼠标仍走 UDP）".into()),
                            transport,
                            false,
                            &theme,
                        ))
                        .child(toggle("clipboard", "剪贴板同步", "两边复制的文本与文件自动同步", st.clipboard, |c, v| c.settings.clipboard = v, false, cx))
                        .child(setting_row(
                            "4:4:4 清晰文字（办公/代码）",
                            Some(chroma_tip.into()),
                            Switch::new("chroma_444")
                                .checked(st.chroma_444 && !chroma_no_hevc && !chroma_h264)
                                .small()
                                .disabled(chroma_disabled)
                                .on_click(cx.listener(|this, c: &bool, _, cx| {
                                    let c = *c;
                                    this.state.update(cx, |s, cx| {
                                        s.cfg.settings.chroma_444 = c;
                                        s.save();
                                        cx.notify();
                                    });
                                })),
                            false,
                            &theme,
                        ))
                        .child(toggle("fullscreen", "全屏启动", fullscreen_tip, st.fullscreen, |c, v| c.settings.fullscreen = v, false, cx))
                        .when(cfg!(windows), |g| {
                            g.child(toggle(
                                "vsync",
                                "垂直同步",
                                "画面无撕裂，但多 0–1 帧延迟；默认关闭以获得最低延迟",
                                st.vsync,
                                |c, v| c.settings.vsync = v,
                                false,
                                cx,
                            ))
                        })
                        .child(toggle(
                            "cursor",
                            "光标画进视频",
                            "默认用本地光标，鼠标手感不受视频延迟影响；打开后显示对方画面里的光标",
                            st.cursor_in_video,
                            |c, v| c.settings.cursor_in_video = v,
                            false,
                            cx,
                        ))
                        .child(setting_row(
                            "传输分辨率上限",
                            Some("默认按对方屏幕的原尺寸传，窗口比它小时按窗口大小。对方的显卡编码 4K 太慢、帧率上不去时可以限制".into()),
                            Select::new(&self.resolution).w(px(210.)),
                            false,
                            &theme,
                        ))
                        .child(toggle(
                            "stats",
                            "显示统计",
                            "帧率、码率、网络延迟等：窗口模式在标题栏，全屏时在右下角的半透明浮层",
                            st.show_stats,
                            |c, v| c.settings.show_stats = v,
                            false,
                            cx,
                        ))
                        .child(toggle("toolbar", "全屏时显示悬浮按钮", toolbar_tip, st.show_toolbar, |c, v| c.settings.show_toolbar = v, false, cx))
                        .child(privacy_img),
                ),
            )
            .child(key_map)
            .child(
                v_flex()
                    .gap_2()
                    .child(section_with_hint("收到的文件", "对方发来的和从对方下载的，控制和被控时都放在这里", &theme))
                    .child(group(&theme).child(save_dir)),
            )
            .child(
                v_flex().gap_2().child(section("程序", &theme)).child(
                    group(&theme)
                        .child(toggle(
                            "tray",
                            "关闭窗口时留在托盘",
                            "关掉主窗口后仍可被控、可从托盘图标打开",
                            ui.close_to_tray,
                            |c, v| c.ui.close_to_tray = v,
                            true,
                            cx,
                        ))
                        .child(toggle(
                            "hide",
                            "会话开始后最小化主窗口",
                            "断开后自动回来",
                            ui.hide_during_session,
                            |c, v| c.ui.hide_during_session = v,
                            false,
                            cx,
                        ))
                        .children(autostart),
                ),
            )
            .into_any_element()
    }

    /// 按键映射: what each modifier key here is on a computer of the other kind, one to one.
    fn key_map_rows(&self, keys: KeyMap, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let (here, there, hint) = if cfg!(target_os = "macos") {
            (OS_MAC, OS_WINDOWS, "控制 Windows 时，这台 Mac 的修饰键对应对方的哪个键")
        } else {
            (OS_WINDOWS, OS_MAC, "控制 Mac 时，这台电脑的修饰键对应对方的哪个键")
        };
        let mut rows = group(theme);
        for (i, key) in ModKey::ALL.into_iter().enumerate() {
            let choice = segmented(
                ["key-ctrl", "key-alt", "key-win"][i],
                ModKey::ALL.iter().map(|k| k.name(there).to_string()).collect(),
                ModKey::ALL.iter().position(|k| *k == keys.get(key)),
                false,
                theme,
                cx.listener(move |this, ix: &usize, _, cx| {
                    let Some(to) = ModKey::ALL.get(*ix).copied() else { return };
                    this.set_key_map(cx, |keys| keys.set(key, to));
                }),
            );
            let tip = match (key, keys == KeyMap::default()) {
                (ModKey::Ctrl, true) if cfg!(windows) => Some("Ctrl+C/V/Z 就是对方的 ⌘C/V/Z".into()),
                (ModKey::Win, true) if cfg!(target_os = "macos") => Some("⌘C/V/Z 就是对方的 Ctrl+C/V/Z".into()),
                _ => None,
            };
            rows = rows.child(setting_row(format!("{} 键", key.name(here)), tip, choice, i == 0, theme));
        }
        let reset = Button::new("reset-keys")
            .label("还原默认按键")
            .small()
            .disabled(keys == KeyMap::default())
            .on_click(cx.listener(|this, _, _, cx| this.set_key_map(cx, |keys| *keys = KeyMap::default())));
        rows = rows.child(setting_row(
            "一一对应",
            Some("改了一个键，原来占用它的键会自动换过来，不会有两个键变成同一个".into()),
            reset,
            false,
            theme,
        ));
        v_flex().gap_2().child(section_with_hint("按键映射", hint, theme)).child(rows)
    }

    fn set_key_map(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut KeyMap)) {
        self.state.update(cx, |s, cx| {
            let mut keys = s.cfg.settings.keys();
            change(&mut keys);
            s.cfg.settings.set_keys(keys);
            s.save();
            cx.notify();
        });
    }

    fn about_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let dir = uulan_core::config::data_dir().map(|d| d.display().to_string()).unwrap_or_default();
        let keys = [
            ('F', "全屏 / 退出全屏"),
            ('G', "游戏模式（锁定鼠标，发送相对位移）"),
            ('O', "打开控制中心"),
            ('D', "切换下一个屏幕"),
            ('T', "显示 / 隐藏全屏悬浮按钮"),
            ('S', "显示统计"),
            ('M', "最小化"),
            ('Q', "断开"),
        ];
        let mut shortcuts = group(&theme);
        for (i, (k, d)) in keys.iter().enumerate() {
            // Mac writes a shortcut as one key cap (⌃⌥⇧F), Windows as one per key.
            let caps: Vec<String> =
                if cfg!(target_os = "macos") { vec![format!("⌃⌥⇧{k}")] } else { ["Ctrl", "Alt", "Shift", &k.to_string()].map(String::from).to_vec() };
            let combo = h_flex().gap_1().children(caps.into_iter().map(|c| kbd(c, &theme)));
            shortcuts = shortcuts.child(
                h_flex()
                    .px_4()
                    .py_2()
                    .justify_between()
                    .when(i > 0, |d| d.border_t_1().border_color(theme.border))
                    .child(div().text_sm().child(*d))
                    .child(combo),
            );
        }
        v_flex()
            .gap_5()
            .child(page_header(
                "关于",
                "局域网低延迟远程桌面",
                None,
                &theme,
            ))
            .child(
                group(&theme).child(
                    v_flex()
                        .px_4()
                        .py_3()
                        .gap_0p5()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("uulan {}", app_version())))
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child(format!("协议 v{}  ·  {}", uulan_core::proto::VERSION, if cfg!(target_os = "macos") { "macOS" } else { "Windows" })),
                        ),
                ),
            )
            .child(v_flex().gap_2().child(section("更新", &theme)).child(group(&theme).child(self.update_row(cx))))
            .child(v_flex().gap_2().child(section("远程窗口快捷键", &theme)).child(shortcuts))
            .child(
                v_flex().gap_2().child(section("配置和日志", &theme)).child(
                    group(&theme)
                        .child(
                            h_flex()
                                .px_4()
                                .py_2()
                                .gap_2()
                                .justify_between()
                                .child(div().text_sm().font_family(theme.mono_font_family.clone()).child(dir.clone()))
                                .child(
                                    Button::new("copy-dir")
                                        .icon(IconName::Copy)
                                        .ghost()
                                        .xsmall()
                                        .tooltip("复制路径")
                                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(dir.clone()))),
                                ),
                        )
                        .child(self.log_export_row(cx)),
                ),
            )
            .into_any_element()
    }

    /// 关于 → 配置和日志: everything for a bug report in one zip, shown in Explorer / Finder.
    fn log_export_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let export = self.state.read(cx).log_export.clone();
        let running = matches!(export, LogExport::Running);
        let hint = if cfg!(target_os = "macos") {
            "把日志和这台 Mac 的系统信息打包成一个 zip，放进「下载」文件夹。遇到问题时把它发给开发者，里面没有密码。"
        } else {
            "把日志和这台电脑的系统、显卡、编码器信息打包成一个 zip，放到桌面。遇到问题时把它发给开发者，里面没有密码。"
        };
        let result = match export {
            LogExport::Done(p) => Some((false, format!("已保存：{}", p.display()), Some(p))),
            LogExport::Failed(e) => Some((true, format!("导出失败：{e}"), None)),
            LogExport::Idle | LogExport::Running => None,
        };
        v_flex()
            .px_4()
            .py_3()
            .gap_2()
            .border_t_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_6()
                    .justify_between()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(0.))
                            .gap_0p5()
                            .child(div().child("导出日志"))
                            .child(div().text_sm().text_color(theme.muted_foreground).child(hint)),
                    )
                    .child(
                        Button::new("export-logs")
                            .icon(IconName::FileText)
                            .label(if running { "正在导出" } else { "导出日志" })
                            .small()
                            .loading(running)
                            .disabled(running)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.export_logs();
                                    cx.notify();
                                })
                            })),
                    ),
            )
            .when_some(result, |d, (err, text, path)| {
                d.child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_sm()
                                .text_color(if err { theme.danger } else { theme.success })
                                .child(text),
                        )
                        .when_some(path, |d, p| {
                            d.child(
                                Button::new("reveal-logs")
                                    .icon(IconName::FolderOpen)
                                    .label(if cfg!(target_os = "macos") { "在访达中显示" } else { "在文件夹中显示" })
                                    .ghost()
                                    .xsmall()
                                    .on_click(move |_, _, cx| cx.reveal_path(&p)),
                            )
                        }),
                )
            })
    }
}

fn install_button_label(stage: &crate::update::InstallStage, can_install: bool) -> &'static str {
    if !can_install {
        return "前往下载";
    }
    match stage {
        crate::update::InstallStage::Downloading => "正在下载…",
        crate::update::InstallStage::Verifying => "正在校验…",
        crate::update::InstallStage::Launching => "正在启动安装…",
        crate::update::InstallStage::Launched(_) => "重新启动安装",
        crate::update::InstallStage::Idle | crate::update::InstallStage::Error(_) => "立即更新",
    }
}

impl MainView {
    /// On top of every page while a newer version is offered (not skipped, not closed).
    fn update_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (u, stage) = {
            let s = self.state.read(cx);
            (s.update_banner()?.clone(), s.update.install.clone())
        };
        let theme = cx.theme().clone();
        let can_install = crate::update::can_auto_install(&u);
        let busy = stage.is_busy();
        let title = if u.nightly { format!("有新的测试版（{}）", u.version) } else { format!("uulan 有新版本 {}", u.version) };
        let mut detail = format!("当前是 {}", app_version());
        if !u.date.is_empty() {
            detail += &format!("，新版 {} 发布", u.date);
        }
        if can_install {
            detail += "。点击「立即更新」会自动下载校验并启动安装程序，设置和连接过的电脑都会保留。";
        } else {
            detail += &format!("。到 GitHub 下载 {} 安装就行，设置和连接过的电脑都会保留。", crate::update::asset(&u));
        }
        let feedback = match &stage {
            crate::update::InstallStage::Launched(msg) => Some((msg.clone(), theme.success)),
            crate::update::InstallStage::Error(e) => Some((e.clone(), theme.danger)),
            _ => None,
        };
        let banner = h_flex()
            .items_start()
            .gap_3()
            .px_4()
            .py_3()
            .rounded(px(7.))
            .border_1()
            .border_color(theme.primary.opacity(0.3))
            .bg(theme.primary.opacity(0.07))
            .child(div().pt(px(2.)).child(Icon::new(IconName::ArrowUp).text_color(theme.primary)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(detail))
                    .when_some(feedback, |d, (text, color)| {
                        d.child(div().text_sm().text_color(color).child(text))
                    })
                    .child(
                        h_flex()
                            .pt_1()
                            .gap_2()
                            .child(
                                Button::new("update-install")
                                    .primary()
                                    .small()
                                    .icon(if can_install { IconName::ArrowUp } else { IconName::ExternalLink })
                                    .label(install_button_label(&stage, can_install))
                                    .loading(busy)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.state.update(cx, |s, cx| {
                                            if can_install {
                                                s.install_update(cx);
                                            } else {
                                                s.open_update(cx);
                                            }
                                        })
                                    })),
                            )
                            .when(can_install, |d| {
                                d.child(
                                    Button::new("update-open")
                                        .ghost()
                                        .small()
                                        .icon(IconName::ExternalLink)
                                        .label("发布页")
                                        .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, cx| s.open_update(cx)))),
                                )
                            })
                            .child(
                                Button::new("update-skip")
                                    .ghost()
                                    .small()
                                    .label("跳过这个版本")
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, cx| s.skip_update(cx)))),
                            ),
                    ),
            )
            .child(
                Button::new("update-later")
                    .icon(IconName::Close)
                    .ghost()
                    .xsmall()
                    .tooltip("稍后再说")
                    .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, cx| s.dismiss_update(cx)))),
            );
        Some(banner.into_any_element())
    }

    /// 关于 → 更新: the latest check's answer, checking by hand, and the one-click update button.
    fn update_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = self.state.read(cx);
        let st = s.update.clone();
        let skipped = st.found.as_ref().is_some_and(|u| u.version == s.cfg.ui.skipped_update);
        let can_install = st.found.as_ref().is_some_and(crate::update::can_auto_install);
        let busy = st.install.is_busy();
        let (status, color) = if st.checking {
            ("正在检查…".to_string(), theme.muted_foreground)
        } else if let Some(u) = &st.found {
            let date = if u.date.is_empty() { String::new() } else { format!("（{} 发布）", u.date) };
            (format!("有新版本 {}{date}{}", u.label(), if skipped { "，已跳过" } else { "" }), theme.primary)
        } else if let Some(e) = &st.error {
            (format!("检查失败：{e}"), theme.danger)
        } else if st.checked_at.is_some() {
            ("已是最新版本".to_string(), theme.success)
        } else {
            ("还没检查过".to_string(), theme.muted_foreground)
        };
        let check_err = (st.found.is_some()).then(|| st.error.clone()).flatten();
        let feedback = match &st.install {
            crate::update::InstallStage::Launched(msg) => Some((msg.clone(), theme.success)),
            crate::update::InstallStage::Error(e) => Some((e.clone(), theme.danger)),
            _ => None,
        };
        let notes = st.found.as_ref().map(|u| u.notes.clone()).unwrap_or_default();
        let found = st.found.is_some();
        let checking = st.checking;
        let stage = st.install;
        v_flex().px_4().py_3().gap_2().child(
            h_flex()
                .gap_6()
                .justify_between()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(0.))
                        .gap_0p5()
                        .child(div().text_color(color).child(status))
                        .when_some(check_err, |d, e| {
                            d.child(div().text_sm().text_color(theme.danger).child(format!("最近检查失败：{e}")))
                        })
                        .children(notes.into_iter().map(|n| div().text_sm().child(format!("· {n}"))))
                        .when_some(feedback, |d, (text, color)| {
                            d.child(div().text_sm().text_color(color).child(text))
                        })
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child("启动后和之后每 6 小时在后台查一次 GitHub 上的发布，只读版本号，不发送本机的任何信息。"),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .flex_none()
                        .when(found, |d| {
                            d.child(
                                Button::new("about-update-install")
                                    .primary()
                                    .small()
                                    .icon(if can_install { IconName::ArrowUp } else { IconName::ExternalLink })
                                    .label(install_button_label(&stage, can_install))
                                    .loading(busy)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.state.update(cx, |s, cx| {
                                            if can_install {
                                                s.install_update(cx);
                                            } else {
                                                s.open_update(cx);
                                            }
                                        })
                                    })),
                            )
                            .when(can_install, |d| {
                                d.child(
                                    Button::new("about-update-open")
                                        .ghost()
                                        .small()
                                        .icon(IconName::ExternalLink)
                                        .label("发布页")
                                        .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, cx| s.open_update(cx)))),
                                )
                            })
                        })
                        .child(
                            Button::new("check-updates")
                                .icon(IconName::RefreshCw)
                                .label(if checking { "正在检查" } else { "检查更新" })
                                .small()
                                .when(found, |b| b.ghost())
                                .loading(checking)
                                .disabled(checking || busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.check_updates();
                                        cx.notify();
                                    })
                                })),
                        ),
                ),
        )
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        let page = self.state.read(cx).page;
        let content = match page {
            Page::Devices => self.devices_page(cx),
            Page::Screen => self.screen_page(cx),
            Page::Host => self.host_page(cx),
            Page::Settings => self.settings_page(cx),
            Page::About => self.about_page(cx),
        };
        let banner = self.update_banner(cx);
        let theme = cx.theme().clone();
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(self.title_bar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .child(self.sidebar(cx))
                    .child(
                        div()
                            .id("content")
                            .flex_1()
                            .h_full()
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .w_full()
                                    .max_w(px(720.))
                                    .mx_auto()
                                    .px_6()
                                    .pt_5()
                                    .pb_8()
                                    .gap_5()
                                    .children(banner)
                                    .child(content),
                            ),
                    ),
            )
            .child(self.status_bar(cx))
    }
}

// ---------------------------------------------------------------- small pieces

fn page_name(p: Page) -> &'static str {
    match p {
        Page::Devices => "设备",
        Page::Screen => "副屏",
        Page::Host => "本机",
        Page::Settings => "设置",
        Page::About => "关于",
    }
}

/// Segmented choice (a track with the picked option raised), like Zed's toggle groups.
fn segmented(
    id: &'static str,
    items: Vec<String>,
    picked: Option<usize>,
    disabled: bool,
    theme: &Theme,
    on_pick: impl Fn(&usize, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let on_pick = std::rc::Rc::new(on_pick);
    let chip = if theme.is_dark() { theme.secondary_active } else { theme.popover };
    h_flex()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(6.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.muted)
        .when(disabled, |d| d.opacity(0.55))
        .children(items.into_iter().enumerate().map(|(i, label)| {
            let sel = picked == Some(i);
            let f = on_pick.clone();
            div()
                .id((id, i))
                .h(px(24.))
                .px_2p5()
                .flex()
                .items_center()
                .rounded(px(4.))
                .text_sm()
                .map(|d| {
                    if sel {
                        d.bg(chip).text_color(theme.foreground).shadow_xs()
                    } else {
                        d.text_color(theme.muted_foreground)
                    }
                })
                .when(!sel && !disabled, |d| {
                    d.cursor_pointer()
                        .hover(|d| d.text_color(theme.foreground))
                        .on_click(move |_, window, cx| f(&i, window, cx))
                })
                .child(label)
        }))
}

fn page_header(title: &'static str, desc: &'static str, action: Option<AnyElement>, theme: &Theme) -> impl IntoElement {
    h_flex()
        .justify_between()
        .items_end()
        .child(
            v_flex()
                .gap_0p5()
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_sm().text_color(theme.muted_foreground).child(desc)),
        )
        .children(action)
}

/// The privacy screen's picture for the 设置 page, read from the data folder (None: black).
fn privacy_preview() -> Option<Arc<Image>> {
    let bytes = std::fs::read(uulan_core::config::privacy_image_path()?).ok()?;
    let format = match uulan_core::config::picture_kind(&bytes)? {
        "png" => ImageFormat::Png,
        "jpeg" => ImageFormat::Jpeg,
        "bmp" => ImageFormat::Bmp,
        "gif" => ImageFormat::Gif,
        _ => ImageFormat::Tiff,
    };
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

fn img_el(i: Arc<Image>) -> Img {
    img(ImageSource::Image(i))
}

fn section(t: &'static str, theme: &Theme) -> impl IntoElement {
    div().px_1().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground).child(t)
}

fn section_with_hint(t: &'static str, hint: &'static str, theme: &Theme) -> impl IntoElement {
    h_flex()
        .px_1()
        .gap_2()
        .items_baseline()
        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground).child(t))
        .child(div().text_size(px(12.)).text_color(theme.muted_foreground.opacity(0.75)).child(hint))
}

/// A bordered box of rows (settings, form).
fn group(theme: &Theme) -> Div {
    v_flex().rounded(px(8.)).border_1().border_color(theme.border).bg(theme.colors.list)
}

/// A group for a list: rows get their own rounded highlight.
fn list_group(theme: &Theme) -> Div {
    group(theme).p_1().gap_px()
}

fn list_row(id: impl Into<ElementId>, selected: bool, theme: &Theme) -> Stateful<Div> {
    h_flex()
        .id(id.into())
        .gap_3()
        .px_3()
        .py_2()
        .rounded(px(6.))
        .cursor_pointer()
        .map(|d| if selected { d.bg(theme.list_active) } else { d.hover(|d| d.bg(theme.list_hover)) })
}

/// Title (and description) on the left, a control on the right; a divider above unless first.
fn setting_row(
    title: impl Into<SharedString>,
    desc: Option<SharedString>,
    control: impl IntoElement,
    first: bool,
    theme: &Theme,
) -> impl IntoElement {
    h_flex()
        .px_4()
        .py_3()
        .gap_6()
        .justify_between()
        .when(!first, |d| d.border_t_1().border_color(theme.border))
        .child(
            v_flex()
                .flex_1()
                .min_w(px(0.))
                .gap_0p5()
                .child(div().child(title.into()))
                .children(desc.map(|t| div().text_sm().text_color(theme.muted_foreground).child(t))),
        )
        .child(div().flex_none().child(control))
}

/// Label on the left (fixed width), value next to it; a divider above unless first.
fn info_row(label: &'static str, value: impl IntoElement, first: bool, theme: &Theme) -> impl IntoElement {
    h_flex()
        .px_4()
        .py_2p5()
        .gap_4()
        .when(!first, |d| d.border_t_1().border_color(theme.border))
        .child(div().w(px(LABEL_W)).flex_none().text_sm().text_color(theme.muted_foreground).child(label))
        .child(value)
}

fn form_row(label: &'static str, field: impl IntoElement, theme: &Theme) -> impl IntoElement {
    h_flex()
        .gap_4()
        .items_center()
        .child(div().w(px(LABEL_W)).flex_none().text_sm().text_color(theme.muted_foreground).child(label))
        .child(field)
}

fn dot(c: Hsla) -> impl IntoElement {
    div().size(px(7.)).flex_none().rounded_full().bg(c)
}

/// The head of a group whose setting is missing and matters (Permission::warning).
fn warning_banner(title: &'static str, detail: &'static str, theme: &Theme) -> impl IntoElement {
    h_flex()
        .items_start()
        .gap_3()
        .px_4()
        .py_3()
        .rounded_t(px(7.))
        .bg(theme.warning.opacity(0.12))
        .child(div().pt(px(2.)).child(Icon::new(IconName::TriangleAlert).text_color(theme.warning)))
        .child(
            v_flex()
                .flex_1()
                .min_w(px(0.))
                .gap_1()
                .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme.warning).child(title))
                .child(div().text_sm().text_color(theme.foreground).child(detail)),
        )
}

fn status_item(c: Hsla, text: String) -> impl IntoElement {
    h_flex().gap_1p5().child(dot(c)).child(text)
}

fn tag(text: &'static str, theme: &Theme) -> impl IntoElement {
    div()
        .px_1p5()
        .rounded(px(4.))
        .text_size(px(11.))
        .bg(theme.muted)
        .border_1()
        .border_color(theme.border)
        .text_color(theme.muted_foreground)
        .child(text)
}

fn kbd(text: String, theme: &Theme) -> impl IntoElement {
    div()
        .min_w(px(20.))
        .h(px(20.))
        .px_1p5()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.muted)
        .text_size(px(12.))
        .text_color(theme.muted_foreground)
        .child(text)
}

fn card_text(title: String, sub: String, os: &'static str, online: bool, theme: &Theme) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_w(px(0.))
        .gap_0p5()
        .child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if online { theme.foreground } else { theme.muted_foreground })
                        .child(title),
                )
                .when(!os.is_empty(), |d| d.child(tag(os, theme))),
        )
        .child(div().text_sm().text_color(theme.muted_foreground).child(sub))
}

fn format_app_version(pkg: &str, nightly_sha: Option<&str>) -> String {
    match nightly_sha.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sha) => format!("{pkg}-nightly ({sha})"),
        None => pkg.to_string(),
    }
}

/// This build's version: "0.4.0", or "0.4.0-nightly (abc1234)" from CI's nightly builds.
pub(crate) fn app_version() -> String {
    format_app_version(env!("CARGO_PKG_VERSION"), option_env!("UULAN_NIGHTLY_SHA"))
}

#[cfg(test)]
mod tests {
    use super::format_app_version;

    #[test]
    fn app_version_formats_release_and_nightly() {
        assert_eq!(format_app_version("0.4.0", None), "0.4.0");
        assert_eq!(format_app_version("0.4.0", Some("")), "0.4.0");
        assert_eq!(format_app_version("0.4.0", Some("  ")), "0.4.0");
        assert_eq!(format_app_version("0.4.0", Some("c103bfa")), "0.4.0-nightly (c103bfa)");
    }
}
