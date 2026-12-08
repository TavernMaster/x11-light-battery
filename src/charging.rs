use std::time::Duration;

const MS_PER_PERCENT: u128 = 15;
const HOLD_MS: u128 = 500;
pub const FRAME_INTERVAL: Duration = Duration::from_millis(100);

pub fn level_at(percent: u8, elapsed: Duration) -> u8 {
    let ramp_ms = u128::from(percent) * MS_PER_PERCENT;
    let phase = elapsed.as_millis() % (ramp_ms + HOLD_MS);
    (phase.min(ramp_ms) / MS_PER_PERCENT) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ramps_proportionally_then_holds_before_restarting() {
        let frame = |percent, ms| level_at(percent, Duration::from_millis(ms));
        assert_eq!(frame(100, 750), 50);
        assert_eq!(frame(100, 1500), 100);
        assert_eq!(frame(100, 1999), 100);
        assert_eq!(frame(100, 2000), 0);
        assert_eq!(frame(50, 375), 25);
        assert_eq!(frame(50, 750), 50);
        assert_eq!(frame(50, 1249), 50);
        assert_eq!(frame(50, 1250), 0);
        assert_eq!(frame(0, 999), 0);
    }
}
