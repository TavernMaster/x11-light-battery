use std::{
    env,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, bail, ensure};

use crate::{
    calibration,
    discovery::{Connection, Discovery, Link},
    protocol::{Battery, battery_color, battery_led_color},
    state::State,
    tray,
};

const SIGNAL_TIMEOUT: Duration = Duration::from_secs(16);
const POLL: Duration = Duration::from_millis(150);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Display {
    pub charge: Option<u8>,
    pub lighting: bool,
    pub lighting_available: bool,
    pub charging: bool,
    pub message: String,
}

pub struct Control {
    pub quit: AtomicBool,
    pub toggle: AtomicBool,
    pub display: Mutex<Display>,
}

impl Control {
    fn new(lighting: bool, lighting_available: bool) -> Self {
        Self {
            quit: AtomicBool::new(false),
            toggle: AtomicBool::new(false),
            display: Mutex::new(Display {
                lighting,
                lighting_available,
                ..Display::default()
            }),
        }
    }
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Mode {
    #[default]
    Tray,
    Test,
    Once,
    Quit,
}

#[derive(Default)]
struct Options {
    link: Option<Link>,
    mode: Mode,
    read_only: bool,
}

pub fn run() -> Result<()> {
    let mut options = Options::default();
    for argument in env::args().skip(1) {
        match argument.as_str() {
            "--help" | "-h" => {
                println!(
                    "Usage: x11-indicator [--wired | --receiver | --bluetooth] [--test | --once | --quit] [--read-only]"
                );
                return Ok(());
            }
            "--wired" | "--receiver" | "--bluetooth" => {
                ensure!(options.link.is_none(), "select one transport");
                options.link = Some(match argument.as_str() {
                    "--wired" => Link::Wired,
                    "--receiver" => Link::Receiver,
                    _ => Link::Bluetooth,
                });
            }
            "--test" | "--once" | "--quit" => {
                ensure!(options.mode == Mode::Tray, "select one mode");
                options.mode = match argument.as_str() {
                    "--test" => Mode::Test,
                    "--once" => Mode::Once,
                    _ => Mode::Quit,
                };
            }
            "--read-only" => options.read_only = true,
            _ => bail!("unknown argument {argument}"),
        }
    }
    if options.mode == Mode::Quit && !State::stop_running()? {
        return Ok(());
    }
    ensure!(
        options.mode != Mode::Test || !options.read_only,
        "the color test requires lighting access"
    );
    let state = State::open()?;
    let control = Arc::new(Control::new(
        !options.read_only && state.lighting_enabled(),
        !options.read_only,
    ));
    if options.mode == Mode::Quit {
        control.quit.store(true, Ordering::Relaxed);
    }
    ctrlc::set_handler({
        let control = Arc::clone(&control);
        move || control.quit.store(true, Ordering::Relaxed)
    })?;
    if options.mode == Mode::Tray {
        tray::run(Arc::clone(&control), move || {
            monitor(options, state, &control)
        })
    } else {
        monitor(options, state, &control)
    }
}

fn monitor(options: Options, state: State, control: &Control) -> Result<()> {
    let links = match options.link {
        Some(Link::Receiver) => vec![Link::Receiver, Link::AjazzReceiver],
        Some(link) => vec![link],
        None => vec![
            Link::Wired,
            Link::Bluetooth,
            Link::Receiver,
            Link::AjazzReceiver,
        ],
    };
    #[cfg(windows)]
    let runtime = links
        .contains(&Link::Bluetooth)
        .then(crate::bluetooth::Runtime::initialize);
    #[cfg(windows)]
    let links = {
        let mut links = links;
        if let Some(Err(error)) = &runtime {
            links.retain(|link| *link != Link::Bluetooth);
            if links.is_empty() {
                bail!("initialize Windows Bluetooth: {error:#}");
            }
        }
        links
    };
    let discovery = Discovery::new(&links, options.read_only)?;
    let mut monitor = Monitor {
        lighting: !options.read_only && state.lighting_enabled(),
        state,
        control,
        mode: options.mode,
        read_only: options.read_only,
    };
    loop {
        let require_lighting = monitor.stopping() && monitor.state.needs_restore();
        let lighting_available = !monitor.read_only;
        let connection = discovery.find(require_lighting, || {
            monitor.check_actions(lighting_available)?;
            Ok(monitor.finished())
        });
        let result = match connection {
            Ok(Some(connection)) => monitor.run_link(connection),
            Ok(None) => return Ok(()),
            Err(error) => Err(error),
        };
        let Err(error) = result else { return Ok(()) };
        if options.mode != Mode::Tray {
            return Err(error);
        }
        let tooltip = if monitor.stopping() && monitor.state.needs_restore() {
            "Wake the mouse to restore lighting and close".into()
        } else {
            format!("{error:#}")
        };
        monitor.update_display(None, !monitor.read_only, tooltip);
        thread::sleep(POLL);
    }
}

struct Monitor<'a> {
    state: State,
    control: &'a Control,
    mode: Mode,
    read_only: bool,
    lighting: bool,
}

