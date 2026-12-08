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
    Mouse,
    bluetooth::Bluetooth,
    calibration, charging,
    protocol::{Battery, battery_color, battery_led_color},
    receiver::Receiver,
    state::State,
    tray,
};

const SIGNAL_TIMEOUT: Duration = Duration::from_secs(16);
const POLL: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Display {
    pub charge: Option<u8>,
    pub lighting: bool,
    pub animation: bool,
    pub charging: bool,
    pub message: String,
}

pub struct Control {
    pub quit: AtomicBool,
    pub toggle: AtomicBool,
    pub toggle_animation: AtomicBool,
    pub display: Mutex<Display>,
}

impl Control {
    fn new(lighting: bool, animation: bool) -> Self {
        Self {
            quit: AtomicBool::new(false),
            toggle: AtomicBool::new(false),
            toggle_animation: AtomicBool::new(false),
            display: Mutex::new(Display {
                lighting,
                animation,
                ..Display::default()
            }),
        }
    }
}

#[derive(Clone, Copy)]
enum Link {
    Wired,
    Bluetooth,
    Receiver,
}

impl Link {
    fn name(self) -> &'static str {
        match self {
            Self::Wired => "USB cable",
            Self::Bluetooth => "Bluetooth",
            Self::Receiver => "USB receiver",
        }
    }

    fn connect(self, read_only: bool) -> Result<Option<Box<dyn Mouse>>> {
        Ok(match self {
            Self::Bluetooth => Bluetooth::connect()?.map(|mouse| Box::new(mouse) as Box<dyn Mouse>),
            Self::Receiver | Self::Wired => {
                Receiver::connect(read_only, matches!(self, Self::Wired))?
                    .map(|mouse| Box::new(mouse) as Box<dyn Mouse>)
            }
        })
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
        state.animation_enabled(),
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
    let links = match &options.link {
        Some(link) => std::slice::from_ref(link),
        None => &[Link::Wired, Link::Bluetooth, Link::Receiver],
    };
    #[cfg(windows)]
    let runtime = links
        .iter()
        .any(|link| matches!(link, Link::Bluetooth))
        .then(crate::bluetooth::Runtime::initialize);
    let mut monitor = Monitor {
        state,
        control,
        mode: options.mode,
        read_only: options.read_only,
        lighting: !options.read_only,
        animation: true,
        calibration_pending: !options.read_only,
    };
    monitor.lighting &= monitor.state.lighting_enabled() || options.mode == Mode::Test;
    monitor.animation = monitor.state.animation_enabled();
    loop {
        let mut messages = Vec::new();
        for &link in links {
            monitor.check_actions()?;
            if monitor.finished() {
                return Ok(());
            }
            #[cfg(windows)]
            if matches!(link, Link::Bluetooth)
                && let Some(Err(error)) = &runtime
            {
                messages.push(format!("Bluetooth: {error:#}"));
                continue;
            }
            let result = link
                .connect(options.read_only)
                .and_then(|mouse| match mouse {
                    Some(mut mouse) => monitor.run_link(mouse.as_mut(), link),
                    None => bail!("X11 is not connected"),
                });
            match result {
                Ok(()) => return Ok(()),
                Err(error) if monitor.mode == Mode::Test && !monitor.calibration_pending => {
                    return Err(error);
                }
                Err(error) => messages.push(format!("{}: {error:#}", link.name())),
            }
        }
        let message = messages.join(". ");
        if options.mode != Mode::Tray {
            bail!("{message}");
        }
        let tooltip = if monitor.stopping() && monitor.state.needs_restore() {
            "Wake the mouse to restore lighting and close".into()
        } else {
            message
        };
        monitor.update_display(None, tooltip);
        for _ in 0..8 {
            if monitor.finished() {
                return Ok(());
            }
            monitor.check_actions()?;
            thread::sleep(POLL);
        }
    }
}

struct Monitor<'a> {
    state: State,
    control: &'a Control,
    mode: Mode,
    read_only: bool,
    lighting: bool,
    animation: bool,
    calibration_pending: bool,
}

