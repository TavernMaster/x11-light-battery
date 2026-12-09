use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use hidapi::{HidApi, HidDevice};

use crate::{
    Mouse,
    protocol::{Battery, Light},
};

const VENDOR_ID: u16 = 0x3151;
const RECEIVER_ID: u16 = 0x5007;
const STATUS_REPORT: u8 = 0x05;
const POLL_INTERVAL: Duration = Duration::from_secs(4);
const SETTLE: Duration = Duration::from_millis(30);

pub struct AjazzReceiver {
    device: HidDevice,
    next_poll: Instant,
}

impl AjazzReceiver {
    pub fn connect() -> Result<Option<Self>> {
        let api = HidApi::new().context("enumerate USB HID devices")?;
        let mut controls = api.device_list().filter(|info| {
            info.vendor_id() == VENDOR_ID
                && info.product_id() == RECEIVER_ID
                && info.interface_number() == 2
                && info.usage_page() == 0xffff
                && info.usage() == 2
        });
        let Some(info) = controls.next() else {
            return Ok(None);
        };
        ensure!(controls.next().is_none(), "multiple Ajazz receivers found");
        Ok(Some(Self {
            device: info.open_device(&api).context("open Ajazz receiver")?,
            next_poll: Instant::now(),
        }))
    }

    fn battery_percent(&self) -> Result<Option<u8>> {
        // The dock mirrors the battery level after the vendor's telemetry poll.
        // https://github.com/Aiacos/ajazz-control-center/blob/develop/docs/protocols/mouse/aj_series_battery.md
        let mut request = [0; 65];
        request[1] = 0xf7;
        self.device.send_feature_report(&request)?;
        thread::sleep(SETTLE);

        #[cfg(target_os = "linux")]
        if let Ok(Some(percent)) = self.read_status(0) {
            // Some docks expose the status as an unnumbered feature report on hidraw.
            // https://github.com/lukasrakauskas/oma-ajazz-aj159-apex/blob/master/src/main.rs
            return Ok(Some(percent));
        }
        self.read_status(STATUS_REPORT)
    }

    fn read_status(&self, report_id: u8) -> Result<Option<u8>> {
        let mut reply = [0; 65];
        reply[0] = report_id;
        let size = self.device.get_feature_report(&mut reply)?;
        Ok(parse_battery_percent(report_id, &reply[..size]))
    }
}

impl Mouse for AjazzReceiver {
    fn next_battery(&mut self, timeout: Duration) -> Result<Option<Battery>> {
        let wait = self.next_poll.saturating_duration_since(Instant::now());
        if wait >= timeout {
            thread::sleep(timeout);
            return Ok(None);
        }
        thread::sleep(wait);
        self.next_poll = Instant::now() + POLL_INTERVAL;
        Ok(self
            .battery_percent()
            .context("read Ajazz receiver battery")?
            .map(|percent| Battery {
                percent,
                // The receiver's status report carries no charging flag.
                external_power: false,
            }))
    }

    fn supports_lighting(&self) -> bool {
        false
    }

    fn read_light(&self) -> Result<Light> {
        bail!("Ajazz AJ159 Apex lighting is unavailable")
    }

    fn write_light(&self, _: Light) -> Result<()> {
        bail!("Ajazz AJ159 Apex lighting is unavailable")
    }
}

fn parse_battery_percent(report_id: u8, reply: &[u8]) -> Option<u8> {
    match (report_id, reply) {
        // The unnumbered hidraw report includes a leading zero and an offline flag.
        (0, [0, 0 | 1, 0, percent @ 1..=100, 0 | 1, 0, 0 | 1, ..]) => Some(*percent),
        (STATUS_REPORT, [STATUS_REPORT, 0, 0, percent @ 1..=100, ..])
        | (STATUS_REPORT, [0, 0, percent @ 1..=100, ..]) => Some(*percent),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_numbered_and_unnumbered_status() {
        assert_eq!(
            parse_battery_percent(5, &[5, 0, 0, 100, 1, 1, 1, 2]),
            Some(100)
        );
        assert_eq!(parse_battery_percent(5, &[0, 0, 76, 1, 1, 1, 2]), Some(76));
        assert_eq!(
            parse_battery_percent(0, &[0, 0, 0, 76, 1, 0, 1, 2]),
            Some(76)
        );
    }

    #[test]
    fn ignores_missing_or_invalid_telemetry() {
        for reply in [
            &[][..],
            &[5, 0, 0],
            &[5, 0, 0, 0, 0, 0, 0, 0],
            &[5, 0xad, 4, 57, 1, 1, 1, 2],
            &[5, 0, 0, 101, 1, 1, 1, 2],
            &[6, 0, 0, 80],
        ] {
            assert_eq!(parse_battery_percent(5, reply), None);
        }
        assert_eq!(parse_battery_percent(0, &[0, 0, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(parse_battery_percent(0, &[0, 0, 0, 76, 1, 1, 1, 2]), None);
    }
}