impl Monitor<'_> {
    fn stopping(&self) -> bool {
        self.control.quit.load(Ordering::Relaxed) || self.state.stop_requested()
    }

    fn finished(&self) -> bool {
        self.stopping() && (self.read_only || !self.state.needs_restore())
    }

    fn check_actions(&mut self, lighting_available: bool) -> Result<()> {
        if self.control.toggle.swap(false, Ordering::Relaxed)
            && lighting_available
            && !self.stopping()
        {
            self.state.set_lighting_enabled(!self.lighting)?;
            self.lighting = !self.lighting;
            let mut display = self.control.display.lock().expect("tray display lock");
            display.lighting = self.lighting;
        }
        Ok(())
    }

    fn update_display(
        &self,
        battery: Option<Battery>,
        lighting_available: bool,
        message: impl Into<String>,
    ) {
        *self.control.display.lock().expect("tray display lock") = Display {
            charge: battery.map(|b| b.percent),
            charging: battery.is_some_and(|b| b.external_power),
            lighting: self.lighting && lighting_available,
            lighting_available,
            message: message.into(),
        };
    }

    fn run_link(&mut self, connection: Connection) -> Result<()> {
        let Connection {
            link,
            mut mouse,
            mut battery,
            mut filter,
        } = connection;
        let supports_lighting = mouse.supports_lighting();
        let lighting_available = supports_lighting && !self.read_only;
        let mut last_signal = Instant::now();
        let mut current_light = None;
        let mut reported = None;
        loop {
            self.check_actions(lighting_available)?;
            if self.finished() {
                return Ok(());
            }
            let stopping = self.stopping();
            if stopping && !supports_lighting {
                bail!("Wake the Attack Shark X11 to restore lighting and close");
            }
            let percent = battery.percent;
            let power = if battery.external_power {
                "external power"
            } else {
                "on battery"
            };
            if !supports_lighting && matches!(self.mode, Mode::Test | Mode::Once) {
                println!("{}: {percent}%", link.name());
                return Ok(());
            }
            if self.mode == Mode::Test && !stopping {
                ensure!(
                    !battery.external_power,
                    "Take the mouse off the charger before testing colors."
                );
                let current = self.state.save_original(mouse.as_ref())?;
                let result = calibration::play(mouse.as_ref(), current, || !self.stopping());
                self.state.restore(mouse.as_ref())?;
                return result.map(|_| ());
            }
            if self.mode == Mode::Tray && reported != Some(battery) {
                let message = if supports_lighting {
                    println!("{}: {percent}% ({power})", link.name());
                    ""
                } else {
                    println!("{}: {percent}%", link.name());
                    link.name()
                };
                reported = Some(battery);
                self.update_display(Some(battery), lighting_available, message);
            }
            if lighting_available && self.lighting && !stopping && !battery.external_power {
                let current = match current_light {
                    Some(current) => current,
                    None => self.state.save_original(mouse.as_ref())?,
                };
                let target = current.with_steady_color(battery_led_color(percent));
                if target != current {
                    mouse.write_light(target)?;
                }
                current_light = Some(target);
            } else if lighting_available && self.state.needs_restore() {
                // Charging uses firmware lighting. Restore the user's profile once.
                self.state.restore(mouse.as_ref())?;
                current_light = None;
            }
            if self.mode == Mode::Once {
                let [r, g, b] = battery_color(percent);
                let [led_r, led_g, led_b] = battery_led_color(percent);
                println!(
                    "{}: {percent}% ({power})  target #{r:02X}{g:02X}{b:02X}  LED #{led_r:02X}{led_g:02X}{led_b:02X}",
                    link.name()
                );
                return Ok(());
            }
            if self.finished() {
                return Ok(());
            }
            if last_signal.elapsed() >= SIGNAL_TIMEOUT {
                bail!("no battery report; wake the mouse and check its connection mode");
            }
            if let Some(sample) = mouse.next_battery(POLL)? {
                last_signal = Instant::now();
                if filter.accept(sample) {
                    battery = sample;
                }
            }
        }
    }
}
