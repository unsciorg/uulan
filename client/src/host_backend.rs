//! The Windows host behind the shared UI's "允许被控" switch.
//!
//! With the uulan service running (host/service.rs) the app hosts nothing itself: the system
//! host takes port / password / on-off from the config.json the UI saves, and reports the
//! current viewer in service-status.json, which this polls.

use crate::host::vdisplay::Status;
use crate::host::{self, service, HostOptions, Server};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uulan_core::second_screen::{Peer, Side};

type StatusFn = Box<dyn Fn(Option<Peer>) + Send + Sync>;

#[derive(Default)]
pub struct WinHost {
    /// Started on first use and kept (sockets stay bound); switching off only gates it.
    server: Mutex<Option<Arc<Server>>>,
    /// Service mode: where the status poller reports (set once it runs).
    service_status: Arc<Mutex<Option<StatusFn>>>,
}

fn app_dir() -> Option<PathBuf> {
    uulan_core::config::data_dir()
}

impl WinHost {
    /// The service hosts (and this app hasn't opened its own host before it was installed).
    fn service_mode(&self) -> bool {
        self.server.lock().unwrap().is_none() && service::running()
    }

    fn watch_service(&self, on_status: StatusFn) {
        let first = self.service_status.lock().unwrap().replace(on_status).is_none();
        if !first {
            return;
        }
        let cb = self.service_status.clone();
        let _ = std::thread::Builder::new().name("service-status".into()).spawn(move || {
            let mut last: Option<Option<Peer>> = None;
            loop {
                let now = app_dir().and_then(|d| service::read_status(&d)).flatten();
                if last.as_ref() != Some(&now) {
                    if let Some(f) = cb.lock().unwrap().as_ref() {
                        f(now.clone());
                    }
                    last = Some(now);
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }
}

impl uulan_ui::HostBackend for WinHost {
    fn start(&self, port: u16, password: &str, on_status: StatusFn) -> anyhow::Result<()> {
        if self.service_mode() {
            // The UI saves enabled / password right after this; the system host picks them up.
            self.watch_service(on_status);
            return Ok(());
        }
        let mut g = self.server.lock().unwrap();
        let server = match g.as_ref() {
            Some(s) => s.clone(),
            None => {
                let s = host::start(HostOptions { port, password: password.to_string(), ..Default::default() })?;
                *g = Some(s.clone());
                s
            }
        };
        server.set_password(password);
        server.set_on_status(on_status);
        server.set_enabled(true);
        Ok(())
    }

    fn stop(&self) {
        if let Some(s) = self.server.lock().unwrap().as_ref() {
            s.set_enabled(false);
        }
    }

    fn set_web(&self, on: bool) -> Result<Option<u16>, String> {
        let g = self.server.lock().unwrap();
        let Some(s) = g.as_ref() else {
            // The system host does as the saved settings say.
            let port = uulan_core::config::Config::load().host.port;
            return Ok(on.then_some(port + uulan_web::PORT_ABOVE));
        };
        let dir = app_dir().unwrap_or_else(std::env::temp_dir);
        s.set_web(on, &dir).map_err(|e| format!("{e:#}"))
    }

    fn has_web(&self) -> bool {
        uulan_web::available()
    }

    fn disconnect(&self) {
        if let Some(s) = self.server.lock().unwrap().as_ref() {
            return s.disconnect();
        }
        if let Some(d) = app_dir() {
            service::request_disconnect(&d);
        }
    }

    fn move_second_screen(&self, side: Side) {
        if let Some(s) = self.server.lock().unwrap().as_ref() {
            return s.move_second_screen(side);
        }
        if let Some(d) = app_dir() {
            service::request_second_screen(&d, side);
        }
    }

    /// The driver comes with the system service, whose host may turn the monitor on (this app's own
    /// only as administrator).
    fn second_screen_missing(&self) -> Option<(String, Option<usize>)> {
        if !service::running() && !host::self_elevated() {
            let why = match service::state() {
                None => "没有装系统服务：副屏要用的虚拟显示器随它一起装",
                Some(_) => "系统服务装了但没有运行",
            };
            return Some((why.into(), Some(0)));
        }
        host::second_screen::missing().map(|why| (why, Some(0)))
    }

    fn set_password(&self, password: &str) {
        if let Some(s) = self.server.lock().unwrap().as_ref() {
            s.set_password(password);
        }
    }

    fn permissions(&self) -> Vec<uulan_ui::Permission> {
        let state = service::state();
        let running = state == Some(windows::Win32::System::Services::SERVICE_RUNNING);
        let current = running && service::up_to_date();
        // This app hosts (no service running): as administrator it can at least reach elevated
        // windows; otherwise Windows drops the viewer's input to them (host/input.rs).
        let elevated = host::self_elevated();
        let hint = match (state, running) {
            (None, _) if elevated => {
                "未安装：uulan 以管理员身份运行，能操作管理员窗口；但锁屏、登录界面和 UAC 授权弹窗出现时，对方看不到也操作不了"
            }
            (None, _) => "未安装：管理员窗口在前台时对方操作不了；锁屏、登录界面和 UAC 授权弹窗出现时，对方看不到也操作不了",
            (Some(_), false) => "服务已安装但没有运行",
            (Some(_), true) if !current => "服务还是旧版本，点「更新服务」更新",
            _ => "",
        };
        let warning = (!running && !elevated).then_some(uulan_ui::PermissionWarning {
            short: "没装系统服务：管理员窗口会挡住远程操作",
            detail: "uulan 现在以普通权限运行。这台电脑上以管理员身份运行的窗口（任务管理器、安装程序、\
                     UU 远程等远程软件的窗口）在前台时，Windows 会挡住对方的鼠标和键盘，看起来就像鼠标失灵了；\
                     锁屏、登录界面和 UAC 授权弹窗出现时，对方也看不到。点下面的按钮装上系统服务就好，\
                     或者退出 uulan 后右键它选「以管理员身份运行」。",
        });
        let mut list = vec![uulan_ui::Permission {
            name: "锁屏和 UAC 弹窗（系统服务）",
            granted: current,
            required: false,
            hint: hint.into(),
            action: if state.is_some() { "更新服务" } else { "安装服务" },
            done: "已安装",
            warning,
        }];
        // Installed along with the service, which goes without it if that fails.
        if state.is_some() {
            let status = host::vdisplay::status_lately();
            list.push(uulan_ui::Permission {
                name: "副屏、熄屏、超级屏和没接显示器时（虚拟显示器）",
                granted: !matches!(status, Status::Missing(_)),
                required: false,
                done: if matches!(status, Status::Borrowed) { "借用别的程序装的" } else { "已安装" },
                hint: if let Status::Missing(why) = status { format!("用不了：{why}").into() } else { "".into() },
                action: "重新安装",
                warning: None,
            });
        }
        list
    }

    fn autostart(&self) -> Option<bool> {
        Some(crate::autostart::enabled())
    }

    fn set_autostart(&self, on: bool) -> Result<(), String> {
        crate::autostart::set(on)
    }

    /// Installs the service and the virtual monitor's driver (UAC prompt), then starts the app again:
    /// the system host needs the port this app is listening on.
    fn open_permission_settings(&self, _index: usize) {
        let _ = std::thread::Builder::new().name("install-service".into()).spawn(|| {
            if service::install_elevated() {
                crate::win::instance::release();
                if let Ok(me) = std::env::current_exe() {
                    let _ = std::process::Command::new(me).spawn();
                }
                std::process::exit(0);
            }
        });
    }
}
