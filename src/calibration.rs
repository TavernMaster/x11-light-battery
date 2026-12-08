use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};

use crate::{
    Mouse,
    protocol::{Light, battery_led_color},
};

const REFERENCE_INTERVAL: Duration = Duration::from_millis(1500);
const REFERENCE_LEVELS: [u8; 5] = [100, 75, 50, 25, 0];

pub fn play(mouse: &dyn Mouse, mut current: Light, keep_going: impl Fn() -> bool) -> Result<Light> {
    println!("Startup calibration: 100%, 75%, 50%, 25%, 0% (1.5 s per color).");
    for level in REFERENCE_LEVELS {
        ensure!(keep_going(), "color test interrupted");
        let started = Instant::now();
        let next = current.with_steady_color(battery_led_color(level));
        if next != current {
            mouse
                .write_light(next)
                .with_context(|| format!("show {level}% color"))?;
            current = next;
        }
        // Keep the requested cadence without overlapping commands on a slower connection.
        let deadline = started + REFERENCE_INTERVAL;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            ensure!(keep_going(), "color test interrupted");
            thread::sleep(remaining.min(Duration::from_millis(100)));
        }
    }
    Ok(current)
}
