//! Renders every page of the main window offscreen (macOS Metal) and saves PNGs, so the UI can
//! be checked without opening a window:
//!   cargo run -p uulan-ui --features preview --bin ui-preview -- OUT_DIR

use gpui_kit::test::TestWindowExt;
use gpui_kit::*;
use uulan_core::config::{Appearance, Config, SavedHost};
use uulan_core::discovery::Found;
use uulan_core::proto::{DisplayInfo, OS_MAC, OS_WINDOWS};
use uulan_core::second_screen::{Peer, Shown, Side};
use uulan_ui::{AppState, MainView, Page, Platform};
use std::sync::Arc;

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    // What is clicked here must not end up in the settings of the uulan on this computer.
    uulan_core::config::set_config_dir(out.clone().into());
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(uulan_ui::AppAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        uulan_ui::theme_init(cx);
    });
    let platform = Platform {
        device_name: "DESKTOP-PC".into(),
        os: OS_WINDOWS,
        hevc_available: Arc::new(|| true),
        run_session: Arc::new(|req, _| uulan_core::session::SessionEnd {
            settings: req.settings,
            display_id: 0,
            host_name: None,
            host_id: None,
            displays: Vec::new(),
            host_os: None,
            error: None,
        }),
        host: Some(Arc::new(FakeHost)),
        session_command: None,
        diagnostics: Arc::new(uulan_ui::Diagnostics::default),
    };
    let mut cfg = Config::default();
    cfg.host.password = "735102".into();
    cfg.hosts.push(SavedHost {
        addr: "192.168.1.20".into(),
        port: 47800,
        name: "studio-mac".into(),
        password: "246810".into(),
        display_id: 1,
        os: Some(OS_MAC),
        ..Default::default()
    });
    cfg.hosts.push(SavedHost {
        addr: "192.168.1.30".into(),
        port: 47800,
        name: "LAPTOP-7".into(),
        os: Some(OS_WINDOWS),
        ..Default::default()
    });
    let found = vec![Found {
        addr: "192.168.1.20".parse().unwrap(),
        port: 47800,
        version: 2,
        name: "studio-mac".into(),
        displays: vec![
            DisplayInfo { id: 1, width: 3840, height: 2160, main: true, name: "LG UltraFine".into() },
            DisplayInfo { id: 2, width: 2560, height: 1440, main: false, name: "DELL U2720Q".into() },
        ],
        via: "有线",
        mac_via: "有线",
        os: OS_MAC,
        caps: uulan_core::proto::CAP_SECOND_SCREEN,
        id: String::new(),
    }];
    let state = cx.update(|cx| cx.new(|cx| AppState::new_offline(platform, cfg, found, cx)));
    let (handle, _) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(1000.), px(720.)),
                    })),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| MainView::new(state.clone(), window, cx)),
            )
        })
        .expect("open window");
    for (appearance, mode) in [(Appearance::Dark, "dark"), (Appearance::Light, "light")] {
    cx.update(|cx| uulan_ui::theme_apply(appearance, cx));
    for (page, name) in [(Page::Devices, "devices"), (Page::Host, "host"), (Page::Settings, "settings"), (Page::About, "about")] {
        cx.update(|cx| state.update(cx, |s, cx| {
            s.cfg.ui.appearance = appearance;
            s.page = page;
            if page == Page::Host {
                s.host_on = true;
                s.host_peer = Some(Peer { text: "192.168.1.20 · 2560×1440 · DELL".into(), second_screen: None });
            }
            cx.notify();
        }));
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();
        let img = cx.capture_screenshot(handle).expect("offscreen rendering");
        let path = format!("{out}/ui-{name}-{mode}.png");
        img.save(&path).expect("save png");
        println!("{path}");
    }
    }

    // 副屏: the two ways to start (and one computer to update), 允许被控 off, a password asked for
    // again, and in use.
    let (screen_window, screen_view) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(1000.), px(720.)),
                    })),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| MainView::new(state.clone(), window, cx)),
            )
        })
        .expect("open window");
    cx.update(|cx| state.update(cx, |s, _| {
        let old = Found { addr: "192.168.1.40".parse().unwrap(), name: "OFFICE-PC".into(), os: OS_WINDOWS, caps: 0, ..s.found[0].clone() };
        s.found.push(old);
    }));
    for (appearance, mode) in [(Appearance::Dark, "dark"), (Appearance::Light, "light")] {
        cx.update(|cx| uulan_ui::theme_apply(appearance, cx));
        for step in ["add", "be", "off", "password", "in-use"] {
            cx.update(|cx| state.update(cx, |s, cx| {
                s.cfg.ui.appearance = appearance;
                s.page = Page::Screen;
                s.host_on = step != "off";
                s.host_peer = (step == "in-use").then(|| Peer {
                    text: "192.168.1.31 · 2360×1640 · iPad 副屏".into(),
                    second_screen: Some(Shown { name: "我的 iPad".into(), side: Some(Side::Right), width: 2360, height: 1640 }),
                });
                s.screen_wrong_password = (step == "password").then(|| ("192.168.1.30".into(), 47800));
                cx.notify();
            }));
            if step != "password" {
                cx.update(|cx| screen_view.update(cx, |v, cx| v.pick_screen_use(step == "be", cx)));
            }
            cx.run_until_parked();
            cx.update_window(screen_window, |_, window, cx| window.render_frame(cx)).unwrap();
            let img = cx.capture_screenshot(screen_window).expect("offscreen rendering");
            let path = format!("{out}/ui-screen-{step}-{mode}.png");
            img.save(&path).expect("save png");
            println!("{path}");
        }
    }
    cx.update_window(screen_window, |_, window, _| window.remove_window()).unwrap();
    cx.update(|cx| state.update(cx, |s, _| {
        s.found.truncate(1);
        (s.host_peer, s.screen_wrong_password) = (None, None);
    }));
    cx.run_until_parked();

    // 本机 › 密码 › 自定义: the password being edited (in a taller window: the row is below the
    // fold of the usual one).
    cx.update(|cx| uulan_ui::theme_apply(Appearance::Dark, cx));
    cx.update(|cx| {
        state.update(cx, |s, cx| {
            s.cfg.ui.appearance = Appearance::Dark;
            s.page = Page::Host;
            s.host_on = true;
            s.host_peer = None;
            cx.notify();
        })
    });
    let (tall, tall_view) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(1000.), px(1250.)),
                    })),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| MainView::new(state.clone(), window, cx)),
            )
        })
        .expect("open window");
    cx.update_window(tall, |_, window, cx| tall_view.update(cx, |v, cx| v.edit_host_password(window, cx))).unwrap();
    cx.run_until_parked();
    cx.update_window(tall, |_, window, cx| window.render_frame(cx)).unwrap();
    let img = cx.capture_screenshot(tall).expect("offscreen rendering");
    let path = format!("{out}/ui-host-custom-password-dark.png");
    img.save(&path).expect("save png");
    println!("{path}");
    // 网页控制, switched on with a click and off again.
    for (on, name) in [(true, "on"), (false, "off")] {
        cx.update_window(tall, |_, window, cx| window.click("host-web", cx)).unwrap();
        cx.run_until_parked();
        let (web, port) = cx.update(|cx| (state.read(cx).cfg.host.web, state.read(cx).host_web));
        assert_eq!((web, port), (on, on.then_some(47803)), "the switch for the web page");
        cx.update_window(tall, |_, window, cx| window.render_frame(cx)).unwrap();
        let img = cx.capture_screenshot(tall).expect("offscreen rendering");
        let path = format!("{out}/ui-host-web-{name}-dark.png");
        img.save(&path).expect("save png");
        println!("{path}");
    }

    cx.update_window(tall, |_, window, _| window.remove_window()).unwrap();
    cx.run_until_parked();

    // 关于 after 导出日志: where the zip went, and a failure.
    for (export, name) in [
        (
            uulan_ui::LogExport::Done(r"C:\Users\me\Desktop\uulan-日志-DESKTOP-PC-20261208-142530.zip".into()),
            "exported",
        ),
        (uulan_ui::LogExport::Failed("写入 C:\\Users\\me\\Desktop\\uulan-日志.zip.part: 拒绝访问。 (os error 5)".into()), "export-failed"),
    ] {
        cx.update(|cx| uulan_ui::theme_apply(Appearance::Dark, cx));
        cx.update(|cx| {
            state.update(cx, |s, cx| {
                s.cfg.ui.appearance = Appearance::Dark;
                s.page = Page::About;
                s.log_export = export;
                cx.notify();
            })
        });
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();
        let img = cx.capture_screenshot(handle).expect("offscreen rendering");
        let path = format!("{out}/ui-about-{name}-dark.png");
        img.save(&path).expect("save png");
        println!("{path}");
    }
    cx.update(|cx| state.update(cx, |s, _| s.log_export = uulan_ui::LogExport::Idle));

    // 检查更新 found a newer version: the banner on top of 设备, the dot on 关于 and its row.
    let found = uulan_core::update::Update {
        version: "0.5.0".into(),
        nightly: false,
        url: "https://github.com/jizizr/uulan/releases/tag/v0.5.0".into(),
        date: "2026-12-20".into(),
        notes: vec!["光标画进视频：Windows 被控端也能把鼠标指针画进画面".into(), "没有显卡的电脑也能被控（软件编码）".into()],
        assets: Vec::new(),
    };
    for (appearance, mode) in [(Appearance::Dark, "dark"), (Appearance::Light, "light")] {
        cx.update(|cx| uulan_ui::theme_apply(appearance, cx));
        for (page, name) in [(Page::Devices, "devices"), (Page::About, "about")] {
            cx.update(|cx| {
                state.update(cx, |s, cx| {
                    s.cfg.ui.appearance = appearance;
                    s.page = page;
                    s.update = uulan_ui::UpdateState {
                        found: Some(found.clone()),
                        checked_at: Some(std::time::Instant::now()),
                        ..Default::default()
                    };
                    cx.notify();
                })
            });
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();
            let img = cx.capture_screenshot(handle).expect("offscreen rendering");
            let path = format!("{out}/ui-{name}-update-{mode}.png");
            img.save(&path).expect("save png");
            println!("{path}");
        }
    }
    cx.update(|cx| state.update(cx, |s, _| s.update = uulan_ui::UpdateState::default()));

    // A Windows host without the system service: the warning on 本机, in the sidebar and the
    // status bar.
    WINDOWS_NO_SERVICE.store(true, std::sync::atomic::Ordering::Relaxed);
    for (appearance, mode) in [(Appearance::Dark, "dark"), (Appearance::Light, "light")] {
        cx.update(|cx| uulan_ui::theme_apply(appearance, cx));
        for (page, name) in [(Page::Host, "host"), (Page::Devices, "devices")] {
            cx.update(|cx| {
                state.update(cx, |s, cx| {
                    s.cfg.ui.appearance = appearance;
                    s.page = page;
                    s.host_on = true;
                    s.host_peer = None;
                    s.refresh_permissions();
                    cx.notify();
                })
            });
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();
            let img = cx.capture_screenshot(handle).expect("offscreen rendering");
            let path = format!("{out}/ui-{name}-no-service-{mode}.png");
            img.save(&path).expect("save png");
            println!("{path}");
        }
    }
    let warned = cx.update(|cx| state.read(cx).host_warning().is_some());
    assert!(warned, "no host warning without the system service");

    // With the service, but its virtual monitor's driver could not be installed.
    WINDOWS_NO_MONITOR.store(true, std::sync::atomic::Ordering::Relaxed);
    for (appearance, mode) in [(Appearance::Dark, "dark"), (Appearance::Light, "light")] {
        cx.update(|cx| uulan_ui::theme_apply(appearance, cx));
        cx.update(|cx| {
            state.update(cx, |s, cx| {
                s.cfg.ui.appearance = appearance;
                s.page = Page::Host;
                s.refresh_permissions();
                cx.notify();
            })
        });
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();
        let img = cx.capture_screenshot(handle).expect("offscreen rendering");
        let path = format!("{out}/ui-host-no-monitor-{mode}.png");
        img.save(&path).expect("save png");
        println!("{path}");
    }

    // Regression: "打开 uulan" from the tray / menu bar after the window was closed (or
    // when started with --background) used to build the window inside an AppState update and
    // panic ("cannot read AppState while it is already being updated").
    cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
    cx.run_until_parked();
    let tx = cx.update(|cx| state.read(cx).sender());
    tx.unbounded_send(uulan_ui::Msg::Tray(uulan_ui::TrayCmd::ShowWindow)).unwrap();
    cx.run_until_parked();
    let reopened = cx.update(|cx| cx.windows().iter().any(|w| w.downcast::<gpui_kit::base::Root>().is_some()));
    assert!(reopened, "tray ShowWindow did not open the main window");
    println!("tray reopen: ok");
}

