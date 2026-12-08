use std::{
    cell::Cell,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use hidapi::{HidApi, HidDevice};

use crate::{
    Mouse,
    protocol::{self, Battery, Light, PROFILE_REPORT, PROFILE_REQUEST},
};

const VID: u16 = 0x1d57;
const RECEIVER_PID: u16 = 0xfa60;
const WIRED_PID: u16 = 0xfa55;
const BATTERY_PAGE: u16 = 0x0a;
const CONFIG_PAGE: u16 = 0x0b;
const WRITE_CONFIRM_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_ATTEMPTS: usize = 2;

pub struct Receiver {
    battery: HidDevice,
    config: Option<HidDevice>,
    pending_battery: Cell<Option<Battery>>,
}

impl Receiver {
    pub fn connect(read_only: bool, wired: bool) -> Result<Option<Self>> {
        let api = HidApi::new().context("enumerate USB HID devices")?;
        let pid = if wired { WIRED_PID } else { RECEIVER_PID };
        let mut collections = api.device_list().filter(|info| {
            info.vendor_id() == VID && info.product_id() == pid && info.interface_number() == 2
        });
        let mut battery = None;
        let mut config = None;
        for info in &mut collections {
            match info.usage_page() {
                BATTERY_PAGE => {
                    ensure!(
                        battery.replace(info).is_none(),
                        "multiple USB receivers found"
                    );
                }
                CONFIG_PAGE if !read_only => {
                    ensure!(
                        config.replace(info).is_none(),
                        "multiple USB receivers found"
                    );
                }
                _ => {}
            }
        }
        let Some(battery) = battery else {
            return Ok(None);
        };
        let battery = battery
            .open_device(&api)
            .context("open receiver battery channel")?;
        let config = match config {
            Some(info) => Some(
                info.open_device(&api)
                    .context("open receiver lighting channel")?,
            ),
            None if read_only => None,
            None => bail!("receiver lighting channel is missing"),
        };
        Ok(Some(Self {
            battery,
            config,
            pending_battery: Cell::new(None),
        }))
    }

    fn read_profile(config: &HidDevice) -> Result<Light> {
        config.send_feature_report(&[PROFILE_REQUEST, PROFILE_REPORT, 0x80, 0, 1, 0, 0, 0])?;
        for _ in 0..15 {
            thread::sleep(Duration::from_millis(60));
            let mut status = [0; 64];
            status[0] = PROFILE_REQUEST;
            if config.get_feature_report(&mut status)? >= 2 && status[..2] == [PROFILE_REQUEST, 1] {
                let mut profile = [0; 128];
                profile[0] = PROFILE_REPORT;
                let size = config.get_feature_report(&mut profile)?;
                return Light::from_receiver_profile(&profile[..size.min(profile.len())])
                    .context("invalid lighting data in receiver profile");
            }
        }
        bail!("receiver did not return the mouse profile")
    }

    fn wait_for<T>(
        &self,
        timeout: Duration,
        parse: impl Fn(&[u8]) -> Option<T>,
    ) -> Result<Option<T>> {
        let deadline = Instant::now() + timeout;
        let mut data = [0; 64];
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            let size = self
                .battery
                .read_timeout(&mut data, remaining.as_millis().max(1) as i32)?;
            if size == 0 {
                break;
            }
            if let Some(value) = parse(&data[..size]) {
                return Ok(Some(value));
            }
            if let Some(battery) = protocol::receiver_battery(&data[..size]) {
                self.pending_battery.set(Some(battery));
            }
        }
        Ok(None)
    }

    fn write_once(&self, config: &HidDevice, light: Light) -> Result<bool> {
        // Clear any queued ACKs before sending another command with the same report ID.
        let mut data = [0; 64];
        loop {
            let size = self.battery.read_timeout(&mut data, 0)?;
            if size == 0 {
                break;
            }
            if let Some(battery) = protocol::receiver_battery(&data[..size]) {
                self.pending_battery.set(Some(battery));
            }
        }
        config
            .send_feature_report(&light.packet())
            .context("send lighting over USB")?;
        if let Some(code) = self.wait_for(WRITE_CONFIRM_TIMEOUT, protocol::receiver_light_ack)? {
            ensure!(
                code == 0,
                "mouse refused lighting change (status {code:#04x})"
            );
            return Ok(true);
        }
        // Some receivers do not forward the ACK, so verify the settled profile directly.
        let confirmed = Self::read_profile(config).context("read lighting back over USB")?;
        Ok(confirmed == light)
    }
}

impl Mouse for Receiver {
    fn next_battery(&mut self, timeout: Duration) -> Result<Option<Battery>> {
        if let Some(battery) = self.pending_battery.take() {
            return Ok(Some(battery));
        }
        self.wait_for(timeout, protocol::receiver_battery)
    }

    fn read_light(&self) -> Result<Light> {
        let config = self
            .config
            .as_ref()
            .context("receiver lighting channel is closed")?;
        Self::read_profile(config).context("read current lighting over USB")
    }

    fn write_light(&self, light: Light) -> Result<()> {
        let config = self
            .config
            .as_ref()
            .context("receiver lighting channel is closed")?;
        // A missing ACK and unchanged profile can mean the radio dropped a command.
        for _ in 0..WRITE_ATTEMPTS {
            if self.write_once(config, light)? {
                return Ok(());
            }
        }
        bail!(
            "mouse did not confirm the requested lighting after {WRITE_ATTEMPTS} attempts; wake it and try again"
        )
    }
}
