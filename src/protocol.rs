pub type Rgb = [u8; 3];

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Battery {
    pub percent: u8,
    pub external_power: bool,
}

#[derive(Default)]
pub struct BatteryFilter(Option<Battery>);

impl BatteryFilter {
    pub fn accept(&mut self, sample: Battery) -> bool {
        // The receiver can briefly announce 100% on battery as the mouse reconnects.
        let previous = self.0.replace(sample);
        sample.external_power || sample.percent != 100 || previous == Some(sample)
    }
}

pub const LIGHT_REPORT: u8 = 0x05;
pub const PROFILE_REPORT: u8 = 0x0a;
pub const PROFILE_REQUEST: u8 = 0xa0;

const MODEL: u8 = 0x55;
// Reduce the green contribution to mixed colors on this X11.
const GREEN_GAIN_PER_MILLE: u32 = 400;

pub fn battery_color(percent: u8) -> Rgb {
    let percent = u16::from(percent.min(100));
    let ramp = |value| ((value * 255 + 25) / 50) as u8;
    if percent <= 50 {
        [255, ramp(percent), 0]
    } else {
        [ramp(100 - percent), 255, 0]
    }
}

pub fn battery_led_color(percent: u8) -> Rgb {
    let [red, green, _] = battery_color(percent);
    let red = u32::from(red) * 1000;
    let green = u32::from(green) * GREEN_GAIN_PER_MILLE;
    // Normalize the peak channel so both pure endpoints keep their original brightness.
    let peak = red.max(green);
    let normalize = |channel| ((channel * 255 + peak / 2) / peak) as u8;
    [normalize(red), normalize(green), 0]
}

pub fn bluetooth_battery(data: &[u8]) -> Option<Battery> {
    match data {
        [
            MODEL,
            0x40 | 0x41,
            state @ (1..=3 | 0x80),
            percent @ 0..=100,
            ..,
        ] => Some(Battery {
            percent: *percent,
            external_power: *state != 1,
        }),
        _ => None,
    }
}

pub fn receiver_battery(data: &[u8]) -> Option<Battery> {
    match data {
        [0x03, payload @ ..] => bluetooth_battery(payload),
        _ => None,
    }
}

pub fn light_ack(data: &[u8]) -> Option<u8> {
    match data {
        [MODEL, 0x50, status, LIGHT_REPORT, ..] => Some(*status),
        _ => None,
    }
}