impl Monitor<'_> {
    fn stopping(&self) -> bool {
        self.control.quit.load(Ordering::Relaxed) || self.state.stop_requested()
    }

    fn finished(&self) -> bool {
        self.stopping() && (self.read_only || !self.state.needs_restore())
    }

    fn check_actions(&mut self) -> Result<()> {
        let previous = (self.lighting, self.animation);
        if self.control.toggle.swap(false, Ordering::Relaxed) && !self.read_only && !self.stopping()
        {
            self.state.set_lighting_enabled(!self.lighting)?;
            self.lighting = !self.lighting;
        }
        if self.control.toggle_animation.swap(false, Ordering::Relaxed)
            && !self.read_only
            && !self.stopping()
        {
            self.state.set_animation_enabled(!self.animation)?;
            self.animation = !self.animation;
        }
        if previous != (self.lighting, self.animation) {
            let mut display = self.control.display.lock().expect("tray display lock");
            display.lighting = self.lighting;
            display.animation = self.animation;
        }
        Ok(())
    }

    fn update_display(&self, battery: Option<Battery>, message: impl Into<String>) {
        *self.control.display.lock().expect("tray display lock") = Display {
            charge: battery.map(|b| b.percent),
            charging: battery.is_some_and(|b| b.external_power),
            lighting: self.lighting,
            animation: self.animation,
            message: message.into(),
        };
    }

    fn run_link(&mut self, mouse: &mut dyn Mouse, link: Link) -> Result<()> {
        let mut last_signal = Instant::now();
        let mut previous = None;
        let mut battery = None;
        let mut current_light = None;
        let mut animation = None;
        let mut last_frame = Instant::now();
        loop {
            self.check_actions()?;
            if self.finished() {
                return Ok(());
            }
            if last_signal.elapsed() >= SIGNAL_TIMEOUT {
                bail!("no battery report; wake the mouse and check its connection mode");
            }
            let wait = if animation.is_some() {
                charging::FRAME_INTERVAL
                    .saturating_sub(last_frame.elapsed())
                    .max(Duration::from_millis(5))
            } else {
                POLL
            };
            if let Some(sample) = mouse.next_battery(wait)? {
                last_signal = Instant::now();
                // Some X11 receivers briefly announce a false 100% as the mouse reconnects.
                if previous.replace(sample) == Some(sample) {
                    battery = Some(sample);
                }
            }
            let Some(sample) = battery else {
                continue;
            };
            let percent = sample.percent;
            self.check_actions()?;
            let stopping = self.stopping();
            if self.mode == Mode::Test && !stopping {
                self.calibration_pending = false;
                let current = self.state.save_original(mouse)?;
                let result = calibration::play(mouse, current, || !self.stopping());
                self.state.restore(mouse)?;
                return result.map(|_| ());
            }
            let animate = self.mode == Mode::Tray && self.animation && sample.external_power;
            let change_light = self.lighting && !stopping && (!sample.external_power || animate);
            if !change_light && !self.read_only {
                current_light = None;
                animation = None;
                if self.state.needs_restore() {
                    self.state.restore(mouse)?;
                }
            } else if change_light {
                let mut current = match current_light {
                    Some(current) => current,
                    None => self.state.save_original(mouse)?,
                };
                if std::mem::take(&mut self.calibration_pending) && !sample.external_power {
                    let result = calibration::play(mouse, current, || {
                        !self.stopping() && !self.control.toggle.load(Ordering::Relaxed)
                    });
                    self.check_actions()?;
                    if !self.lighting || self.stopping() {
                        self.state.restore(mouse)?;
                        continue;
                    }
                    current = result?;
                }
                let level = if animate {
                    let (target, began) = animation.get_or_insert((percent, Instant::now()));
                    if *target != percent {
                        (*target, *began) = (percent, Instant::now());
                    }
                    charging::level_at(percent, began.elapsed())
                } else {
                    animation = None;
                    percent
                };
                let target = current.with_steady_color(battery_led_color(level));
                last_frame = Instant::now();
                if target != current {
                    mouse.write_light(target)?;
                }
                current_light = Some(target);
            }
            self.update_display(Some(sample), "");
            if self.mode == Mode::Once {
                let [r, g, b] = battery_color(percent);
                let [led_r, led_g, led_b] = battery_led_color(percent);
                println!(
                    "{}: {percent}%  target #{r:02X}{g:02X}{b:02X}  LED #{led_r:02X}{led_g:02X}{led_b:02X}",
                    link.name()
                );
                return Ok(());
            }
        }
    }
}
