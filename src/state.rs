use std::{
    env,
    fs::{self, File, OpenOptions, TryLockError},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

use crate::{Mouse, protocol::Light};

const STATE_NAME: &str = "x11-light-battery";

pub struct State {
    path: PathBuf,
    _lock: File,
}

impl State {
    pub fn open() -> Result<Self> {
        let path = state_dir()?;
        let lock = open_lock(&path)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                bail!("Mouse Battery is already running. Close it from its tray menu first.")
            }
            Err(error) => return Err(error.into()),
        }
        remove(&path.join("stop"))?;
        Ok(Self { path, _lock: lock })
    }

    pub fn stop_running() -> Result<bool> {
        let path = state_dir()?;
        if !path.exists() {
            return Ok(false);
        }
        let lock = open_lock(&path)?;
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            match lock.try_lock() {
                Ok(()) => {
                    remove(&path.join("stop"))?;
                    return Ok(path.join("original-light").exists());
                }
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    fs::write(path.join("stop"), [])?;
                    thread::sleep(Duration::from_millis(200));
                }
                Err(TryLockError::WouldBlock) => bail!(
                    "Mouse Battery is waiting to restore lighting. Wake the mouse and try again."
                ),
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub fn stop_requested(&self) -> bool {
        self.path.join("stop").exists()
    }

    pub fn lighting_enabled(&self) -> bool {
        !self.path.join("lighting-off").exists()
    }

    pub fn set_lighting_enabled(&self, enabled: bool) -> Result<()> {
        let path = self.path.join("lighting-off");
        if enabled {
            remove(&path)
        } else {
            Ok(fs::write(path, [])?)
        }
    }

    pub fn animation_enabled(&self) -> bool {
        !self.path.join("animation-off").exists()
    }

    pub fn set_animation_enabled(&self, enabled: bool) -> Result<()> {
        let path = self.path.join("animation-off");
        if enabled {
            remove(&path)
        } else {
            Ok(fs::write(path, [])?)
        }
    }

    pub fn needs_restore(&self) -> bool {
        self.path.join("original-light").exists()
    }

    pub fn save_original(&self, mouse: &dyn Mouse) -> Result<Light> {
        let current = mouse.read_light().context("read current mouse lighting")?;
        if self.needs_restore() {
            return Ok(current);
        }
        let temporary = self.path.join("original-light.tmp");
        let mut file = File::create(&temporary)?;
        file.write_all(&current.packet())?;
        file.sync_all()?;
        drop(file);
        fs::rename(temporary, self.path.join("original-light"))?;
        Ok(current)
    }

    pub fn restore(&self, mouse: &dyn Mouse) -> Result<()> {
        let path = self.path.join("original-light");
        let data = match fs::read(&path) {
            Ok(data) => data,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let original = Light::from_packet(&data).context("saved original lighting is invalid")?;
        let current = mouse.read_light()?;
        let target = current.with_style_from(original);
        if target != current {
            mouse
                .write_light(target)
                .context("restore original mouse lighting")?;
        }
        remove(&path)
    }
}

fn open_lock(path: &Path) -> Result<File> {
    fs::create_dir_all(path)?;
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.join("session.lock"))?)
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn state_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    let root = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "linux")]
    let root = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")));
    Ok(root
        .context("locate the user state directory")?
        .join(STATE_NAME))
}