pub fn receiver_light_ack(data: &[u8]) -> Option<u8> {
    match data {
        [0x03, payload @ ..] => light_ack(payload),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Light([u8; 8]);

impl Light {
    pub fn from_packet(packet: &[u8]) -> Option<Self> {
        let [LIGHT_REPORT, 0x0f, 0x01, body @ .., hi, lo, 0, 0] = packet else {
            return None;
        };
        let body: [u8; 8] = body.try_into().ok()?;
        (checksum(&body) == u16::from_be_bytes([*hi, *lo])).then_some(Self(body))
    }

    pub fn from_receiver_profile(data: &[u8]) -> Option<Self> {
        match data {
            [PROFILE_REPORT, 0x80, 0x01, ..] => Self::from_profile_block(data.get(55..65)?),
            _ => None,
        }
    }

    pub fn from_bluetooth_profile(data: &[u8]) -> Option<Self> {
        if data.first() != Some(&PROFILE_REQUEST) {
            return None;
        }
        // The Bluetooth response omits two bytes of the USB profile header.
        Self::from_profile_block(data.get(53..63)?)
    }

    fn from_profile_block(data: &[u8]) -> Option<Self> {
        let (&[high, speed, brightness, r, g, b, reserved, response], &[lo, hi]) = data.split_at(8)
        else {
            return None;
        };
        let body = [high, speed, brightness, r, g, b, reserved, response];
        (checksum(&body) == u16::from_le_bytes([lo, hi])).then_some(Self(body))
    }

    pub fn with_steady_color(mut self, rgb: Rgb) -> Self {
        self.0[0] = (self.0[0] & 0x0f) | 0x10;
        self.0[3..6].copy_from_slice(&rgb);
        self
    }

    pub fn with_style_from(mut self, original: Self) -> Self {
        self.0[0] = (self.0[0] & 0x0f) | (original.0[0] & 0xf0);
        for index in 1..=2 {
            self.0[index] = (self.0[index] & 0xf0) | (original.0[index] & 0x0f);
        }
        self.0[3..6].copy_from_slice(&original.0[3..6]);
        self
    }

    pub fn packet(self) -> [u8; 15] {
        let mut packet = [LIGHT_REPORT, 0x0f, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        packet[3..11].copy_from_slice(&self.0);
        packet[11..13].copy_from_slice(&checksum(&self.0).to_be_bytes());
        packet
    }
}

fn checksum(bytes: &[u8]) -> u16 {
    bytes.iter().map(|&byte| u16::from(byte)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_the_first_reading_except_an_isolated_full_on_battery_report() {
        let mut filter = BatteryFilter::default();
        let sample = |percent, external_power| Battery {
            percent,
            external_power,
        };
        assert!(!filter.accept(sample(100, false)));
        assert!(filter.accept(sample(42, false)));
        assert!(filter.accept(sample(43, true)));
        assert!(!filter.accept(sample(100, false)));
        assert!(filter.accept(sample(100, false)));
        assert!(BatteryFilter::default().accept(sample(100, true)));
    }

    #[test]
    fn gradient_goes_through_yellow() {
        assert_eq!(battery_color(0), [255, 0, 0]);
        assert_eq!(battery_color(25), [255, 128, 0]);
        assert_eq!(battery_color(50), [255, 255, 0]);
        assert_eq!(battery_color(75), [128, 255, 0]);
        assert_eq!(battery_color(100), [0, 255, 0]);
    }

    #[test]
    fn led_compensation_preserves_the_endpoints_and_corrects_mixed_colors() {
        assert_eq!(battery_led_color(0), [255, 0, 0]);
        assert_eq!(battery_color(36), [255, 184, 0]);
        assert_eq!(battery_led_color(36), [255, 74, 0]);
        assert_eq!(battery_led_color(50), [255, 102, 0]);
        assert_eq!(battery_led_color(75), [255, 203, 0]);
        assert_eq!(battery_led_color(100), [0, 255, 0]);
    }

    #[test]
    fn reads_only_x11_battery_reports() {
        assert!(
            receiver_battery(&[0x03, 0x55, 0x40, 0x01, 0x64])
                .is_some_and(|battery| battery.percent == 100 && !battery.external_power)
        );
        assert!(
            bluetooth_battery(&[0x55, 0x40, 0x03, 0x00])
                .is_some_and(|battery| battery.percent == 0 && battery.external_power)
        );
        assert!(
            bluetooth_battery(&[0x55, 0x40, 0x02, 0x32])
                .is_some_and(|battery| battery.percent == 50 && battery.external_power)
        );
        assert!(
            receiver_battery(&[0x03, 0x55, 0x40, 0x80, 0x32])
                .is_some_and(|battery| battery.percent == 50 && battery.external_power)
        );
        assert!(receiver_battery(&[0x03, 0x10, 0x40, 0x01, 0x64]).is_none());
        assert!(bluetooth_battery(&[0x55, 0x50, 0x00, 0x05]).is_none());
        assert!(bluetooth_battery(&[0x55, 0x40, 0x01, 0xff]).is_none());
        assert_eq!(light_ack(&[0x55, 0x50, 0x00, 0x05]), Some(0));
        assert_eq!(receiver_light_ack(&[0x03, 0x55, 0x50, 0x00, 0x05]), Some(0));
        assert_eq!(receiver_light_ack(&[0x03, 0x55, 0x50, 0x00, 0x06]), None);
    }

    #[test]
    fn light_update_matches_captured_packet_and_preserves_power_settings() {
        let mut usb = [0; 128];
        usb[..3].copy_from_slice(&[0x0a, 0x80, 0x01]);
        usb[55..65].copy_from_slice(&[0, 3, 0xa8, 0, 0xff, 0, 1, 4, 0xaf, 1]);
        let mut ble = vec![0xa0];
        ble.extend_from_slice(&usb[3..120]);
        let light = Light::from_receiver_profile(&usb).unwrap();
        assert!(Light::from_packet(&light.packet()) == Some(light));
        assert!(light.with_steady_color([20, 72, 0]).with_style_from(light) == light);
        assert!(Light::from_bluetooth_profile(&ble) == Some(light));
        assert_eq!(
            light.with_steady_color([0, 255, 0]).packet(),
            [
                0x05, 0x0f, 1, 0x10, 3, 0xa8, 0, 0xff, 0, 1, 4, 1, 0xbf, 0, 0
            ]
        );
        ble[62] ^= 1;
        assert!(Light::from_bluetooth_profile(&ble).is_none());
        assert!(Light::from_receiver_profile(&usb[..63]).is_none());
    }
}
