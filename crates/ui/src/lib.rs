//! uulan's main window (devices / this computer / settings / about) and tray icon, written
//! once with GPUI for macOS and Windows. The remote-session window itself stays native per
//! platform (lowest latency); this crate only starts sessions and the host through [`Platform`].

mod icon;
mod logs;
#[cfg(target_os = "macos")]
mod mac;
mod picture;
mod state;
mod theme;
#[cfg(any(windows, target_os = "macos"))]
mod tray;
mod update;
mod view;

use gpui_kit::*;
use uulan_core::second_screen::{Peer, Side};
use uulan_core::session::{SessionCtl, SessionEnd, SessionRequest};
use std::path::PathBuf;
use std::sync::Arc;

/// The app icon's pixels (RGBA, `size`×`size`), for packaging.
pub fn app_icon_rgba(size: u32, badge: bool) -> Vec<u8> {
    icon::rgba(size, badge)
}
pub use picture::set_privacy_image_file;
pub use state::{parse_target, AppState, LogExport, Msg, Page, TrayCmd, UpdateState};
pub use update::InstallStage;

/// Sends to the app's state from any thread (`Launch::on_ready`).
pub type MsgSender = futures::channel::mpsc::UnboundedSender<Msg>;
pub use theme::{apply as theme_apply, init as theme_init};
pub use view::{apply_theme as view_apply_theme, MainView};

/// What the platform layer provides to the shared UI.
#[derive(Clone)]
pub struct Platform {
    /// This computer's name as other devices see it.
    pub device_name: String,
    /// uulan_core::proto::OS_MAC / OS_WINDOWS.
    pub os: u8,
    /// Whether this machine can decode HEVC (may be slow: called on a background thread).
    pub hevc_available: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Runs one viewer session to the end (called on its own thread).
    pub run_session: Arc<dyn Fn(SessionRequest, SessionCtl) -> SessionEnd + Send + Sync>,
    /// Sharing this computer's screen, if supported here.
    pub host: Option<Arc<dyn HostBackend>>,
    /// In-session commands from the app menu (macOS): "fullscreen", "swap", "stats", "refresh",
    /// "minimize", "close". None where the session window has its own menu (Windows).
    pub session_command: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    /// For 关于 → 导出日志 (called on a background thread).
    pub diagnostics: Arc<dyn Fn() -> Diagnostics + Send + Sync>,
}

/// What 导出日志 packs, from the platform.
#[derive(Default)]
pub struct Diagnostics {
    /// Folders whose log files (*.log, *.jsonl) go into the zip, under each label ("" = top).
    pub log_dirs: Vec<(&'static str, PathBuf)>,
    /// This machine for the report: OS version, graphics adapters, video encoders.
    pub system: String,
    /// Where the zip goes (Windows: the Desktop; macOS: Downloads). None: the temp folder.
    pub save_dir: Option<PathBuf>,
}

/// A system permission the host needs (macOS: Screen Recording, Accessibility).
#[derive(Clone, Debug)]
pub struct Permission {
    pub name: &'static str,
    pub granted: bool,
    /// Hosting doesn't work without it (macOS: Screen Recording, Accessibility). When one is
    /// missing with 允许被控 on, the app opens on 本机 to ask for it, even in the menu bar.
    /// Windows' system service is optional (only for the lock screen and UAC prompts).
    pub required: bool,
    /// Shown while not granted: what doesn't work without it.
    pub hint: std::borrow::Cow<'static, str>,
    /// The button that fixes it ("打开系统设置").
    pub action: &'static str,
    /// Shown once granted ("已允许").
    pub done: &'static str,
    /// Hosting works without it but breaks in everyday use, so while it is missing with 允许被控
    /// on the user is told at once: on top of 本机, in the sidebar, the status bar and the tray
    /// menu (Windows: neither the system service nor run as administrator).
    pub warning: Option<PermissionWarning>,
}

/// What a missing [`Permission`] breaks, in words for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PermissionWarning {
    /// One line for the status bar and the tray menu.
    pub short: &'static str,
    /// What goes wrong and how to fix it, on top of 本机.
    pub detail: &'static str,
}