struct FakeHost;
/// The fake host is a Windows one without the system service, not run as administrator.
static WINDOWS_NO_SERVICE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// A Windows one with the system service, but without the virtual monitor's driver.
static WINDOWS_NO_MONITOR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
impl uulan_ui::HostBackend for FakeHost {
    fn start(&self, _: u16, _: &str, _: Box<dyn Fn(Option<Peer>) + Send + Sync>) -> anyhow::Result<()> {
        Ok(())
    }
    fn move_second_screen(&self, _: Side) {}
    fn stop(&self) {}
    fn disconnect(&self) {}
    fn set_password(&self, _: &str) {}
    fn has_web(&self) -> bool {
        true
    }
    fn set_web(&self, on: bool) -> Result<Option<u16>, String> {
        Ok(on.then_some(47803))
    }
    fn permissions(&self) -> Vec<uulan_ui::Permission> {
        if WINDOWS_NO_MONITOR.load(std::sync::atomic::Ordering::Relaxed) {
            return vec![
                uulan_ui::Permission {
                    name: "锁屏和 UAC 弹窗（系统服务）",
                    granted: true,
                    required: false,
                    hint: "".into(),
                    action: "安装服务",
                    done: "已安装",
                    warning: None,
                },
                uulan_ui::Permission {
                    name: "熄屏、超级屏和没接显示器时（虚拟显示器）",
                    granted: false,
                    required: false,
                    hint: "用不了：虚拟显示器驱动没有装上：把虚拟显示器驱动放进驱动库（没有信任它的发布者？）".into(),
                    action: "重新安装",
                    done: "已安装",
                    warning: None,
                },
            ];
        }
        if WINDOWS_NO_SERVICE.load(std::sync::atomic::Ordering::Relaxed) {
            return vec![uulan_ui::Permission {
                name: "锁屏和 UAC 弹窗（系统服务）",
                granted: false,
                required: false,
                hint: "未安装：管理员窗口在前台时对方操作不了；锁屏、登录界面和 UAC 授权弹窗出现时，对方看不到也操作不了".into(),
                action: "安装服务",
                done: "已安装",
                warning: Some(uulan_ui::PermissionWarning {
                    short: "没装系统服务：管理员窗口会挡住远程操作",
                    detail: "uulan 现在以普通权限运行。这台电脑上以管理员身份运行的窗口（任务管理器、安装程序、\
                             UU 远程等远程软件的窗口）在前台时，Windows 会挡住对方的鼠标和键盘，看起来就像鼠标失灵了；\
                             锁屏、登录界面和 UAC 授权弹窗出现时，对方也看不到。点下面的按钮装上系统服务就好，\
                             或者退出 uulan 后右键它选「以管理员身份运行」。",
                }),
            }];
        }
        vec![
            uulan_ui::Permission {
                name: "屏幕录制",
                granted: true,
                required: true,
                hint: "未允许：对方看不到这台 Mac 的画面".into(),
                action: "打开系统设置",
                done: "已允许",
                warning: None,
            },
            uulan_ui::Permission {
                name: "辅助功能",
                granted: false,
                required: true,
                hint: "未允许：对方的键盘和鼠标操作无效".into(),
                action: "打开系统设置",
                done: "已允许",
                warning: None,
            },
        ]
    }
}