/// The platform's host ("允许被控").
pub trait HostBackend: Send + Sync {
    /// Starts listening. `on_status` receives the current viewer or None, from any thread.
    fn start(&self, port: u16, password: &str, on_status: Box<dyn Fn(Option<Peer>) + Send + Sync>) -> anyhow::Result<()>;
    /// Stops listening and ends the current session.
    fn stop(&self);
    /// Ends the current session but keeps listening.
    fn disconnect(&self);
    /// Takes effect for the next connection.
    fn set_password(&self, password: &str);
    /// 允许网页控制: whether a browser can control this computer too. Takes effect while the host is
    /// started; to be said after each `start`. The page's port while it is on. Err: what to tell
    /// the user.
    fn set_web(&self, _on: bool) -> Result<Option<u16>, String> {
        Ok(None)
    }
    /// Whether this build has it.
    fn has_web(&self) -> bool {
        false
    }
    /// Moves the second screen this computer has now to that side of its main display.
    fn move_second_screen(&self, side: Side);
    /// Whether another device can be this computer's second screen: what is missing, and the
    /// button that puts it right (`open_permission_settings(index)`), if there is one.
    fn second_screen_missing(&self) -> Option<(String, Option<usize>)> {
        None
    }
    /// Permissions the host needs and whether they are granted (empty: none needed).
    fn permissions(&self) -> Vec<Permission> {
        Vec::new()
    }
    /// Opens the system settings page for `permissions()[index]` (or does what its action says).
    fn open_permission_settings(&self, _index: usize) {}
    /// 开机启动: whether uulan starts in the tray / menu bar when the user signs in. None: not
    /// offered here.
    fn autostart(&self) -> Option<bool> {
        None
    }
    /// Turns 开机启动 on or off, from a background thread: it may wait for the user to approve
    /// (UAC, System Settings). Err: what to tell the user.
    fn set_autostart(&self, _on: bool) -> Result<(), String> {
        Err("这里不支持开机启动".into())
    }

    /// Whether the system just started the app for 开机启动 (asked while it launches): like
    /// `Launch::background`, for a system that can't pass that on the command line.
    fn started_at_login(&self) -> bool {
        false
    }
}

/// How the app starts.
#[derive(Default)]
pub struct Launch {
    /// Connect right away (command line `uulan <host>`).
    pub connect: Option<SessionRequest>,
    /// Start in the tray / menu bar without opening the main window.
    pub background: bool,
    /// Called once the app runs, with a way to reach it from other threads (Windows: a later
    /// launch's command line, win/instance.rs).
    pub on_ready: Option<Box<dyn FnOnce(MsgSender)>>,
}

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [Monitor, ScreenShare, Sun, Moon, SunMoon, MonitorSmartphone, TabletSmartphone, Keyboard, MousePointer]
);

/// The component icons plus the few extra Lucide icons this UI uses.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

/// Runs the GPUI application until the user quits.
pub fn run(platform: Platform, mut launch: Launch) {
    // Quit only through AppState::quit (tray 「退出」, or closing the main window with 「关闭窗口时留在
    // 托盘」 off). GPUI's default on Windows quits once the last window is closed, which ended the app
    // (and the host in it) even with that setting on, and left no tray icon to reopen it from.
    let app = gpui_kit::application().with_assets(AppAssets).with_quit_mode(QuitMode::Explicit);
    // macOS: clicking the Dock icon (or launching again) brings the main window back.
    app.on_reopen(|cx| {
        if let Some(state) = cx.try_global::<StateGlobal>().map(|g| g.0.clone()) {
            view::open_main_window(&state, cx);
        }
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        theme::init(cx);
        let background = launch.background || platform.host.as_ref().is_some_and(|h| h.started_at_login());
        let on_ready = launch.on_ready.take();
        let state = cx.new(|cx| AppState::new(platform, cx));
        let appearance = state.read(cx).cfg.ui.appearance;
        theme::apply(appearance, cx);
        cx.set_global(StateGlobal(state.clone()));
        state.update(cx, |s, cx| s.startup(launch, cx));
        #[cfg(target_os = "macos")]
        mac::install(&state, cx);
        // Also when started in the menu bar (login, after an update) if 允许被控 lacks a
        // permission: nobody can control this computer until it is allowed.
        if !background || state.read(cx).permission_needed() {
            view::open_main_window(&state, cx);
        }
        #[cfg(any(windows, target_os = "macos"))]
        tray::install(&state, cx);
        if let Some(f) = on_ready {
            f(state.read(cx).sender());
        }
    });
}

/// The app state, for callbacks that only get `&mut App` (Dock reopen, app menu).
struct StateGlobal(Entity<AppState>);

impl Global for StateGlobal {}

#[cfg(test)]
mod tests {
    use super::{AppAssets, AssetSource as _};

    /// An icon that isn't in `AppAssets` is drawn as nothing: a button nobody sees.
    #[test]
    fn every_icon_the_ui_uses_is_embedded() {
        let names = concat!(include_str!("view.rs"), include_str!("view/screen.rs")).split("IconName::").skip(1).filter_map(|s| s.split(|c: char| !c.is_alphanumeric()).next());
        for name in names {
            let mut path = String::from("icons/");
            for (i, c) in name.chars().enumerate() {
                if c.is_uppercase() && i > 0 {
                    path.push('-');
                }
                path.push(c.to_ascii_lowercase());
            }
            path.push_str(".svg");
            assert!(AppAssets.load(&path).is_ok_and(|icon| icon.is_some()), "IconName::{name} ({path}) is not embedded");
        }
    }
}
